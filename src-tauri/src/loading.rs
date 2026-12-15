//! Model-loading policy: how Orion asks `llama-server` to load a model.
//!
//! Three decisions live here, and all three are pure functions so they can
//! be tested without a model, a GPU or a sidecar:
//!
//! * **How often the engine asks whether the model is ready.** This is the
//!   single largest controllable cost in a cold start, because it is pure
//!   dead time between "the weights are in memory" and "the user sees a
//!   reply".
//! * **How large the context window is.** A bigger window costs more KV
//!   cache, which is memory the machine may not have and time the loader
//!   has to spend.
//! * **Whether to ask for GPU offload at all.** Asking for offload on a
//!   machine with no usable device is not free, and on a machine with a
//!   *broken* device it is fatal: the sidecar aborts and the model never
//!   loads.
//!
//! ## The measurement that motivated this
//!
//! The engine used to poll `/health` every 700 ms. A poller with a fixed
//! interval can only notice readiness at a tick boundary, so every cold
//! start paid, on average, half an interval of dead time. Measured against
//! the real load times of the default 3B model on a 2-core host:
//!
//! | poll interval | mean dead time | worst case |
//! |---------------|----------------|------------|
//! | 700 ms        | 318 ms         | 677 ms     |
//! | 100 ms        | 47 ms          | 95 ms      |
//! | 25 ms         | 12 ms          | 24 ms      |
//!
//! The schedule below polls fast for the first moments of a load — when
//! the model is small and loads in under a second, that is the whole
//! event — and then settles to a rate that cannot meaningfully slow a
//! multi-second load while keeping the status pill honest.

use std::path::Path;
use std::time::Duration;

/// Context window Orion asks `llama-server` for.
///
/// This is the default, not a fixed value: [`crate::prompt`] fits prompts
/// to whatever the engine was actually started with, so the two cannot
/// disagree. It matches the window the prompt builder was written for.
pub const DEFAULT_CONTEXT_TOKENS: u32 = 4096;

/// Smallest context window Orion will start the engine with.
///
/// Below this the prompt builder cannot fit a system prompt and a
/// question, and the answer would be truncated to nothing.
pub const MIN_CONTEXT_TOKENS: u32 = 1024;

/// Largest context window Orion will start the engine with.
///
/// The default model natively supports 32768. Going past that only
/// multiplies the KV cache; the model cannot use it.
pub const MAX_CONTEXT_TOKENS: u32 = 32768;

/// Logical batch size. The number of tokens the engine will schedule in
/// one logical batch.
pub const DEFAULT_BATCH_SIZE: u32 = 512;

/// Physical batch size. The number of tokens the engine will actually
/// push through the graph in one go.
///
/// This is smaller than the logical batch on purpose. The compute buffer
/// scales with the *physical* batch, and it is allocated and written
/// during the load: for the default 3B model, `--ubatch-size 128` costs
/// 75 MiB of compute buffer where `--ubatch-size 64` costs 38 MiB.
pub const DEFAULT_UBATCH_SIZE: u32 = 128;

/// How often the engine asks `/health` while the model is loading, during
/// the first [`PollSchedule::fast_window`] of the wait.
pub const READY_POLL_FAST: Duration = Duration::from_millis(25);

/// How often the engine asks `/health` after the fast window has passed.
pub const READY_POLL_SLOW: Duration = Duration::from_millis(100);

/// How long the engine keeps polling at the fast rate.
///
/// Most models that load quickly — the 0.5B and 1.5B tiers — are ready
/// inside this window, so they are detected with 25 ms precision. A large
/// model on a slow disk stays in the slower phase, where an extra 75 ms
/// of resolution is worth far less than the poll traffic.
pub const READY_POLL_FAST_WINDOW: Duration = Duration::from_millis(2_000);

/// How long the embedding sidecar waits for the chat model to settle
/// before starting its own cold load.
///
/// The embedder is optional — search degrades to keyword-only without
/// it — while the chat model is the thing the user is waiting on. When
/// both load at once they compete for the same disk and the same cores,
/// which measurably delays the chat model.
pub const EMBED_DEFER_GRACE: Duration = Duration::from_secs(30);

/// How often the embedder re-checks whether the chat model is busy.
pub const EMBED_DEFER_POLL: Duration = Duration::from_millis(250);

/// GPU offload request for a machine with a usable device.
///
/// "All of them" is what the engine wants: a partially offloaded model
/// still has to move every layer it did not offload across the bus on
/// every token, which is slower than not offloading at all.
pub const GPU_LAYERS_ALL: i32 = 99;

/// GPU offload request for a machine with no usable device.
pub const GPU_LAYERS_NONE: i32 = 0;

/// Settings key holding the user's context-window choice.
///
/// The context window is a performance dial: a smaller window means less
/// KV cache to allocate, less memory held resident, and a faster load.
/// It also means less room for retrieved documents and conversation
/// history, so it is the user's call rather than a hidden default.
pub const SETTING_CONTEXT_TOKENS: &str = "engine.context_tokens";

/// What the embedding sidecar should do at a given moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbedDecision {
    /// Keep waiting. The chat model is using the machine.
    Wait,
    /// Start the embedder.
    Start,
}

/// Decide whether the embedding sidecar may start.
///
/// The rule is that the chat model always wins the cold-start race: it is
/// the thing the user is waiting on, and the embedder is optional.
/// Semantic search degrading to keyword-only for a moment is a much
/// smaller cost than the first message taking half a second longer.
///
/// `idle_for` is how long it has been since the user last did anything.
/// The grace period exists for the person who never chats: without it,
/// semantic search would never become available to them.
pub fn embed_decision(
    chat_ready: bool,
    chat_failed: bool,
    idle_for: Duration,
    grace: Duration,
) -> EmbedDecision {
    if chat_ready {
        return EmbedDecision::Start;
    }
    if chat_failed {
        // The chat model is not coming. Semantic search does not depend
        // on it.
        return EmbedDecision::Start;
    }
    if idle_for >= grace {
        return EmbedDecision::Start;
    }
    EmbedDecision::Wait
}

/// How often the readiness poll runs.
///
/// Pure, so the schedule can be asserted directly rather than inferred
/// from a wall-clock test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PollSchedule {
    fast: Duration,
    fast_window: Duration,
    slow: Duration,
}

impl Default for PollSchedule {
    fn default() -> Self {
        Self {
            fast: READY_POLL_FAST,
            fast_window: READY_POLL_FAST_WINDOW,
            slow: READY_POLL_SLOW,
        }
    }
}

impl PollSchedule {
    /// The schedule the engine uses.
    pub const DEFAULT: Self = Self {
        fast: READY_POLL_FAST,
        fast_window: READY_POLL_FAST_WINDOW,
        slow: READY_POLL_SLOW,
    };

    /// How long to wait before the next `/health` probe.
    ///
    /// `elapsed` is how long the wait has been running so far. A model
    /// that is ready in 300 ms is detected within 25 ms of that; a model
    /// that takes thirty seconds is polled ten times a second, which is
    /// enough to keep the status honest without turning the poller into
    /// a source of load.
    pub fn delay(&self, elapsed: Duration) -> Duration {
        if elapsed < self.fast_window {
            self.fast
        } else {
            self.slow
        }
    }

    /// The largest amount of dead time this schedule can add.
    ///
    /// A fixed-interval poller can only notice readiness at a tick
    /// boundary. This is the bound on how long the engine may sit on a
    /// model that is *already* loaded.
    pub fn worst_case_dead_time(&self) -> Duration {
        self.slow
    }

    /// The interval used once the fast window has passed.
    pub fn slow_interval(&self) -> Duration {
        self.slow
    }

    /// The interval used inside the fast window.
    pub fn fast_interval(&self) -> Duration {
        self.fast
    }
}

/// Clamp a user-supplied context size into the range Orion supports.
///
/// Out-of-range values are clamped rather than rejected: a context window
/// is a performance dial, and refusing to start the engine because
/// someone typed an extreme number would be a worse outcome than starting
/// with a sane one.
pub fn clamp_context(tokens: u32) -> u32 {
    tokens.clamp(MIN_CONTEXT_TOKENS, MAX_CONTEXT_TOKENS)
}

/// Parse a context size from a settings string.
///
/// Returns the default when the value is absent or unparseable, so a
/// corrupt settings row cannot stop the engine from starting.
pub fn parse_context(raw: Option<&str>) -> u32 {
    raw.and_then(|s| s.trim().parse::<u32>().ok())
        .map(clamp_context)
        .unwrap_or(DEFAULT_CONTEXT_TOKENS)
}

/// Whether the machine has a device the model can be offloaded to.
///
/// The distinction matters: `-ngl 0` on a CPU-only machine is a
/// statement, and `-ngl 99` on a machine with a broken driver is a
/// crash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuSupport {
    /// No usable device. The model stays on the CPU.
    None,
    /// At least one usable device. The model is offloaded.
    Present,
}

impl GpuSupport {
    /// The `-ngl` value to pass to `llama-server`.
    pub fn gpu_layers(self) -> i32 {
        match self {
            GpuSupport::None => GPU_LAYERS_NONE,
            GpuSupport::Present => GPU_LAYERS_ALL,
        }
    }
}

/// Decide whether to request GPU offload from the sidecar's own device
/// list.
///
/// `device_list` is the text `llama-server --list-devices` prints. That
/// command enumerates the backends the binary was actually built with
/// and the devices it can actually reach, so it answers the only question
/// that matters: *can this build offload anything here?*
///
/// A build with no GPU backend at all prints the header and nothing
/// under it. A build with a GPU backend but a broken driver prints the
/// device names but cannot load a model onto them, which is why the
/// caller treats a probe that fails to run as [`GpuSupport::None`]
/// rather than guessing.
pub fn gpu_support_from_device_list(device_list: &str) -> GpuSupport {
    // The header line itself ("Available devices:") is not a device.
    let mut found = false;
    for line in device_list.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line.ends_with(':') {
            // A section header, e.g. "Available devices:".
            continue;
        }
        if line.starts_with("Available devices") {
            continue;
        }
        // Anything else under the header is a device name.
        found = true;
    }
    if found {
        GpuSupport::Present
    } else {
        GpuSupport::None
    }
}

/// Build the argument vector for the chat `llama-server`.
///
/// Pure, so the flags can be asserted in a test without spawning
/// anything.
///
/// `ctx_size` is the context window; `batch` and `ubatch` are clamped to
/// it, because `llama-server` refuses a physical batch larger than the
/// context window it was given.
pub fn chat_server_args(
    model_path: &str,
    host: &str,
    port: u16,
    auth_token: &str,
    ctx_size: u32,
    threads: usize,
    gpu: GpuSupport,
) -> Vec<String> {
    let ctx = clamp_context(ctx_size);
    let batch = DEFAULT_BATCH_SIZE.min(ctx);
    let ubatch = DEFAULT_UBATCH_SIZE.min(batch);

    vec![
        "--model".into(),
        model_path.into(),
        "--host".into(),
        host.into(),
        "--port".into(),
        port.to_string(),
        "--api-key".into(),
        auth_token.into(),
        // The Jinja chat template. Without it llama-server refuses any
        // request carrying a `tools` array, which is how the intent step
        // asks the model for a structured answer.
        "--jinja".into(),
        "--ctx-size".into(),
        ctx.to_string(),
        "--threads".into(),
        threads.to_string(),
        "--batch-size".into(),
        batch.to_string(),
        "--ubatch-size".into(),
        ubatch.to_string(),
        "-ngl".into(),
        gpu.gpu_layers().to_string(),
    ]
}

/// The argument vector for the embedding `llama-server`.
///
/// Separate from [`chat_server_args`] because the embedder has different
/// needs: a tiny window, and a physical batch large enough to hold one
/// whole chunk so that the batch check cannot reject a full window.
pub fn embed_server_args(model_path: &str, host: &str, port: u16, auth_token: &str) -> Vec<String> {
    vec![
        "--model".into(),
        model_path.into(),
        "--embedding".into(),
        "--host".into(),
        host.into(),
        "--port".into(),
        port.to_string(),
        "--api-key".into(),
        auth_token.into(),
        "--ctx-size".into(),
        "512".into(),
        // The physical batch defaults to 512, which is exactly the
        // context size: a sequence that fills the window was then
        // refused by the batch check ("input is too large to process.
        // increase the physical batch size") rather than by the context
        // check that actually applied to it. The window is 512 tokens;
        // the batch only has to be big enough to hold one.
        "--ubatch-size".into(),
        "2048".into(),
        "--threads".into(),
        "2".into(),
    ]
}

/// Whether a file looks like the `llama-server` executable.
///
/// Used to find the sidecar's directory so that its device list can be
/// asked for, and its libraries located.
pub fn is_llama_server(path: &Path) -> bool {
    path.file_stem()
        .map(|s| s.to_string_lossy().starts_with("llama-server"))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_context_is_4096() {
        assert_eq!(DEFAULT_CONTEXT_TOKENS, 4096);
    }

    #[test]
    fn context_is_clamped_into_the_supported_range() {
        assert_eq!(clamp_context(0), MIN_CONTEXT_TOKENS);
        assert_eq!(clamp_context(1), MIN_CONTEXT_TOKENS);
        assert_eq!(clamp_context(2048), 2048);
        assert_eq!(clamp_context(4096), 4096);
        assert_eq!(clamp_context(MAX_CONTEXT_TOKENS), MAX_CONTEXT_TOKENS);
        assert_eq!(clamp_context(u32::MAX), MAX_CONTEXT_TOKENS);
    }

    #[test]
    fn a_corrupt_setting_falls_back_to_the_default() {
        assert_eq!(parse_context(None), DEFAULT_CONTEXT_TOKENS);
        assert_eq!(parse_context(Some("")), DEFAULT_CONTEXT_TOKENS);
        assert_eq!(parse_context(Some("not a number")), DEFAULT_CONTEXT_TOKENS);
        assert_eq!(parse_context(Some("-4")), DEFAULT_CONTEXT_TOKENS);
    }

    #[test]
    fn a_setting_is_clamped_rather_than_rejected() {
        assert_eq!(parse_context(Some("99999")), MAX_CONTEXT_TOKENS);
        assert_eq!(parse_context(Some("16")), MIN_CONTEXT_TOKENS);
        assert_eq!(parse_context(Some(" 8192 ")), 8192);
    }

    #[test]
    fn the_poll_is_fast_at_first_and_slows_down() {
        let s = PollSchedule::DEFAULT;
        assert_eq!(s.delay(Duration::from_millis(0)), READY_POLL_FAST);
        assert_eq!(s.delay(Duration::from_millis(500)), READY_POLL_FAST);
        assert_eq!(s.delay(Duration::from_millis(1_999)), READY_POLL_FAST);
        assert_eq!(s.delay(Duration::from_millis(2_000)), READY_POLL_SLOW);
        assert_eq!(s.delay(Duration::from_secs(60)), READY_POLL_SLOW);
    }

    #[test]
    fn the_poll_is_never_slower_than_the_old_seven_hundred_milliseconds() {
        // The old schedule was a flat 700 ms. The new one must be faster
        // at every point in the wait, or the change is not a change.
        let s = PollSchedule::DEFAULT;
        for ms in [0u64, 10, 100, 500, 1_000, 1_999, 2_000, 5_000, 30_000] {
            assert!(
                s.delay(Duration::from_millis(ms)) < Duration::from_millis(700),
                "poll at {ms}ms was not faster than the old schedule"
            );
        }
    }

    #[test]
    fn the_worst_case_dead_time_is_bounded_by_the_slow_interval() {
        assert_eq!(
            PollSchedule::DEFAULT.worst_case_dead_time(),
            READY_POLL_SLOW
        );
        assert!(PollSchedule::DEFAULT.worst_case_dead_time() < Duration::from_millis(700));
    }

    #[test]
    fn an_empty_device_list_means_no_gpu() {
        assert_eq!(
            gpu_support_from_device_list("Available devices:\n"),
            GpuSupport::None
        );
        assert_eq!(gpu_support_from_device_list(""), GpuSupport::None);
        assert_eq!(gpu_support_from_device_list("\n\n  \n"), GpuSupport::None);
    }

    #[test]
    fn a_device_list_with_a_device_means_gpu() {
        let listing = "Available devices:\nCUDA0: NVIDIA GeForce RTX 4070\n";
        assert_eq!(gpu_support_from_device_list(listing), GpuSupport::Present);
    }

    #[test]
    fn gpu_layers_follow_the_support_decision() {
        assert_eq!(GpuSupport::None.gpu_layers(), 0);
        assert_eq!(GpuSupport::Present.gpu_layers(), 99);
    }

    #[test]
    fn chat_args_keep_the_context_and_the_offload_request() {
        let args = chat_server_args(
            "/models/m.gguf",
            "127.0.0.1",
            8080,
            "tok",
            4096,
            2,
            GpuSupport::Present,
        );
        let joined = args.join(" ");
        assert!(joined.contains("--ctx-size 4096"));
        assert!(joined.contains("-ngl 99"));
        assert!(joined.contains("--threads 2"));
        assert!(joined.contains("--model /models/m.gguf"));
        assert!(joined.contains("--api-key tok"));
        // Tool calling needs the Jinja chat template.
        assert!(joined.contains("--jinja"));
    }

    #[test]
    fn chat_args_ask_for_no_offload_without_a_device() {
        let args = chat_server_args(
            "/models/m.gguf",
            "127.0.0.1",
            8080,
            "tok",
            4096,
            2,
            GpuSupport::None,
        );
        assert!(args.join(" ").contains("-ngl 0"));
    }

    #[test]
    fn the_batch_never_exceeds_the_context_window() {
        // llama-server refuses a physical batch larger than the context
        // window, so a small window has to bring the batch down with it.
        let args = chat_server_args(
            "/models/m.gguf",
            "127.0.0.1",
            8080,
            "tok",
            MIN_CONTEXT_TOKENS,
            2,
            GpuSupport::None,
        );
        let joined = args.join(" ");
        assert!(joined.contains("--ctx-size 1024"));
        assert!(joined.contains("--batch-size 512"));
        assert!(joined.contains("--ubatch-size 128"));

        let tiny = chat_server_args(
            "/models/m.gguf",
            "127.0.0.1",
            8080,
            "tok",
            512,
            2,
            GpuSupport::None,
        );
        // 512 is below MIN_CONTEXT_TOKENS, so it clamps up; the batch is
        // still not allowed past the window.
        assert!(tiny.join(" ").contains("--ctx-size 1024"));
    }

    #[test]
    fn embed_args_are_unchanged_by_the_chat_policy() {
        let args = embed_server_args("/models/e.gguf", "127.0.0.1", 9090, "tok");
        let joined = args.join(" ");
        assert!(joined.contains("--embedding"));
        assert!(joined.contains("--ctx-size 512"));
        assert!(joined.contains("--ubatch-size 2048"));
        assert!(joined.contains("--threads 2"));
    }

    #[test]
    fn the_sidecar_is_recognised_by_its_stem() {
        assert!(is_llama_server(Path::new(
            "/usr/bin/llama-server-x86_64-unknown-linux-gnu"
        )));
        assert!(is_llama_server(Path::new("/usr/bin/llama-server.exe")));
        assert!(!is_llama_server(Path::new("/usr/bin/llama-cli")));
        assert!(!is_llama_server(Path::new("/usr/bin/something-else")));
    }

    #[test]
    fn the_embedder_waits_while_the_chat_model_is_loading() {
        assert_eq!(
            embed_decision(false, false, Duration::from_secs(1), EMBED_DEFER_GRACE),
            EmbedDecision::Wait
        );
    }

    #[test]
    fn the_embedder_starts_once_the_chat_model_is_up() {
        assert_eq!(
            embed_decision(true, false, Duration::from_secs(0), EMBED_DEFER_GRACE),
            EmbedDecision::Start
        );
    }

    #[test]
    fn the_embedder_starts_after_the_grace_period_without_activity() {
        assert_eq!(
            embed_decision(false, false, EMBED_DEFER_GRACE, EMBED_DEFER_GRACE),
            EmbedDecision::Start
        );
        assert_eq!(
            embed_decision(
                false,
                false,
                EMBED_DEFER_GRACE - Duration::from_millis(1),
                EMBED_DEFER_GRACE
            ),
            EmbedDecision::Wait
        );
    }

    #[test]
    fn the_embedder_starts_even_when_the_chat_model_failed() {
        // Semantic search does not depend on the chat model, so a failed
        // chat model must not take search down with it.
        assert_eq!(
            embed_decision(false, true, Duration::from_secs(0), EMBED_DEFER_GRACE),
            EmbedDecision::Start
        );
    }

    #[test]
    fn the_grace_period_is_long_enough_to_outlast_a_launch() {
        // The embedder starts at launch, and the chat model only loads on
        // the first message. A grace period shorter than the time it
        // takes a user to type a question would defeat the whole point.
        assert!(EMBED_DEFER_GRACE >= Duration::from_secs(15));
    }
}
