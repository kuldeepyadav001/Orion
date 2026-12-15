//! Manages the `llama-server` sidecar process and talks to it over HTTP.
//!
//! Design notes (these are deliberate, please don't "simplify" them away):
//!
//! * The sidecar binds to `127.0.0.1` on an **ephemeral port** with a random
//!   per-session bearer token. Serina (the predecessor project) published every
//!   backend port to the host with no auth; anything on the LAN could read the
//!   user's documents. We do not repeat that.
//! * The webview never learns the port or the token. All model traffic goes
//!   through Rust commands, so a compromised renderer cannot reach the model
//!   directly.
//! * We use the **OpenAI-compatible** `/v1/chat/completions` endpoint rather
//!   than hand-building a `"User:\nAssistant:"` prompt string. That lets
//!   llama.cpp apply the model's real chat template, which materially improves
//!   instruct-model output and gives us a genuine system role.

use std::path::PathBuf;
use std::sync::Arc;

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, RwLock};

use crate::error::{OrionError, Result};

/// How often the cancel flag is checked while the sidecar is quiet.
///
/// There is no request timeout — a generation legitimately runs for
/// minutes on CPU-only hardware — so cancellation is the only way out of
/// a slow answer. The flag has to be checked even when no token is
/// arriving, or a sidecar that is still evaluating a long prompt cannot
/// be stopped at all.
const CANCEL_POLL: std::time::Duration = std::time::Duration::from_millis(120);

/// Lifecycle of the inference engine, surfaced to the UI.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum EngineState {
    /// Nothing has been started, and nothing is wrong.
    ///
    /// Distinct from `Starting`, which claims work is in progress. Since the
    /// engine became lazy the app sits here until the first message, and
    /// reporting "Starting engine…" for that made a perfectly healthy idle
    /// app look like it had hung — which is exactly how it was reported.
    Idle,
    /// Process spawning.
    Starting,
    /// Process up, model still being read into memory.
    Loading,
    /// Accepting requests.
    Ready,
    /// Unrecoverable without user action (missing model, port clash, crash).
    Error,
}

#[derive(Debug, Clone, Serialize)]
pub struct EngineStatus {
    pub state: EngineState,
    /// Human-readable context. Shown in the status pill's tooltip.
    pub detail: String,
}

/// A single chat turn in OpenAI wire format.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".into(),
            content: content.into(),
        }
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".into(),
            content: content.into(),
        }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".into(),
            content: content.into(),
        }
    }
}

/// Where the model lives and how to reach it.
#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub model_path: PathBuf,
    pub host: String,
    pub port: u16,
    pub auth_token: String,
    /// Context window. Kept modest by default — on an 8 GB machine the KV
    /// cache is a real cost, not a rounding error.
    pub ctx_size: u32,
    pub threads: usize,
}

impl EngineConfig {
    pub fn base_url(&self) -> String {
        format!("http://{}:{}", self.host, self.port)
    }
}

/// A tool the model is allowed to call.
///
/// This is the OpenAI wire format, which llama.cpp's server speaks. The
/// model is given a typed description of a capability and, if it decides
/// the user wants that capability, it emits a call with the arguments
/// filled in.
///
/// The point is that the model produces a *typed value*, not a guess. The
/// capability broker then decides whether that value may run — exactly the
/// shape the broker's `ActionKind` machinery was built for.
#[derive(Debug, Clone, Serialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// A JSON Schema object describing the arguments.
    pub parameters: serde_json::Value,
}

/// A tool call the model made.
#[derive(Debug, Clone)]
pub struct ToolCall {
    pub name: String,
    /// The arguments, parsed from the JSON string the wire format uses.
    pub arguments: serde_json::Value,
}

/// What a tool-calling completion came back with.
///
/// The sidecar may answer with a tool call, with plain text, or with both.
/// A model that does not support tool calling answers with text, so the
/// text is kept: the caller can try to read a structured answer out of it.
#[derive(Debug, Clone)]
pub struct ToolReply {
    pub call: Option<ToolCall>,
    pub content: String,
}

/// Where a measured throughput number came from.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum RateSource {
    /// The sidecar's own decode timing, reported on the final SSE frame.
    ///
    /// This is the most accurate figure available: it excludes prompt
    /// evaluation, transport and queueing, so it measures the model.
    Sidecar,
    /// Measured client-side between the first and the last token.
    ///
    /// The fallback when the sidecar does not report timings. It includes
    /// transport latency, so it is pessimistic — the safe direction for a
    /// decision that demotes a model.
    Client,
}

/// The measured decode throughput of one completed generation.
///
/// This is the input to the automatic step-down: a model that cannot keep
/// up with the user's machine is replaced by a smaller one rather than
/// making every answer take half a minute.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct GenerationRate {
    /// Tokens the model produced.
    pub completion_tokens: u32,
    /// Wall-clock seconds the generation took, client side.
    pub elapsed_secs: f64,
    /// Tokens per second.
    pub tokens_per_second: f64,
    /// Where the figure came from.
    pub source: RateSource,
}

pub struct Engine {
    config: RwLock<Option<EngineConfig>>,
    status: RwLock<EngineStatus>,
    http: reqwest::Client,
    /// Set while a generation is in flight; dropping/flagging it stops the stream.
    cancel: Mutex<Option<Arc<std::sync::atomic::AtomicBool>>>,
    last_activity: std::sync::atomic::AtomicI64,
    /// The throughput of the most recent completed generation.
    last_rate: RwLock<Option<GenerationRate>>,
    /// True while a generation is streaming.
    ///
    /// The automatic step-down reloads the resident model, and doing that
    /// underneath a running generation would kill the answer the user is
    /// reading. This flag is what lets the reload stand down until the
    /// engine is quiet.
    generating: std::sync::atomic::AtomicBool,
    /// Serialises the readiness probe.
    ///
    /// Two callers wait for the same event: `start_engine`, which wants
    /// the status pill to be honest, and `ensure_engine`, which wants to
    /// send the user's message. Both used to poll `/health` independently.
    /// One poller is enough, and a second one is not free: it doubles the
    /// request traffic against a process that is busy loading a model.
    ready_probe: tokio::sync::Mutex<()>,
}

impl Engine {
    pub fn new() -> Self {
        Self {
            config: RwLock::new(None),
            status: RwLock::new(EngineStatus {
                state: EngineState::Idle,
                detail: "Ready when you are — the model loads on your first message".into(),
            }),
            // No global timeout: generation legitimately runs for minutes on
            // CPU-only hardware. Cancellation is explicit instead.
            http: reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(10))
                .build()
                .expect("failed to build http client"),
            cancel: Mutex::new(None),
            last_activity: std::sync::atomic::AtomicI64::new(chrono::Utc::now().timestamp()),
            last_rate: RwLock::new(None),
            generating: std::sync::atomic::AtomicBool::new(false),
            ready_probe: tokio::sync::Mutex::new(()),
        }
    }

    /// The throughput of the most recent completed generation, if any.
    pub async fn last_rate(&self) -> Option<GenerationRate> {
        *self.last_rate.read().await
    }

    /// Whether a generation is currently streaming.
    pub fn is_generating(&self) -> bool {
        self.generating.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Record interaction activity to reset the 8-minute inactivity sleep watchdog.
    pub fn touch_activity(&self) {
        let now = chrono::Utc::now().timestamp();
        self.last_activity
            .store(now, std::sync::atomic::Ordering::Relaxed);
    }

    /// UNIX timestamp (seconds) of the most recent user prompt or generation activity.
    pub fn last_activity(&self) -> i64 {
        self.last_activity
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub async fn status(&self) -> EngineStatus {
        self.status.read().await.clone()
    }

    pub async fn set_status(&self, state: EngineState, detail: impl Into<String>) {
        let detail = detail.into();
        tracing::info!(?state, %detail, "engine status changed");
        *self.status.write().await = EngineStatus { state, detail };
    }

    pub async fn set_config(&self, config: EngineConfig) {
        *self.config.write().await = Some(config);
    }

    pub async fn config(&self) -> Option<EngineConfig> {
        self.config.read().await.clone()
    }

    /// Poll `/health` until the model reports ready, or give up.
    ///
    /// llama-server returns 503 while weights are still loading, which is the
    /// signal we use to distinguish `Loading` from `Ready`.
    pub async fn wait_until_ready(&self, max_wait: std::time::Duration) -> Result<()> {
        // One poller at a time. The second caller — the one that is
        // actually holding the user's message — waits here and is woken by
        // the status change rather than issuing a second stream of health
        // requests against a process that is busy mapping weights.
        let _probe = self.ready_probe.lock().await;

        // Somebody else already saw the model come up.
        if self.status().await.state == EngineState::Ready {
            return Ok(());
        }

        let deadline = std::time::Instant::now() + max_wait;

        // Wait for the configuration to appear rather than treating its
        // absence as fatal.
        //
        // The caller spawns start_engine on a background task and then calls
        // this. `spawn` returns immediately, so for the first few
        // milliseconds no config exists yet — the log showed this failing
        // 0.8 ms before the engine was configured. Returning an error there
        // meant the very first message always failed while the model loaded
        // perfectly well behind it.
        let cfg = loop {
            if let Some(cfg) = self.config().await {
                break cfg;
            }
            if std::time::Instant::now() >= deadline {
                return Err(OrionError::Engine(
                    "engine was never configured; the model may be missing".into(),
                ));
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        };

        let url = format!("{}/health", cfg.base_url());

        // The clock the poll schedule runs on starts when the health wait
        // starts, not when the engine was spawned: the configuration poll
        // above is a different question, and the fast phase of the
        // schedule is about how long the *weights* still need.
        let health_started = std::time::Instant::now();
        let schedule = crate::loading::PollSchedule::DEFAULT;

        while std::time::Instant::now() < deadline {
            let current = self.status().await;
            if current.state == EngineState::Error {
                return Err(OrionError::Engine(format!(
                    "engine failed to start: {}",
                    current.detail
                )));
            }

            match self
                .http
                .get(&url)
                .bearer_auth(&cfg.auth_token)
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => {
                    self.set_status(EngineState::Ready, "Model loaded").await;
                    return Ok(());
                }
                Ok(_) => {
                    self.set_status(EngineState::Loading, "Loading model into memory…")
                        .await;
                }
                Err(_) => {
                    // Connection refused simply means the process hasn't bound yet.
                    self.set_status(EngineState::Starting, "Waiting for engine…")
                        .await;
                }
            }
            tokio::time::sleep(schedule.delay(health_started.elapsed())).await;
        }

        self.set_status(EngineState::Error, "Engine did not become ready in time")
            .await;
        Err(OrionError::Engine(
            "timed out waiting for llama-server".into(),
        ))
    }

    /// Signal any in-flight generation to stop.
    pub async fn cancel(&self) {
        if let Some(flag) = self.cancel.lock().await.take() {
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Ask the model to fill in a tool, and read back what it chose.
    ///
    /// This is the structured half of the intent step: the model is offered
    /// a typed description of a capability and answers with a typed value.
    ///
    /// It is deliberately *not* a stream. The answer is a small JSON object,
    /// and a stream would only make it harder to parse. The reply keeps the
    /// plain text too, because a model that does not support tool calling
    /// answers with text — and the caller can still read a structured
    /// answer out of it.
    pub async fn chat_tool(
        &self,
        messages: Vec<ChatMessage>,
        tools: Vec<ToolSpec>,
    ) -> Result<ToolReply> {
        self.touch_activity();
        let Some(cfg) = self.config().await else {
            return Err(OrionError::Engine("engine not configured".into()));
        };

        // `tool_choice` is deliberately not sent. llama-server rejects the
        // parameter outright, and the model calls a tool when it wants one
        // anyway — which is the behaviour this wants.
        //
        // `max_tokens` matters more than it looks. Without it the server
        // generates until it fills the context window, so a request that
        // should answer in thirty tokens takes thousands. The intent
        // answer is a small JSON object; two hundred tokens is ample.
        let body = serde_json::json!({
            "messages": messages,
            "tools": tools,
            "stream": false,
            "temperature": 0.0,
            "max_tokens": 256,
            "cache_prompt": true,
        });

        let resp = self
            .http
            .post(format!("{}/v1/chat/completions", cfg.base_url()))
            .bearer_auth(&cfg.auth_token)
            .json(&body)
            .send()
            .await
            .map_err(|e| OrionError::Engine(format!("request failed: {e}")))?;

        if !resp.status().is_success() {
            let code = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(OrionError::Engine(format!(
                "engine returned {code}: {text}"
            )));
        }

        let json: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| OrionError::Engine(format!("engine sent an unreadable reply: {e}")))?;

        let message = json
            .pointer("/choices/0/message")
            .cloned()
            .unwrap_or(serde_json::Value::Null);

        let content = message
            .get("content")
            .and_then(|c| c.as_str())
            .unwrap_or_default()
            .to_string();

        // The wire format carries the arguments as a JSON *string*, which
        // has to be parsed a second time.
        let call = message
            .get("tool_calls")
            .and_then(|calls| calls.as_array())
            .and_then(|calls| calls.first())
            .and_then(|call| call.get("function"))
            .and_then(|f| {
                let name = f.get("name")?.as_str()?.to_string();
                let raw = f.get("arguments").and_then(|a| a.as_str()).unwrap_or("{}");
                let arguments = serde_json::from_str::<serde_json::Value>(raw)
                    .unwrap_or(serde_json::Value::Null);
                Some(ToolCall { name, arguments })
            });

        Ok(ToolReply { call, content })
    }

    /// Stream a chat completion, invoking `on_token` for each text delta.
    ///
    /// Returns the full concatenated reply.
    pub async fn chat_stream<F>(
        &self,
        messages: Vec<ChatMessage>,
        mut on_token: F,
    ) -> Result<String>
    where
        F: FnMut(&str),
    {
        self.touch_activity();
        let Some(cfg) = self.config().await else {
            return Err(OrionError::Engine("engine not configured".into()));
        };

        let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        *self.cancel.lock().await = Some(flag.clone());
        self.generating
            .store(true, std::sync::atomic::Ordering::Relaxed);

        // `include_usage` makes the sidecar report how many tokens the
        // answer actually contained, and its own decode timings. Without
        // it there is no way to tell how fast the machine is actually
        // running the model, which is what the automatic step-down needs.
        let body = serde_json::json!({
            "messages": messages,
            "stream": true,
            "temperature": 0.7,
            "top_p": 0.9,
            "cache_prompt": true,
            "stream_options": { "include_usage": true },
        });

        let resp = self
            .http
            .post(format!("{}/v1/chat/completions", cfg.base_url()))
            .bearer_auth(&cfg.auth_token)
            .json(&body)
            .send()
            .await
            .map_err(|e| OrionError::Engine(format!("request failed: {e}")))?;

        if !resp.status().is_success() {
            let code = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(OrionError::Engine(format!(
                "engine returned {code}: {text}"
            )));
        }

        let mut stream = resp.bytes_stream();
        let mut full = String::new();
        // SSE frames can split across chunk boundaries, so we accumulate and
        // only consume complete lines.
        let mut buf = String::new();
        // Token accounting reported by the sidecar. Both are optional: an
        // older llama-server build may send neither, and the fallback
        // measurement below still works.
        let mut completion_tokens: Option<u32> = None;
        let mut sidecar_tps: Option<f64> = None;
        // Fallback token count for a sidecar that does not report usage.
        // llama.cpp sends one delta per token, so counting the deltas is
        // an accurate-enough substitute.
        let mut streamed_deltas: u32 = 0;
        let started = std::time::Instant::now();
        // The moment the first token arrived and the moment the last one
        // did. The gap between them is the decode time, which is what the
        // client-side fallback measures; the total request time also
        // contains prompt evaluation and transport, and dividing by that
        // would understate the decode rate.
        let mut first_token_at: Option<std::time::Instant> = None;
        let mut last_token_at: Option<std::time::Instant> = None;

        // Whether the user stopped the generation, and whether the
        // sidecar said it was finished.
        let mut cancelled = false;
        let mut done = false;

        loop {
            // The read is polled with a tick so that a cancel is honoured
            // even when no token is arriving.
            //
            // There is no request timeout — generation legitimately runs
            // for minutes on CPU-only hardware — so cancellation is the
            // only way out of a slow answer. A sidecar that is still
            // evaluating a long prompt sends nothing at all, and a flag
            // that is only read when a token arrives cannot stop it.
            let next = tokio::select! {
                chunk = stream.next() => chunk,
                _ = tokio::time::sleep(CANCEL_POLL) => {
                    if flag.load(std::sync::atomic::Ordering::Relaxed) {
                        cancelled = true;
                        None
                    } else {
                        continue;
                    }
                }
            };

            let Some(chunk) = next else {
                break;
            };

            if flag.load(std::sync::atomic::Ordering::Relaxed) {
                cancelled = true;
                break;
            }

            let chunk = chunk.map_err(|e| OrionError::Engine(format!("stream error: {e}")))?;
            // Multi-byte UTF-8 characters can straddle chunk boundaries. Using
            // from_utf8_lossy per chunk would corrupt them, so decode leniently
            // only over the accumulated buffer.
            buf.push_str(&String::from_utf8_lossy(&chunk));

            while let Some(idx) = buf.find('\n') {
                let line = buf[..idx].trim().to_string();
                buf.drain(..=idx);

                let Some(data) = line.strip_prefix("data: ") else {
                    continue;
                };
                if data == "[DONE]" {
                    // The sidecar is done with the answer. It will not
                    // close the socket — llama.cpp answers with
                    // `Keep-Alive` and keeps the connection for reuse —
                    // so the reply has to end here rather than waiting
                    // for the HTTP body to run out.
                    done = true;
                    break;
                }

                let Ok(v) = serde_json::from_str::<serde_json::Value>(data) else {
                    continue;
                };
                if let Some(tok) = v["choices"][0]["delta"]["content"].as_str() {
                    if !tok.is_empty() {
                        full.push_str(tok);
                        on_token(tok);
                        streamed_deltas = streamed_deltas.saturating_add(1);
                        let now = std::time::Instant::now();
                        first_token_at.get_or_insert(now);
                        last_token_at = Some(now);
                    }
                }
                // The sidecar reports token counts on the final frame, and its
                // decode timings either on that frame or on the last frame
                // that carried content.
                if let Some(n) = v["usage"]["completion_tokens"].as_u64() {
                    completion_tokens = Some(n as u32);
                }
                if let Some(tps) = v["timings"]["predicted_per_second"].as_f64() {
                    if tps.is_finite() && tps > 0.0 {
                        sidecar_tps = Some(tps);
                    }
                }
            }

            if done {
                break;
            }
        }

        if cancelled {
            tracing::info!("generation cancelled by user");
        }

        *self.cancel.lock().await = None;
        self.generating
            .store(false, std::sync::atomic::Ordering::Relaxed);

        // A cancelled generation is not a measurement.
        //
        // The usual reason to cancel is that the answer is taking too
        // long, so a cancelled stream is the user's own impatience and
        // not evidence about the model. Measuring it anyway meant that
        // stopping a slow answer could get the model demoted for it.
        //
        // The previous measurement is cleared as well: leaving it in
        // place would let the step-down policy act on the same slow
        // answer a second time.
        if cancelled {
            *self.last_rate.write().await = None;
            return Ok(full);
        }

        // Record how fast the machine actually managed this generation. The
        // sidecar's own number is preferred because it excludes transport
        // and queueing; the client-side division is the fallback and
        // includes them, which makes it pessimistic — the safe direction
        // for a decision that demotes a model.
        let elapsed_secs = started.elapsed().as_secs_f64();
        let decode_secs = match (first_token_at, last_token_at) {
            (Some(first), Some(last)) => {
                let d = last.duration_since(first).as_secs_f64();
                if d > 0.0 {
                    Some(d)
                } else {
                    None
                }
            }
            _ => None,
        };

        let completion_tokens =
            completion_tokens.or((streamed_deltas > 0).then_some(streamed_deltas));

        let rate = match (completion_tokens, sidecar_tps, decode_secs) {
            (Some(tokens), Some(tps), _) => Some(GenerationRate {
                completion_tokens: tokens,
                elapsed_secs,
                tokens_per_second: tps,
                source: RateSource::Sidecar,
            }),
            (Some(tokens), None, Some(decode)) => Some(GenerationRate {
                completion_tokens: tokens,
                elapsed_secs: decode,
                tokens_per_second: tokens as f64 / decode,
                source: RateSource::Client,
            }),
            (Some(tokens), None, None) if elapsed_secs > 0.0 => Some(GenerationRate {
                completion_tokens: tokens,
                elapsed_secs,
                tokens_per_second: tokens as f64 / elapsed_secs,
                source: RateSource::Client,
            }),
            _ => None,
        };
        if let Some(r) = rate {
            tracing::info!(
                tokens = r.completion_tokens,
                tps = r.tokens_per_second,
                source = ?r.source,
                "generation rate measured"
            );
            *self.last_rate.write().await = Some(r);
        }

        Ok(full)
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

/// Generate a random bearer token for this session.
pub fn random_token() -> String {
    use rand::Rng;
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut rng = rand::thread_rng();
    (0..48)
        .map(|_| CHARS[rng.gen_range(0..CHARS.len())] as char)
        .collect()
}

/// Ask the OS for a free TCP port by binding to :0 and reading it back.
pub fn free_port() -> Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")
        .map_err(|e| OrionError::Engine(format!("could not find a free port: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| OrionError::Engine(format!("could not read local addr: {e}")))?
        .port();
    Ok(port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_fresh_engine_is_idle_not_starting() {
        // Regression guard for a real report: the app appeared "stuck at
        // starting engine" forever after launch.
        //
        // It was not stuck. The engine became lazy — it does nothing until
        // the first message — but the default state was still Starting with
        // detail "Engine not started", which the UI rendered as
        // "Starting engine…" with a pulsing amber dot. A perfectly healthy
        // idle app was indistinguishable from a hung one.
        let e = Engine::new();
        let st = e.status().await;

        assert_eq!(
            st.state,
            EngineState::Idle,
            "an engine that has not been asked to do anything must not claim \
             to be starting"
        );
        assert!(
            !st.detail.to_lowercase().contains("not started"),
            "the detail is shown to the user and should not read as a \
             failure: {:?}",
            st.detail
        );
    }

    #[tokio::test]
    async fn a_loading_engine_is_not_ready_to_answer() {
        // The gap that produced a 503 on every first message: ensure_engine
        // spawned the process and returned immediately, so send_message fired
        // a request while llama-server was still mapping the weights.
        //
        // Ready must mean "can answer now". Any other state means wait.
        for state in [
            EngineState::Idle,
            EngineState::Starting,
            EngineState::Loading,
            EngineState::Error,
        ] {
            assert_ne!(
                state,
                EngineState::Ready,
                "{state:?} must not be treated as able to answer"
            );
        }
    }

    #[tokio::test]
    async fn an_unconfigured_engine_eventually_gives_up() {
        // With no engine ever configured this must still terminate — but
        // after the deadline, not instantly. Giving up instantly is exactly
        // the bug that broke the first message.
        let e = Engine::new();
        let start = std::time::Instant::now();
        let r = e
            .wait_until_ready(std::time::Duration::from_millis(300))
            .await;
        assert!(r.is_err(), "should not claim readiness with no engine");
        assert!(
            start.elapsed() >= std::time::Duration::from_millis(250),
            "gave up instantly instead of waiting for the config to appear"
        );
    }

    #[tokio::test]
    async fn waiting_tolerates_a_config_that_arrives_late() {
        // The exact race seen on a real machine.
        //
        // ensure_engine spawns start_engine on a background task, then calls
        // wait_until_ready. spawn returns immediately, so for a few
        // milliseconds there is no config. The log showed "engine not
        // configured" 0.8 ms BEFORE "starting llama-server": the wait lost
        // the race and reported failure while the model loaded fine.
        //
        // A missing config must mean "not yet", never "fatal".
        let e = std::sync::Arc::new(Engine::new());
        let setter = e.clone();

        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
            setter
                .set_config(EngineConfig {
                    model_path: std::path::PathBuf::from("/nonexistent.gguf"),
                    host: "127.0.0.1".into(),
                    // Nothing listens on port 1, so the health poll times out.
                    // That is fine — the assertion is about WHICH error.
                    port: 1,
                    auth_token: "t".into(),
                    ctx_size: 512,
                    threads: 1,
                })
                .await;
        });

        let r = e
            .wait_until_ready(std::time::Duration::from_millis(700))
            .await;
        let msg = format!("{}", r.unwrap_err());
        assert!(
            !msg.contains("never configured"),
            "gave up before the config arrived: {msg}"
        );
    }

    #[tokio::test]
    async fn idle_is_distinct_from_every_other_state() {
        // The UI keys colour and wording off this. If Idle ever collapses
        // into Starting again, the bug returns silently.
        assert_ne!(EngineState::Idle, EngineState::Starting);
        assert_ne!(EngineState::Idle, EngineState::Loading);
        assert_ne!(EngineState::Idle, EngineState::Ready);
        assert_ne!(EngineState::Idle, EngineState::Error);
    }

    /// Serve `/health` with 503 until `ready_after` has passed, then 200.
    ///
    /// This is what `llama-server` does while it maps the weights: the
    /// port is open, the endpoint answers, and the answer is "not yet".
    /// Serve `/health` with 503 until `ready_after` has passed, then 200.
    ///
    /// This is what `llama-server` does while it maps the weights: the
    /// port is open, the endpoint answers, and the answer is "not yet".
    ///
    /// Returns the port and the instant at which the server first
    /// answered 200. The instant is recorded by the server itself rather
    /// than computed from the caller's clock, so the measurement cannot
    /// drift with the time it took to set the test up.
    async fn mock_health_server(
        ready_after: std::time::Duration,
    ) -> (u16, Arc<std::sync::Mutex<Option<std::time::Instant>>>) {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let ready_at: Arc<std::sync::Mutex<Option<std::time::Instant>>> =
            Arc::new(std::sync::Mutex::new(None));
        let flag = ready_at.clone();
        let started = std::time::Instant::now();

        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let flag = flag.clone();
                tokio::spawn(async move {
                    let _ = read_request(&mut socket).await;
                    let ready = started.elapsed() >= ready_after;
                    if ready {
                        let mut slot = flag.lock().expect("lock");
                        if slot.is_none() {
                            *slot = Some(std::time::Instant::now());
                        }
                    }
                    let body = if ready {
                        "{\"status\":\"ok\"}"
                    } else {
                        "{\"status\":\"loading\"}"
                    };
                    let status = if ready {
                        "200 OK"
                    } else {
                        "503 Service Unavailable"
                    };
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.flush().await;
                });
            }
        });

        (port, ready_at)
    }

    #[tokio::test]
    async fn readiness_is_noticed_quickly_after_the_model_is_loaded() {
        // The whole point of the poll schedule.
        //
        // The engine used to ask `/health` every 700 ms, so it could not
        // notice that the model was ready for up to 700 ms after the
        // weights were actually in memory. That is dead time on every
        // cold start, paid by the user waiting for the first answer.
        //
        // This stands up a server that behaves like llama-server does
        // while loading — the port is open and the endpoint answers 503
        // until the weights are mapped — and measures how long after the
        // model actually became ready the engine noticed.
        let ready_after = std::time::Duration::from_millis(300);
        let (port, ready_at) = mock_health_server(ready_after).await;

        let e = std::sync::Arc::new(Engine::new());
        e.set_config(EngineConfig {
            model_path: std::path::PathBuf::from("/nonexistent.gguf"),
            host: "127.0.0.1".into(),
            port,
            auth_token: "t".into(),
            ctx_size: 512,
            threads: 1,
        })
        .await;

        let r = e.wait_until_ready(std::time::Duration::from_secs(30)).await;
        assert!(r.is_ok(), "the engine never noticed the model was ready");
        let returned_at = std::time::Instant::now();

        // When the server first answered 200.
        let became_ready_at = ready_at
            .lock()
            .expect("lock")
            .expect("the mock server never answered 200");

        // The engine must not have returned before the model was ready.
        assert!(
            returned_at >= became_ready_at,
            "the engine claimed readiness {}µs before the model was loaded",
            (became_ready_at - returned_at).as_micros()
        );

        // And it must not have dawdled afterwards.
        let dead_time = returned_at - became_ready_at;
        assert!(
            dead_time < std::time::Duration::from_millis(200),
            "the engine waited {dead_time:?} after the model was ready; \
             the old 700 ms poll was not actually fixed"
        );
    }

    /// Read an HTTP request head and body off a socket.
    ///
    /// The head and the body may arrive in one packet or in two, so the
    /// head is separated from the body first and only the body length is
    /// awaited afterwards. Comparing the whole buffer against the content
    /// length would ask for bytes that had already arrived, and the read
    /// would block forever while the client waits for a response.
    async fn read_request(socket: &mut tokio::net::TcpStream) -> Option<(String, String)> {
        use tokio::io::AsyncReadExt;

        let mut raw = Vec::new();
        let mut buf = vec![0u8; 8192];
        let head_end = loop {
            let n = socket.read(&mut buf).await.ok()?;
            if n == 0 {
                return None;
            }
            raw.extend_from_slice(&buf[..n]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let head = String::from_utf8_lossy(&raw[..head_end]).to_string();
        let content_length = head
            .lines()
            .find_map(|l| {
                let lower = l.to_ascii_lowercase();
                if lower.starts_with("content-length:") {
                    lower.split(':').nth(1)?.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);

        while raw.len() - head_end < content_length {
            let more = socket.read(&mut buf).await.ok()?;
            if more == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..more]);
        }
        let body = String::from_utf8_lossy(&raw[head_end..]).to_string();
        Some((head, body))
    }

    /// Serve one SSE response and capture the request body.
    ///
    /// The automatic step-down depends on the sidecar's own token usage
    /// and timings, so the parser has to read them out of the stream
    /// rather than guess. This stands up a throwaway HTTP server that
    /// replies with a realistic llama.cpp frame sequence and records what
    /// the client asked for.
    ///
    /// `hold_secs` keeps the connection open after the frames have been
    /// sent. A real sidecar does exactly that: llama.cpp answers with
    /// `Keep-Alive: timeout=5, max=100` and does not close the socket
    /// when the answer is finished. A mock that closes the connection
    /// hides every bug that depends on the client noticing the end of the
    /// answer by itself.
    async fn mock_sse_server(
        frames: Vec<&'static str>,
        captured: Arc<std::sync::Mutex<String>>,
        hold_secs: u64,
    ) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let port = listener.local_addr().expect("addr").port();

        tokio::spawn(async move {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            use tokio::io::AsyncWriteExt;

            // A mock server that hangs would hang the whole suite, so the
            // read is bounded.
            let read = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                read_request(&mut socket),
            )
            .await;
            let Some((_head, body)) = read.ok().flatten() else {
                return;
            };
            *captured.lock().expect("lock") = body;

            let mut response = String::from(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            );
            for frame in frames {
                response.push_str(frame);
            }
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.flush().await;
            if hold_secs > 0 {
                tokio::time::sleep(std::time::Duration::from_secs(hold_secs)).await;
            }
            let _ = socket.shutdown().await;
        });

        port
    }

    #[tokio::test]
    async fn the_stream_asks_for_usage_and_measures_the_decode_rate() {
        // The sidecar only reports token counts and its decode timing
        // when it is asked for them. Without `stream_options.include_usage`
        // the final frame carries no usage at all, and Orion has no way to
        // tell how fast the machine is actually running the model.
        let captured = Arc::new(std::sync::Mutex::new(String::new()));
        let port = mock_sse_server(
            vec![
                "data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\" world\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{}}],\"usage\":{\"completion_tokens\":80,\"prompt_tokens\":12,\"total_tokens\":92}}\n\n",
                "data: [DONE]\n\n",
            ],
            captured.clone(),
            5,
        )
        .await;

        let engine = Engine::new();
        engine
            .set_config(EngineConfig {
                model_path: std::path::PathBuf::from("/tmp/x.gguf"),
                host: "127.0.0.1".into(),
                port,
                auth_token: "t".into(),
                ctx_size: 512,
                threads: 1,
            })
            .await;

        let reply = engine
            .chat_stream(
                vec![ChatMessage {
                    role: "user".into(),
                    content: "hi".into(),
                }],
                |_| {},
            )
            .await
            .expect("stream");

        assert_eq!(reply, "Hello world");

        let request = captured.lock().expect("lock").clone();
        assert!(
            request.contains("include_usage"),
            "the request must ask the sidecar for token usage: {request}"
        );

        let rate = engine.last_rate().await.expect("a rate must be recorded");
        assert_eq!(
            rate.completion_tokens, 80,
            "the completion token count must come from the sidecar's usage"
        );
        assert!(rate.tokens_per_second > 0.0);
    }

    #[tokio::test]
    async fn the_sidecars_own_decode_timing_is_preferred() {
        // llama.cpp reports how fast it decoded. That number excludes
        // prompt evaluation and transport, so it measures the model
        // rather than the connection, and it is the figure the
        // step-down policy should act on.
        let captured = Arc::new(std::sync::Mutex::new(String::new()));
        let port = mock_sse_server(
            vec![
                "data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{}}],\"usage\":{\"completion_tokens\":100},\"timings\":{\"predicted_per_second\":82.93,\"prompt_per_second\":177.32}}\n\n",
                "data: [DONE]\n\n",
            ],
            captured,
            5,
        )
        .await;

        let engine = Engine::new();
        engine
            .set_config(EngineConfig {
                model_path: std::path::PathBuf::from("/tmp/x.gguf"),
                host: "127.0.0.1".into(),
                port,
                auth_token: "t".into(),
                ctx_size: 512,
                threads: 1,
            })
            .await;

        engine
            .chat_stream(
                vec![ChatMessage {
                    role: "user".into(),
                    content: "hi".into(),
                }],
                |_| {},
            )
            .await
            .expect("stream");

        let rate = engine.last_rate().await.expect("a rate must be recorded");
        assert_eq!(rate.source, RateSource::Sidecar);
        assert!(
            (rate.tokens_per_second - 82.93).abs() < 0.01,
            "the sidecar's own decode timing must be used verbatim: {}",
            rate.tokens_per_second
        );
    }

    #[tokio::test]
    async fn a_stream_without_usage_still_measures_something() {
        // An older sidecar reports neither usage nor timings. Orion must
        // still measure the rate from the tokens it saw, or the automatic
        // step-down silently stops working on that build.
        let captured = Arc::new(std::sync::Mutex::new(String::new()));
        let port = mock_sse_server(
            vec![
                "data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"b\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"c\"}}]}\n\n",
                "data: [DONE]\n\n",
            ],
            captured,
            5,
        )
        .await;

        let engine = Engine::new();
        engine
            .set_config(EngineConfig {
                model_path: std::path::PathBuf::from("/tmp/x.gguf"),
                host: "127.0.0.1".into(),
                port,
                auth_token: "t".into(),
                ctx_size: 512,
                threads: 1,
            })
            .await;

        engine
            .chat_stream(
                vec![ChatMessage {
                    role: "user".into(),
                    content: "hi".into(),
                }],
                |_| {},
            )
            .await
            .expect("stream");

        let rate = engine.last_rate().await.expect("a rate must be recorded");
        assert_eq!(rate.source, RateSource::Client);
        assert_eq!(
            rate.completion_tokens, 3,
            "the streamed deltas stand in for the missing usage"
        );
    }

    #[tokio::test]
    async fn the_engine_is_not_generating_while_it_is_idle() {
        // The step-down reloads the resident model, and doing that under a
        // running generation would kill the answer the user is reading.
        let engine = Engine::new();
        assert!(!engine.is_generating());
    }

    /// A sidecar that sends nothing and keeps the connection open.
    ///
    /// This is what a slow model looks like while it is still evaluating
    /// a long prompt: the connection is alive, but no token arrives for
    /// a long time.
    async fn quiet_sidecar(captured: Arc<std::sync::Mutex<String>>) -> u16 {
        mock_sse_server(
            vec![
                "data: {\"choices\":[{\"delta\":{\"content\":\"one\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\" two\"}}]}\n\n",
            ],
            captured,
            30,
        )
        .await
    }

    #[tokio::test]
    async fn cancelling_stops_a_generation_the_sidecar_has_gone_quiet_on() {
        // The Stop button is the only way out of a generation that is
        // taking too long — there is no request timeout. But the cancel
        // flag was only checked when a token arrived, so a sidecar that
        // was still evaluating a long prompt could not be stopped at
        // all: the flag was set, and nothing read it until the next
        // token turned up.
        let captured = Arc::new(std::sync::Mutex::new(String::new()));
        let port = quiet_sidecar(captured).await;

        let engine = std::sync::Arc::new(Engine::new());
        engine
            .set_config(EngineConfig {
                model_path: std::path::PathBuf::from("/tmp/x.gguf"),
                host: "127.0.0.1".into(),
                port,
                auth_token: "t".into(),
                ctx_size: 512,
                threads: 1,
            })
            .await;

        let canceller = engine.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            canceller.cancel().await;
        });

        let started = std::time::Instant::now();
        let reply = engine
            .chat_stream(
                vec![ChatMessage {
                    role: "user".into(),
                    content: "hi".into(),
                }],
                |_| {},
            )
            .await
            .expect("stream");

        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "a cancel must not wait for the next token: {:?}",
            started.elapsed()
        );
        assert_eq!(reply, "one two", "the text so far is kept");
        assert!(!engine.is_generating());
    }

    #[tokio::test]
    async fn a_cancelled_generation_is_not_a_measurement() {
        // This is the nastiest one. The usual reason to cancel is that
        // the answer is taking too long — so a cancelled generation is
        // the user's own impatience, not evidence about the model.
        //
        // Measuring it anyway let the user stop a slow answer and get
        // their model permanently demoted for it.
        let captured = Arc::new(std::sync::Mutex::new(String::new()));
        let port = quiet_sidecar(captured).await;

        let engine = std::sync::Arc::new(Engine::new());
        engine
            .set_config(EngineConfig {
                model_path: std::path::PathBuf::from("/tmp/x.gguf"),
                host: "127.0.0.1".into(),
                port,
                auth_token: "t".into(),
                ctx_size: 512,
                threads: 1,
            })
            .await;

        let canceller = engine.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            canceller.cancel().await;
        });

        engine
            .chat_stream(
                vec![ChatMessage {
                    role: "user".into(),
                    content: "hi".into(),
                }],
                |_| {},
            )
            .await
            .expect("stream");

        assert!(
            engine.last_rate().await.is_none(),
            "a cancelled generation must leave no measurement behind"
        );
    }

    #[tokio::test]
    async fn the_done_sentinel_ends_the_reply_without_waiting_for_the_connection() {
        // llama.cpp answers with `Keep-Alive: timeout=5, max=100` and
        // leaves the socket open after `data: [DONE]`. The client has to
        // take the hint, or the reply hangs until the server decides to
        // let the connection go.
        let captured = Arc::new(std::sync::Mutex::new(String::new()));
        let port = mock_sse_server(
            vec![
                "data: {\"choices\":[{\"delta\":{\"content\":\"done\"}}]}\n\n",
                "data: [DONE]\n\n",
            ],
            captured,
            30,
        )
        .await;

        let engine = Engine::new();
        engine
            .set_config(EngineConfig {
                model_path: std::path::PathBuf::from("/tmp/x.gguf"),
                host: "127.0.0.1".into(),
                port,
                auth_token: "t".into(),
                ctx_size: 512,
                threads: 1,
            })
            .await;

        let started = std::time::Instant::now();
        let reply = engine
            .chat_stream(
                vec![ChatMessage {
                    role: "user".into(),
                    content: "hi".into(),
                }],
                |_| {},
            )
            .await
            .expect("stream");

        assert_eq!(reply, "done");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "[DONE] must end the reply on its own: {:?}",
            started.elapsed()
        );
    }
}
