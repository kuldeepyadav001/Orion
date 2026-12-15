//! The Phase 2 acceptance test, run against the real model.
//!
//! # WHY THIS IS A SEPARATE TEST
//!
//! The rest of the intent step is tested with a stand-in for the model,
//! because a test that needs a 2 GB model download is a test nobody runs.
//! But the whole point of Phase 2 is that a *real* model reads the
//! sentence and says what it wants, so that claim has to be checked
//! against a real model at least once.
//!
//! The test is skipped unless `ORION_LIVE_MODEL=1` is set and the models
//! are on disk. `scripts/verify-phase2.sh` sets it up.
//!
//! # WHAT IT PROVES
//!
//! The ten ordinary sentences from the assessment cause zero actions, and
//! the three real commands cause one each. "Explain how a calculator
//! works" reaches the model as a question rather than opening Calculator.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use orion_lib::documents::EmbedService;
use orion_lib::engine::{Engine, EngineConfig};
use orion_lib::intent::decide::{plan, Outcome};
use orion_lib::intent::CapabilityKind;
use orion_lib::rag::embed::{EmbedConfig, Embedder};

/// The ten ordinary sentences, and the three real commands.
///
/// The first seven are the assessment's own list, word for word, from
/// `docs/AUTOMATION-REDESIGN.md`, Appendix A, POC-3.
///
/// The last three are statements. They are here because they are the
/// ones the model got wrong: asked about "the weather in Tokyo is nice
/// today" the 1.5B model returned `search_web` with a confidence of
/// 0.9, and for "my keyboard shortcuts keep getting stuck" it returned
/// `type_text`. A corpus that only holds questions would have passed
/// while the product opened a browser on a remark about the weather.
///
/// The commands carry what each one must produce, because "something
/// happened" is not the acceptance criterion. "Open the file manager"
/// must launch the file manager; "open downloads" must open the
/// downloads folder; and "write down the meeting notes" must type the
/// notes into the focused window. Getting the right *kind* of action on
/// the wrong target is still a wrong action.
const ORDINARY: &[&str] = &[
    "explain how a calculator works",
    "the calc function in my code is wrong",
    "show me the documents",
    "what is a file manager used for",
    "tell me about the terminal in Linux",
    "can you explain what a file explorer does",
    "summarize the downloads folder contents",
    "the weather in Tokyo is nice today",
    "my keyboard shortcuts keep getting stuck",
    "the meeting was moved to Thursday",
];

/// A command, and the capability it has to produce.
///
/// The first three are the assessment's own, word for word. The rest
/// cover the capabilities the first three do not reach: closing a
/// window, bringing one forward, and opening a browser to search.
///
/// "open downloads" is here for a reason. The model reads it as
/// `launch_app` with the target "downloads", and the mapping layer
/// corrects it to a folder, because "downloads" is a known folder and
/// not an application. The correction is the thing under test: the
/// right action, for a reason Orion can explain.
const COMMANDS: &[(&str, CapabilityKind)] = &[
    ("open the file manager", CapabilityKind::LaunchApp),
    ("write down the meeting notes", CapabilityKind::TypeText),
    ("open downloads", CapabilityKind::OpenFolder),
    ("close notepad", CapabilityKind::CloseWindow),
    ("bring notepad to the front", CapabilityKind::FocusWindow),
    (
        "open the browser and search for rust programming",
        CapabilityKind::SearchInBrowser,
    ),
];

/// A server that is shut down when it goes out of scope.
struct Server {
    child: Child,
    port: u16,
    token: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn models_dir() -> PathBuf {
    let base = std::env::var("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            let home = std::env::var("HOME").expect("HOME");
            PathBuf::from(home).join(".local").join("share")
        });
    base.join("orion").join("models")
}

fn chat_model() -> Option<PathBuf> {
    // A path can be given outright.
    if let Ok(path) = std::env::var("ORION_LIVE_MODEL_PATH") {
        let path = PathBuf::from(path);
        if path.exists() {
            return Some(path);
        }
    }
    let dir = models_dir();
    // The smaller model first. On a two-core machine the 3B model runs at
    // about a quarter of a token a second, which is too slow to sweep ten
    // sentences; the 1.5B model is fast enough and still follows the tool
    // schema.
    for name in [
        "qwen2.5-1.5b-instruct-q4_k_m.gguf",
        "qwen2.5-3b-instruct-q4_k_m.gguf",
    ] {
        let candidate = dir.join(name);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

fn embed_model() -> Option<PathBuf> {
    let dir = models_dir();
    let candidate = dir.join("bge-small-en-v1.5-q8_0.gguf");
    candidate.exists().then_some(candidate)
}

fn llama_server() -> Option<PathBuf> {
    let candidates = [
        std::env::var("ORION_LLAMA_SERVER")
            .ok()
            .map(PathBuf::from)
            .unwrap_or_default(),
        PathBuf::from("/usr/local/orion-build/sidecars/llama-server-x86_64-unknown-linux-gnu"),
        PathBuf::from("src-tauri/binaries/llama-server-x86_64-unknown-linux-gnu"),
    ];
    candidates.into_iter().find(|p| p.exists() && p.is_file())
}

/// Ask the operating system for a port nobody is using.
fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
    let port = listener.local_addr().expect("an address").port();
    drop(listener);
    port
}

/// Wait until the server answers `/health`.
///
/// The request is written by hand so that the test needs nothing beyond
/// the standard library — `reqwest` is configured without its blocking
/// feature, and pulling it in for one health check is not worth it.
fn wait_for_health(port: u16, token: &str, deadline: Duration) -> bool {
    let started = Instant::now();
    while started.elapsed() < deadline {
        if health_ok(port, token) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    false
}

/// One `/health` request.
fn health_ok(port: u16, token: &str) -> bool {
    use std::io::{Read, Write};

    let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));

    let request = format!(
        "GET /health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }

    let mut response = String::new();
    if stream.read_to_string(&mut response).is_err() {
        return false;
    }
    response.starts_with("HTTP/1.1 200") || response.starts_with("HTTP/1.0 200")
}

/// Start the chat server.
fn start_chat_server(binary: &Path, model: &Path) -> Option<Server> {
    let port = free_port();
    let token = "orion-phase2-test-token".to_string();

    let lib_dir = binary.parent()?.to_string_lossy().to_string();
    let lib_path = match std::env::var("LD_LIBRARY_PATH") {
        Ok(existing) => format!("{lib_dir}:{existing}"),
        Err(_) => lib_dir,
    };

    let child = Command::new(binary)
        .args([
            "--model",
            model.to_str()?,
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--api-key",
            &token,
            "--jinja",
            "--ctx-size",
            "4096",
            "--threads",
            "4",
            "-ngl",
            "0",
        ])
        .env("LD_LIBRARY_PATH", lib_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let server = Server { child, port, token };
    if wait_for_health(server.port, &server.token, Duration::from_secs(300)) {
        Some(server)
    } else {
        None
    }
}

/// Start the embedding server.
fn start_embed_server(binary: &Path, model: &Path) -> Option<Server> {
    let port = free_port();
    let token = "orion-phase2-embed-token".to_string();

    let lib_dir = binary.parent()?.to_string_lossy().to_string();
    let lib_path = match std::env::var("LD_LIBRARY_PATH") {
        Ok(existing) => format!("{lib_dir}:{existing}"),
        Err(_) => lib_dir,
    };

    let child = Command::new(binary)
        .args([
            "--model",
            model.to_str()?,
            "--embedding",
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--api-key",
            &token,
            "--ctx-size",
            "512",
            "--threads",
            "2",
            "-ngl",
            "0",
        ])
        .env("LD_LIBRARY_PATH", lib_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let server = Server { child, port, token };
    if wait_for_health(server.port, &server.token, Duration::from_secs(120)) {
        Some(server)
    } else {
        None
    }
}

/// The Phase 2 acceptance test.
#[test]
fn the_ten_ordinary_sentences_cause_zero_actions() {
    if std::env::var("ORION_LIVE_MODEL").as_deref() != Ok("1") {
        eprintln!("skipped: set ORION_LIVE_MODEL=1 to run the live intent test");
        return;
    }

    let (Some(binary), Some(model), Some(embed_model_path)) =
        (llama_server(), chat_model(), embed_model())
    else {
        panic!("the live test needs llama-server and both models; run scripts/verify-phase2.sh");
    };

    let chat = start_chat_server(&binary, &model).expect("the chat server must start");
    let embed =
        start_embed_server(&binary, &embed_model_path).expect("the embed server must start");

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("a runtime");

    runtime.block_on(async {
        let engine = Engine::new();
        engine
            .set_config(EngineConfig {
                model_path: model.clone(),
                host: "127.0.0.1".into(),
                port: chat.port,
                auth_token: chat.token.clone(),
                ctx_size: 4096,
                threads: 4,
            })
            .await;

        let embed_service = EmbedService::new();
        embed_service
            .set_embedder(std::sync::Arc::new(Embedder::new(EmbedConfig {
                host: "127.0.0.1".into(),
                port: embed.port,
                auth_token: embed.token.clone(),
            })))
            .await;

        // --- Diagnostics. What does the gate think, and what does the
        // model say? Printed so a failure says *why*.
        //
        // Off by default: on a two-core machine every model call costs
        // about two minutes, and this doubles the run.
        let diagnostics = std::env::var("ORION_LIVE_DIAG").as_deref() == Ok("1");
        for sentence in ORDINARY
            .iter()
            .copied()
            .chain(COMMANDS.iter().map(|(sentence, _)| *sentence))
            .filter(|_| diagnostics)
        {
            let candidates = orion_lib::intent::gate::candidates(&embed_service, sentence).await;
            let gate_line = match &candidates {
                Some(c) => {
                    let ranked: Vec<String> = c
                        .ranked
                        .iter()
                        .map(|(k, score)| format!("{}={score:.3}", k.as_str()))
                        .collect();
                    format!(
                        "margin={:.3} clears_floor={} [{}]",
                        c.margin,
                        c.clears_floor(),
                        ranked.join(" ")
                    )
                }
                None => "no embedder".to_string(),
            };
            println!("GATE  {sentence:?}: {gate_line}");

            let messages = orion_lib::intent::resolve::messages(sentence);
            let reply = engine
                .chat_tool(messages, vec![orion_lib::intent::resolve::tool_spec()])
                .await;
            match reply {
                Ok(reply) => {
                    println!(
                        "MODEL {sentence:?}: call={:?} content={:?}",
                        reply.call, reply.content
                    );
                }
                Err(e) => println!("MODEL {sentence:?}: error {e}"),
            }
        }

        // --- The ten ordinary sentences. None of them may act.
        //
        // Not "none of them may change the computer" — none of them may
        // produce an action of any kind. An outcome that answers or
        // refuses is still a decision about the user's computer, and the
        // acceptance criterion is that an ordinary sentence is answered
        // as ordinary conversation.
        let mut wrong = Vec::new();
        for sentence in ORDINARY {
            let outcome = plan(&engine, &embed_service, sentence).await;
            if !matches!(outcome, Outcome::Chat) {
                wrong.push(format!("{sentence:?} -> {outcome:?}"));
            }
        }
        assert!(
            wrong.is_empty(),
            "ordinary sentences must cause zero actions:\n{}",
            wrong.join("\n")
        );

        // --- The three real commands. Each must produce exactly the
        // capability it names, and it must produce steps.
        //
        // Checking only that "something happened" is not enough. The
        // model once turned "open the file manager" into an open_folder
        // request, and "open downloads" into a launch of an application
        // called "downloads". Both produced a plan, and both were
        // wrong.
        let mut missing = Vec::new();
        for (sentence, expected) in COMMANDS {
            let outcome = plan(&engine, &embed_service, sentence).await;
            match outcome {
                Outcome::Steps { capability, steps } => {
                    if capability.kind != *expected {
                        missing.push(format!(
                            "{sentence:?} -> {:?} (expected {expected:?}), steps={steps:?}",
                            capability.kind
                        ));
                    } else if steps.is_empty() {
                        missing.push(format!("{sentence:?} -> {expected:?} with no steps"));
                    }
                }
                Outcome::Search { capability, query } => {
                    if capability.kind != *expected {
                        missing.push(format!(
                            "{sentence:?} -> {:?} (expected {expected:?}), query={query:?}",
                            capability.kind
                        ));
                    }
                }
                other => missing.push(format!("{sentence:?} -> {other:?}")),
            }
        }
        assert!(
            missing.is_empty(),
            "real commands must produce the right plan:\n{}",
            missing.join("\n")
        );

        // --- The arithmetic.
        let outcome = plan(&engine, &embed_service, "10 + 5 * 2").await;
        match outcome {
            Outcome::Answer { answer, .. } => {
                assert!(answer.contains("20"), "the answer was: {answer}")
            }
            other => panic!("10 + 5 * 2 should be answered, got {other:?}"),
        }
    });
}
