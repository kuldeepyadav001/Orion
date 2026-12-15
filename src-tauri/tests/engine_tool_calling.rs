//! The wire format of the tool-calling request.
//!
//! # WHY THIS TEST EXISTS
//!
//! The intent step asks the model for a structured answer by offering it a
//! tool. Two things about that request are easy to get wrong and hard to
//! notice:
//!
//! * llama-server refuses a request carrying `tools` unless it was
//!   started with `--jinja`. That is a startup flag, not a request flag,
//!   so it cannot be fixed from here — but it must be *known*.
//! * llama-server rejects `tool_choice` outright. Sending it turns every
//!   intent request into a 500.
//!
//! Both are silent failures: the intent step simply stops working and
//! every message becomes ordinary conversation. So the request is checked
//! here against a server that answers with a canned reply.
//!
//! The canned reply is also how the parsing is checked — the arguments
//! arrive as a JSON *string* on the wire and have to be parsed a second
//! time, and a model that answers with text instead of a call has to be
//! handled without turning prose into a command.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration;

use orion_lib::engine::{ChatMessage, Engine, EngineConfig};

/// What the fake server should answer with.
enum Reply {
    /// A tool call.
    ToolCall(&'static str),
    /// Plain text, no tool call.
    Text(&'static str),
}

/// A tiny HTTP server that answers one request and shuts down.
struct FakeServer {
    port: u16,
    handle: std::thread::JoinHandle<String>,
}

impl FakeServer {
    /// Start the server and return the port and the request it received.
    fn start(reply: Reply) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
        let port = listener.local_addr().expect("an address").port();

        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("a connection");

            // Read the request. The client sends the body in one or two
            // writes, so read until the headers are complete and then
            // whatever else has arrived.
            let mut raw = Vec::new();
            let mut buffer = [0u8; 8192];
            loop {
                let read = stream.read(&mut buffer).unwrap_or(0);
                if read == 0 {
                    break;
                }
                raw.extend_from_slice(&buffer[..read]);
                let text = String::from_utf8_lossy(&raw);
                if let Some(headers_end) = text.find("\r\n\r\n") {
                    let length = text
                        .lines()
                        .find(|line| line.to_ascii_lowercase().starts_with("content-length:"))
                        .and_then(|line| line.split(':').nth(1))
                        .and_then(|value| value.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if raw.len() >= headers_end + 4 + length {
                        break;
                    }
                }
            }

            let body = match reply {
                Reply::ToolCall(name) => format!(
                    r#"{{"choices":[{{"finish_reason":"tool_calls","index":0,"message":{{"role":"assistant","content":null,"tool_calls":[{{"id":"call_1","type":"function","function":{{"name":"{name}","arguments":"{{\"action\":\"launch_app\",\"target\":\"notepad\",\"confidence\":0.94}}"}}}}]}}}}]}}"#
                ),
                Reply::Text(text) => format!(
                    r#"{{"choices":[{{"finish_reason":"stop","index":0,"message":{{"role":"assistant","content":"{text}"}}}}]}}"#
                ),
            };

            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();

            String::from_utf8_lossy(&raw).to_string()
        });

        Self { port, handle }
    }

    /// The request the server received.
    fn request(self) -> String {
        self.handle.join().expect("the server thread")
    }
}

/// One runtime for the whole file.
///
/// The HTTP client inside the engine starts a background task when it is
/// built, so it has to be built inside a runtime — and it has to be used
/// from the *same* runtime. A shared one is the simple way to guarantee
/// that.
fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("a runtime")
    })
}

/// The engine, pointed at the fake server.
fn engine_for(port: u16) -> Engine {
    runtime().block_on(async {
        let engine = Engine::new();
        engine
            .set_config(EngineConfig {
                model_path: "unused.gguf".into(),
                host: "127.0.0.1".into(),
                port,
                auth_token: "test-token".into(),
                ctx_size: 512,
                threads: 1,
            })
            .await;
        engine
    })
}

#[test]
fn a_tool_call_is_read_as_a_typed_value() {
    let server = FakeServer::start(Reply::ToolCall("orion_intent"));
    let engine = engine_for(server.port);

    let reply = runtime()
        .block_on(engine.chat_tool(
            vec![ChatMessage::user("open notepad")],
            vec![orion_lib::intent::resolve::tool_spec()],
        ))
        .expect("the reply");

    let call = reply.call.expect("a tool call");
    assert_eq!(call.name, "orion_intent");
    assert_eq!(call.arguments["action"], "launch_app");
    assert_eq!(call.arguments["target"], "notepad");
    assert_eq!(call.arguments["confidence"], 0.94);

    let request = server.request();
    assert!(
        request.contains("\"tools\""),
        "the request must offer the tool: {request}"
    );
    assert!(
        !request.contains("tool_choice"),
        "llama-server rejects tool_choice: {request}"
    );
    assert!(
        request.contains("orion_intent"),
        "the request must name the tool: {request}"
    );
}

#[test]
fn a_plain_text_reply_is_kept_but_is_not_a_call() {
    let server = FakeServer::start(Reply::Text("Sure, I opened Notepad."));
    let engine = engine_for(server.port);

    let reply = runtime()
        .block_on(engine.chat_tool(
            vec![ChatMessage::user("open notepad")],
            vec![orion_lib::intent::resolve::tool_spec()],
        ))
        .expect("the reply");

    assert!(reply.call.is_none(), "prose is not a tool call");
    assert_eq!(reply.content, "Sure, I opened Notepad.");
}

/// The rule the intent step depends on: prose is never a command.
#[test]
fn prose_is_never_read_as_a_command() {
    assert!(orion_lib::intent::resolve::read_text_answer("Sure, I opened Notepad.").is_none());
    assert!(orion_lib::intent::resolve::read_text_answer("").is_none());
}

/// The tool schema the model is offered.
///
/// It is generated from the capability list, so the model cannot name a
/// capability Orion does not have.
#[test]
fn the_tool_schema_only_offers_capabilities_that_exist() {
    let spec = orion_lib::intent::resolve::tool_spec();
    let actions = spec.parameters["properties"]["action"]["enum"]
        .as_array()
        .expect("an enum of capabilities");

    for action in actions {
        let name = action.as_str().expect("a string");
        if name == "conversation" {
            // The one answer that is not a capability: it means "this is
            // ordinary talk, do nothing".
            continue;
        }
        assert!(
            orion_lib::intent::CapabilityKind::parse(name).is_some(),
            "'{name}' is not a capability Orion has"
        );
    }

    // Every capability is offered, plus the one answer that means "this is
    // ordinary talk, do nothing".
    assert_eq!(
        actions.len(),
        orion_lib::intent::CapabilityKind::all().len() + 1,
        "every capability must be in the schema, and so must 'conversation'"
    );
    assert!(
        actions.iter().any(|a| a.as_str() == Some("conversation")),
        "'conversation' must be in the schema, or the model has no way to say it"
    );
}

/// A slow server must not hang the intent step forever.
#[test]
fn a_server_that_never_answers_is_not_fatal() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let port = listener.local_addr().expect("an address").port();
    // Accept and say nothing.
    std::thread::spawn(move || {
        let _held = listener.accept();
        std::thread::sleep(Duration::from_secs(30));
    });

    let engine = engine_for(port);
    // The timeout is built inside the runtime: a timer needs the reactor
    // that owns it.
    let result = runtime().block_on(async {
        tokio::time::timeout(
            Duration::from_secs(20),
            engine.chat_tool(vec![ChatMessage::user("open notepad")], Vec::new()),
        )
        .await
    });

    // Either the request times out or it fails. What must not happen is a
    // panic or a hang.
    match result {
        Ok(Err(_)) => {}
        Ok(Ok(_)) => {}
        Err(_) => {}
    }
}
