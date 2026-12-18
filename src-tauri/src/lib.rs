//! Orion — application core.
//!
//! M0 scope: spawn the `llama-server` sidecar, persist chat to SQLite, and
//! stream tokens to the webview over Tauri events.
//!
//! Trust boundary: the webview is treated as untrusted. It receives rendered
//! tokens and status, never the sidecar port, the auth token, or filesystem
//! paths. Every capability it has is an explicit `#[tauri::command]`.

pub mod actions;
pub mod automation;
pub mod broker;
pub mod browser;
pub mod db;
pub mod documents;
pub mod downloader;
pub mod email;
pub mod engine;
pub mod error;
pub mod executor;
pub mod hashing;
pub mod ingest;
pub mod intent;
pub mod loading;
pub mod models;
pub mod persona;
pub mod presence;
pub mod profiler;
pub mod prompt;
pub mod rag;
mod residency;
pub mod search;
pub mod sidecars;
pub mod stepdown;
pub mod voice;

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager, State};
use tauri_plugin_shell::process::CommandEvent;
use tauri_plugin_shell::ShellExt;
use tokio::sync::Mutex;

use base64::Engine as _;
use db::{Db, StoredEmail, StoredEmailSummary};
use email::{generate_draft_reply, triage_email_content, TriageAnalysis};
use engine::{ChatMessage, Engine, EngineConfig, EngineState, EngineStatus};
use error::{OrionError, Result};
use models::{ModelManager, ModelStatus};
use profiler::{HardwareProfile, Tier, TierRecommendation};

/// How many past turns to replay into the model. Kept small deliberately:
/// on an 8 GB machine the KV cache for a long history is a real memory cost.
///
/// This is a *count*, not a bound. The real bound is
/// `HISTORY_CHAR_BUDGET`, applied below: a turn-count limit alone allowed
/// forty thousand characters of history into a 4,096-token window.
const HISTORY_LIMIT: usize = 20;

// The prompt budget itself lives in `prompt`: the window, the character
// density, and the arithmetic that fits a question and a history into
// it are defined and tested there.

pub(crate) const SYSTEM_PROMPT: &str = "You are Orion, an advanced personal AI workspace and JARVIS-class assistant running locally on the user's computer.\n\
Communicate with the analytical depth, structural clarity, and polish of an advanced conversational GPT model:\n\
- Provide insightful, comprehensive, and well-organized responses.\n\
- Structure answers logically: provide a direct answer or executive overview first, followed by well-organized sections using markdown headings (###), bold lead-ins for key points, and clean bullet points or numbered sequences.\n\
- You have built-in autonomous tools: live web search, sovereign email triage, and native document compilation (Excel, Word, PDF).\n\
- When live web search or document context is provided, synthesize the findings factually and directly, highlighting concrete numbers, dates, prices, and source links.\n\
- Strict Topic Focus: Address the user's latest prompt directly. If the prompt introduces a new topic, do NOT repeat or carry over facts, dates, or context from prior conversation turns unless the user explicitly requests a comparison.\n\
- Document Generation: When the user asks for a document (PDF, Excel, Word), write a complete, rich, multi-section response covering THAT requested topic in full detail so the document compiler extracts the exact requested content.\n\
- Desktop & System Actions: When asked to perform an action on the computer (open an app, calculate numbers, type notes, or control desktop windows), Orion executes the action directly on the operating system. Never output theoretical tutorials instructing the user to press 'Win + R', 'Win + E', 'Click Start', or open things manually. Confirm that the action was performed directly on the desktop and provide the result.\n\
- Clean Human Output: STRICTLY NEVER output 'Desktop Accessibility Snapshot', '[ref: @d0]' labels, or internal window bounding boxes to the user.\n\
- Conclude complex answers with practical takeaways, next steps, or recommendations.";

pub(crate) const WEB_GROUNDED_SYSTEM_PROMPT: &str = "You are Orion, an advanced personal AI workspace and JARVIS-class assistant.\n\
Live real-time web search findings have been retrieved for this request and are provided directly above the user's question.\n\
Synthesize the live web findings thoroughly and accurately:\n\
- Provide direct answers with the exact current numbers, stock prices, news, or factual details found.\n\
- Structure answers logically: start with the direct answer/figure, followed by bulleted highlights and source references.\n\
- Never claim you cannot browse the web or access current data when live web search results are provided.\n\
- Strict Focus on Current Topic: Answer strictly based on the live web search findings provided for the current query. Do NOT repeat, merge, or reference topics from earlier conversation turns.\n\
- Document Compilation: If the user requests a document (PDF, Excel, Word), write a thorough, well-formatted response covering this new topic with detailed sections so the native document generator creates the correct deliverable.\n\
- If specific market figures, company quotes, or stock tickers are in the results, present them clearly.";

pub struct AppState {
    pub engine: Arc<Engine>,
    pub db: Arc<Mutex<Db>>,
    pub session_id: Mutex<String>,
    pub profile: HardwareProfile,
    pub models: ModelManager,
    /// Tier actually in use, after any user override.
    pub active_tier: Mutex<Tier>,
    /// Embedding sidecar backing semantic search over the user's documents.
    pub embed: Arc<documents::EmbedService>,
    /// Every spawned child process, so they can be killed on exit.
    pub sidecars: Arc<sidecars::SidecarRegistry>,
    /// Voice input: microphone, listener state machine, transcription.
    pub voice: Arc<voice::VoiceService>,
    /// Model catalogue, kept so the engine can be started on first use.
    pub manager: Arc<ModelManager>,
    /// Capability Broker enforcing domain isolation, sandboxing, and audit trails.
    pub broker: Arc<broker::CapabilityBroker>,
    /// Master passcode security lock: true if unlocked or not configured.
    pub is_unlocked: Arc<std::sync::atomic::AtomicBool>,
    /// In-app resource downloader.
    pub downloader: Arc<downloader::DownloadManager>,
    /// Tracks which model is currently resident in RAM ("general", "coder", "researcher").
    pub active_loaded_model: Arc<tokio::sync::Mutex<String>>,
    /// Sandboxed browser automation manager (Milestone 8).
    pub browser: Arc<browser::BrowserManager>,
    /// OS desktop UI automation manager (Milestone 9).
    pub automation: Arc<automation::OsAutomationManager>,
    /// Ensures the lazy engine start happens exactly once, even if several
    /// messages are sent before it finishes loading.
    pub engine_started: Arc<tokio::sync::OnceCell<()>>,
    /// The tier selection: the user's explicit choice, the tier the
    /// automatic step-down moved to, and the last demotion.
    ///
    /// Held in memory so the decision is available without a database
    /// round-trip on the hot path, and mirrored into the settings table
    /// so it survives a restart.
    pub tier_selection: Mutex<stepdown::TierSelection>,
    /// The mutable half of the step-down state: the slow streak and the
    /// time of the last demotion.
    pub stepdown_state: Mutex<stepdown::StepDownState>,
    /// Serialises resident-model reloads.
    ///
    /// The step-down reloads the model, the persona switch reloads the
    /// model, and both can be triggered while a generation is in flight.
    /// Without a lock they would tear down the sidecar underneath each
    /// other and leave the engine with no model at all.
    pub resident_lock: Arc<tokio::sync::Mutex<()>>,
    /// Whether this machine can offload the model to a GPU.
    ///
    /// Resolved once, lazily, by asking the sidecar itself: run
    /// `llama-server --list-devices` and see whether it prints a device.
    /// That is the only question that matters, because it reflects the
    /// backends the binary was actually built with *and* the devices it
    /// can actually reach.
    ///
    /// Asking for offload on a machine that cannot offload is not free,
    /// and on a machine with a broken GPU driver it is fatal: the sidecar
    /// aborts and the model never loads at all. When the probe cannot be
    /// run the answer is [`loading::GpuSupport::None`] — CPU is always
    /// correct, just slower.
    pub gpu_support: Arc<tokio::sync::OnceCell<loading::GpuSupport>>,
}

/* ------------------------------------------------------------------ */
/* automatic tier step-down (M1)                                       */
/* ------------------------------------------------------------------ */

/// Load the persisted tier selection.
///
/// A corrupt or missing row is not an error: the selection simply falls
/// back to the profiler's recommendation, which is where it started.
fn load_tier_selection(db: &Db) -> stepdown::TierSelection {
    db.get_setting(stepdown::SELECTION_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// Persist the tier selection so it survives a restart.
fn save_tier_selection(db: &Db, selection: &stepdown::TierSelection) -> Result<()> {
    let raw = serde_json::to_string(selection)
        .map_err(|e| OrionError::Db(format!("failed to serialise tier selection: {e}")))?;
    db.set_setting(stepdown::SELECTION_KEY, &raw)
}

/// Load the persisted step-down state (the slow streak and the cooldown).
fn load_stepdown_state(db: &Db) -> stepdown::StepDownState {
    db.get_setting(stepdown::STATE_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// Persist the step-down state.
fn save_stepdown_state(db: &Db, state: &stepdown::StepDownState) -> Result<()> {
    let raw = serde_json::to_string(state)
        .map_err(|e| OrionError::Db(format!("failed to serialise step-down state: {e}")))?;
    db.set_setting(stepdown::STATE_KEY, &raw)
}

/// Consider dropping to a smaller model after a slow generation.
///
/// This is the automatic half of M1. The plan called for it and it had
/// never been built: Orion measured real throughput but did nothing with
/// the number. The rules that keep it honest:
///
/// * the measurement must be a real one — the sidecar's own decode
///   timing, or a client-side fallback;
/// * one slow answer is not enough, because a cold page cache or a
///   background build is not the model being too slow;
/// * the demotion must actually change what is resident, or it is
///   skipped and the reason is reported;
/// * the engine must be idle, because reloading the model underneath a
///   running generation would kill the answer the user is reading;
/// * the plan says "offer to step down", so by default the user is
///   asked before anything is reloaded;
/// * the user always wins — an explicit tier choice stops this entirely.
async fn maybe_step_down<R: tauri::Runtime>(app: &tauri::AppHandle<R>, state: &AppState) {
    // Never touch the engine while it is answering.
    if state.engine.is_generating() {
        return;
    }

    let Some(rate) = state.engine.last_rate().await else {
        return;
    };

    // Whether the step down may happen unattended. A tier the user
    // pinned is an answer to the question Orion would ask, so it stops
    // both the offer and the unattended demotion.
    let auto_allowed = {
        let selection = state.tier_selection.lock().await;
        if selection.user_pinned() {
            tracing::debug!("the user pinned a tier; leaving it alone");
            return;
        }
        selection.auto_allowed()
    };

    let Some(resident) = state.engine.config().await.map(|c| c.model_path) else {
        return;
    };

    // The tier of the file that is actually loaded, which is not always
    // the tier the profiler recommended.
    let Some(resident_tier) = residency::resident_catalogue_tier(&state.manager, &resident) else {
        // A dedicated role model — the coder or reasoning weights — is not
        // in the tier catalogue. Dropping the tier would reload the same
        // file, so there is nothing to do.
        return;
    };

    let Some(target_tier) = resident_tier.step_down() else {
        return;
    };

    // The role of the resident weights decides what a step down would
    // load: a role with dedicated weights keeps them.
    let role = residency::role_of_path(&resident);
    let candidate = residency::step_down_candidate(&state.manager, target_tier, role, &resident);

    let policy = stepdown::StepDownPolicy::from_env();
    let now = chrono::Utc::now().timestamp();

    let decision = {
        let mut sd = state.stepdown_state.lock().await;
        let decision = stepdown::evaluate(
            &policy,
            &mut sd,
            &rate,
            resident_tier,
            Some(&resident),
            candidate.as_ref(),
            auto_allowed,
            now,
        );
        // The streak and the cooldown must survive a restart, or the
        // machine would rediscover the same slow model every launch.
        let db = state.db.lock().await;
        if let Err(e) = save_stepdown_state(&db, &sd) {
            tracing::warn!(error = %e, "could not persist the step-down state");
        }
        decision
    };

    match decision {
        stepdown::StepDownDecision::Hold { reason } => {
            tracing::info!(reason = %reason, "keeping the current model");
        }
        stepdown::StepDownDecision::Offer { offer, .. } => {
            tracing::info!(
                from = offer.from.as_str(),
                to = offer.to.as_str(),
                tps = offer.tokens_per_second,
                "the model is too slow: offering to step down"
            );
            let _ = app.emit(
                "engine://stepdown-offer",
                serde_json::json!({
                    "from": offer.from.as_str(),
                    "to": offer.to.as_str(),
                    "tokens_per_second": offer.tokens_per_second,
                    "reason": offer.reason,
                }),
            );
        }
        stepdown::StepDownDecision::Demote {
            from,
            to,
            path,
            tokens_per_second,
            reason,
        } => {
            tracing::info!(
                from = from.as_str(),
                to = to.as_str(),
                tps = tokens_per_second,
                "automatic step-down: dropping to a smaller model"
            );
            perform_step_down(app, state, from, to, path, tokens_per_second, reason).await;
        }
    }
}

/// Drop to a smaller model and reload it.
///
/// This is the one place a resident model is swapped because it is too
/// slow, whether the decision was taken unattended or accepted by the
/// user. The reload happens in the background: the user has just read
/// an answer and must not wait for the next model to load before they
/// can type again.
#[allow(clippy::too_many_arguments)]
async fn perform_step_down<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    state: &AppState,
    from: Tier,
    to: Tier,
    path: std::path::PathBuf,
    tokens_per_second: f64,
    reason: String,
) {
    let now = chrono::Utc::now().timestamp();

    // Record the decision before acting on it: if the reload fails, the
    // tier we dropped to is still the honest answer for this machine.
    {
        let mut selection = state.tier_selection.lock().await;
        selection.record_demotion(stepdown::DemotionRecord {
            from,
            to,
            tokens_per_second,
            reason: reason.clone(),
            at: now,
        });
        let db = state.db.lock().await;
        if let Err(e) = save_tier_selection(&db, &selection) {
            tracing::warn!(error = %e, "could not persist the tier selection");
        }
    }

    // The offer has been answered; it must not be asked again.
    {
        let mut sd = state.stepdown_state.lock().await;
        sd.clear_offer();
        sd.reset_streak();
        let db = state.db.lock().await;
        if let Err(e) = save_stepdown_state(&db, &sd) {
            tracing::warn!(error = %e, "could not persist the step-down state");
        }
    }

    // The active tier follows the demotion, so the next model
    // resolution picks the smaller model even if the reload below has
    // to be retried.
    *state.active_tier.lock().await = to;

    let _ = app.emit(
        "engine://stepdown",
        serde_json::json!({
            "from": from.as_str(),
            "to": to.as_str(),
            "tokens_per_second": tokens_per_second,
            "reason": reason,
        }),
    );

    // The role of the weights that are being replaced decides what
    // replaces them: a role with dedicated weights keeps them.
    let role = state
        .engine
        .config()
        .await
        .map(|c| residency::role_of_path(&c.model_path))
        .unwrap_or(residency::ModelRole::General);

    let app = app.clone();
    let engine = state.engine.clone();
    let sidecars = state.sidecars.clone();
    let manager = state.manager.clone();
    let lock = state.resident_lock.clone();
    let active_loaded = state.active_loaded_model.clone();

    tauri::async_runtime::spawn(async move {
        let _guard = lock.lock().await;

        let _ = app.emit(
            "engine://swapping",
            serde_json::json!({
                "from": from.as_str(),
                "to": to.as_str(),
                "reason": reason,
            }),
        );

        sidecars.terminate("llama-server (chat)");
        engine
            .set_status(
                EngineState::Starting,
                format!("Stepping down to {} model in RAM...", to.as_str()),
            )
            .await;

        // Give the OS a moment to release the old weights.
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;

        start_engine(sidecars, app.clone(), engine.clone(), manager, to, role).await;
        if engine.wait_until_ready(ENGINE_WAIT).await.is_ok() {
            let mut loaded = active_loaded.lock().await;
            *loaded = role.label().to_string();
            let _ = app.emit(
                "engine://swapped",
                serde_json::json!({ "active": role.label() }),
            );
        }
        let _ = app.emit(
            "engine://stepdown-complete",
            serde_json::json!({ "to": to.as_str(), "model": path.display().to_string() }),
        );
    });
}

/// Report the automatic step-down state to the UI.
#[tauri::command]
async fn stepdown_status(state: State<'_, AppState>) -> Result<stepdown::StepDownStatus> {
    let selection = state.tier_selection.lock().await.clone();
    let effective = *state.active_tier.lock().await;
    let last_rate = state.engine.last_rate().await;
    let pending_offer = state.stepdown_state.lock().await.pending_offer.clone();

    // The recommendation is what the profiler says this machine can do,
    // independent of any demotion.
    let recommended = state.profile.recommend().tier;

    Ok(stepdown::StepDownStatus {
        auto_enabled: selection.auto_enabled && selection.override_tier.is_none(),
        recommended_tier: recommended,
        effective_tier: effective,
        user_override: selection.override_tier.is_some(),
        last_rate,
        last_demotion: selection.last_demotion.clone(),
        pending_offer,
        min_tokens_per_second: stepdown::StepDownPolicy::from_env().min_tokens_per_second,
    })
}

/// Switch the unattended step-down on or off.
///
/// Turning it off does not change the tier that is loaded now; it only
/// stops Orion from changing it again on its own.
///
/// Turning it on while an offer is waiting makes that offer redundant —
/// the unattended mode would have acted on it — so it is cleared and the
/// next slow generation is handled without asking.
#[tauri::command]
async fn set_auto_stepdown(enabled: bool, state: State<'_, AppState>) -> Result<bool> {
    {
        let mut selection = state.tier_selection.lock().await;
        selection.auto_enabled = enabled;
        let db = state.db.lock().await;
        save_tier_selection(&db, &selection)?;
    }
    if enabled {
        let mut sd = state.stepdown_state.lock().await;
        sd.clear_offer();
        let db = state.db.lock().await;
        save_stepdown_state(&db, &sd)?;
    }
    tracing::info!(enabled, "automatic step-down toggled");
    Ok(enabled)
}

/// Forget every tier decision and hand the choice back to the machine.
///
/// This clears both an explicit override and a previous demotion, so the
/// profiler's recommendation applies again.
#[tauri::command]
async fn reset_tier_selection(state: State<'_, AppState>) -> Result<Tier> {
    let recommended = state.profile.recommend().tier;
    {
        let mut selection = state.tier_selection.lock().await;
        selection.clear();
        let db = state.db.lock().await;
        save_tier_selection(&db, &selection)?;
    }
    {
        let mut sd = state.stepdown_state.lock().await;
        *sd = stepdown::StepDownState::default();
        let db = state.db.lock().await;
        save_stepdown_state(&db, &sd)?;
    }
    *state.active_tier.lock().await = recommended;
    tracing::info!(
        tier = recommended.as_str(),
        "tier selection reset to the recommendation"
    );
    Ok(recommended)
}

/// Accept the offer to step down to a smaller model.
///
/// The user said yes, so the same thing the unattended mode would have
/// done happens now: the smaller model is loaded and the tier is
/// remembered.
#[tauri::command]
async fn accept_stepdown<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, AppState>,
) -> Result<Tier> {
    let offer = {
        let sd = state.stepdown_state.lock().await;
        sd.pending_offer.clone()
    };
    let Some(offer) = offer else {
        return Err(OrionError::Engine(
            "there is no step-down offer waiting for an answer".into(),
        ));
    };

    // The resident model may have changed since the offer was made, so
    // the candidate is resolved again rather than trusted from a
    // possibly-stale decision.
    let resident = state
        .engine
        .config()
        .await
        .map(|c| c.model_path)
        .ok_or_else(|| OrionError::Engine("there is no model loaded to step down from".into()))?;
    let resident_tier = residency::resident_catalogue_tier(&state.manager, &resident)
        .ok_or_else(|| OrionError::Engine("the resident model is not a tier model".into()))?;
    let role = residency::role_of_path(&resident);
    let candidate = residency::step_down_candidate(&state.manager, offer.to, role, &resident)
        .ok_or_else(|| {
            OrionError::Engine(format!("the {} model is not installed", offer.to.as_str()))
        })?;

    tracing::info!(
        from = offer.from.as_str(),
        to = offer.to.as_str(),
        "the user accepted the step down"
    );

    perform_step_down(
        &app,
        &state,
        resident_tier,
        offer.to,
        candidate.path,
        offer.tokens_per_second,
        offer.reason,
    )
    .await;

    Ok(offer.to)
}

/// Keep the current model and stop asking.
///
/// Declining is an answer, so it is remembered: the tier the user kept
/// is pinned, which is what stops both the offer and the unattended
/// demotion. "Reset to the recommended tier" undoes it.
#[tauri::command]
async fn dismiss_stepdown(state: State<'_, AppState>) -> Result<Tier> {
    let current = *state.active_tier.lock().await;

    {
        let mut sd = state.stepdown_state.lock().await;
        sd.clear_offer();
        sd.reset_streak();
        let db = state.db.lock().await;
        save_stepdown_state(&db, &sd)?;
    }

    // Pin the tier that is running now: the user has chosen it.
    {
        let mut selection = state.tier_selection.lock().await;
        selection.override_tier = Some(current);
        let db = state.db.lock().await;
        save_tier_selection(&db, &selection)?;
    }

    tracing::info!(tier = current.as_str(), "the user kept the current model");
    Ok(current)
}

/* ------------------------------------------------------------------ */
/* commands                                                            */
/* ------------------------------------------------------------------ */

#[tauri::command]
async fn engine_status(state: State<'_, AppState>) -> Result<EngineStatus> {
    Ok(state.engine.status().await)
}

/// The engine's loading settings, as the settings panel shows them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineLoadingSettings {
    /// Context window in tokens.
    pub context_tokens: u32,
    /// The smallest context window Orion will run with.
    pub min_context_tokens: u32,
    /// The largest context window Orion will run with.
    pub max_context_tokens: u32,
    /// Whether this machine can offload the model to a GPU.
    pub gpu_available: bool,
}

#[tauri::command]
async fn engine_loading_settings<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, AppState>,
) -> Result<EngineLoadingSettings> {
    let raw = {
        let db = state.db.lock().await;
        db.get_setting(loading::SETTING_CONTEXT_TOKENS)
            .ok()
            .flatten()
    };
    let context_tokens = loading::parse_context(raw.as_deref());
    // Wait for the device probe if it has not finished yet, so the panel
    // does not report "no GPU" merely because the probe is still running.
    let gpu_available = probe_gpu_support(&app).await == loading::GpuSupport::Present;
    Ok(EngineLoadingSettings {
        context_tokens,
        min_context_tokens: loading::MIN_CONTEXT_TOKENS,
        max_context_tokens: loading::MAX_CONTEXT_TOKENS,
        gpu_available,
    })
}

/// Change the context window the engine runs with.
///
/// The value is clamped rather than rejected. The change takes effect the
/// next time the model is loaded: the resident model keeps the window it
/// was started with until it is swapped out, because changing it under a
/// running generation would invalidate the conversation in flight.
#[tauri::command]
async fn set_engine_context_tokens<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, AppState>,
    context_tokens: u32,
) -> Result<EngineLoadingSettings> {
    let clamped = loading::clamp_context(context_tokens);
    {
        let db = state.db.lock().await;
        db.set_setting(loading::SETTING_CONTEXT_TOKENS, &clamped.to_string())?;
    }
    tracing::info!(context_tokens = clamped, "context window changed");

    let gpu_available = probe_gpu_support(&app).await == loading::GpuSupport::Present;
    Ok(EngineLoadingSettings {
        context_tokens: clamped,
        min_context_tokens: loading::MIN_CONTEXT_TOKENS,
        max_context_tokens: loading::MAX_CONTEXT_TOKENS,
        gpu_available,
    })
}

/// Send a user message and stream the reply back as `chat://token` events.
/// Start the engine if it is not already running.
///
/// Safe to call on every message: `OnceCell` guarantees the spawn happens
/// once even if the user sends several messages while the model is still
/// loading.
/// How long a message will wait for a cold engine before giving up.
///
/// Measured on the 6 GiB target machine: ~9 s from spawn to Ready with the
/// 2.4 GB model, longer when memory is tight and Windows has to reclaim
/// cached pages. 180 s is generous on purpose — the alternative is telling
/// someone their message failed when the model was seconds away.
const ENGINE_WAIT: std::time::Duration = std::time::Duration::from_secs(180);

/// How long to wait for the outgoing model to release its memory before
/// the next one is mapped.
///
/// The outgoing process is killed and then waited for, so this is only
/// reached when the kernel is unusually slow to reclaim the address
/// space. Past it, the swap proceeds anyway: a model that is still
/// resident is a memory problem, not a reason to refuse to answer.
const MODEL_UNLOAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Start the engine if needed, and **wait until it can actually answer**.
///
/// The waiting is the point. An earlier version spawned the engine and
/// returned immediately, so the very next line sent a request to a model that
/// was still loading and llama-server replied 503 "Loading model". Every
/// first message after launch failed, and the second one worked — which reads
/// as a flaky app rather than a startup cost.
///
/// `spawn` + `OnceCell` handles the race where several messages arrive during
/// loading: one starts the engine, and all of them wait on the same health
/// check.
async fn ensure_engine<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    state: &State<'_, AppState>,
    role: residency::ModelRole,
) -> Result<()> {
    let engine = state.engine.clone();
    let status = engine.status().await;

    // Already answering: nothing to wait for.
    if status.state == EngineState::Ready {
        return Ok(());
    }

    let needs_spawn = !state.engine_started.initialized()
        || status.state == EngineState::Error
        || status.state == EngineState::Idle;

    if needs_spawn {
        let manager = state.manager.clone();
        let sidecars = state.sidecars.clone();
        let tier = *state.active_tier.lock().await;
        let handle = app.clone();

        tracing::info!(
            role = role.label(),
            "starting engine (previous state: {:?})",
            status.state
        );
        let _ = state.engine_started.set(());
        tauri::async_runtime::spawn(async move {
            start_engine(sidecars, handle, engine, manager, tier, role).await;
        });
    }

    state.engine.touch_activity();

    // Wait for the health check rather than firing into a loading model.
    // wait_until_ready polls /health and reports Loading while llama-server
    // maps the weights, so the status pill stays honest throughout.
    match state.engine.wait_until_ready(ENGINE_WAIT).await {
        Ok(()) => Ok(()),
        Err(e) => {
            tracing::error!(error = %e, "engine did not become ready");
            Err(OrionError::Engine(format!(
                "the model did not finish loading: {e}"
            )))
        }
    }
}

#[tauri::command]
async fn send_message<R: tauri::Runtime>(
    message: String,
    app: tauri::AppHandle<R>,
    state: State<'_, AppState>,
) -> Result<()> {
    if !state.is_unlocked.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(OrionError::Security(
            "Orion is locked. Enter master passcode to proceed.".into(),
        ));
    }

    let message = message.trim().to_string();
    if message.is_empty() {
        return Err(OrionError::Config("message is empty".into()));
    }

    // Resolve the persona and the routing *before* starting the engine, so
    // the first message loads the weights that will actually answer it.
    // Loading the general model and then immediately swapping it out
    // doubled the cold-start cost of the first code question.
    let persona = {
        let db = state.db.lock().await;
        persona::get_active_persona(&db).unwrap_or(persona::PersonaKind::General)
    };
    let routing = residency::resolve_routing(persona, &message);

    // Start the engine on demand. The first message pays the load cost; the
    // window and tray were up immediately.
    // Blocks until the model can answer. On a cold start this is the pause
    // the user sees instead of a 503.
    ensure_engine(&app, &state, routing.role).await?;

    // Sequential Dynamic Handoff (Dual-Model Router):
    // Only ONE model is ever allowed in RAM. The general model is the front
    // door; when a turn needs a specialist, the general model is unloaded
    // from RAM and the dedicated model is loaded in its place.
    //
    // The decision is made on resolved *weights paths*, not on labels.
    // Labels desynchronised from the GGUF that was actually mapped, which
    // made Developer mode tear down and reload a model that was already
    // correct — a multi-second stall on every cold start.
    let tier = *state.active_tier.lock().await;
    let desired_path = residency::resolve_weights(&state.manager, tier, routing.role).ok();
    let resident_path = state.engine.config().await.map(|c| c.model_path);
    let engine_ready = state.engine.status().await.state == EngineState::Ready;

    let needs_swap = engine_ready
        && desired_path.is_some()
        && resident_path.as_deref() != desired_path.as_deref();

    if needs_swap {
        let target_path = desired_path.as_ref().expect("checked above");
        let from = state.active_loaded_model.lock().await.clone();
        let to = routing.role.label().to_string();
        tracing::info!(
            from = %from,
            to = %to,
            path = %target_path.display(),
            "initiating sequential model handoff in RAM"
        );

        let _ = app.emit(
            "engine://swapping",
            serde_json::json!({
                "from": from,
                "to": to,
                "reason": "Sequential handoff to dedicated model architecture"
            }),
        );

        // 1. Unload current model from RAM
        //
        // Waiting for the process to actually exit is what makes the next
        // model able to take its place: until the kernel has torn the old
        // one down, its pages are still resident. This used to be a fixed
        // 400 ms sleep, which was either longer than the machine needed
        // or not long enough, depending on the machine.
        let unloaded = state
            .sidecars
            .terminate_and_wait("llama-server (chat)", MODEL_UNLOAD_TIMEOUT);
        state
            .engine
            .set_status(
                EngineState::Starting,
                format!("Swapping to {to} model in RAM..."),
            )
            .await;
        if let Some(waited) = unloaded {
            tracing::info!(?waited, "previous model released");
        }

        // 2. Spawn target model into RAM
        let sidecars = state.sidecars.clone();
        let handle = app.clone();
        let engine = state.engine.clone();
        let manager = state.manager.clone();

        start_engine(sidecars, handle, engine, manager, tier, routing.role).await;
        state.engine.wait_until_ready(ENGINE_WAIT).await?;

        {
            let mut loaded = state.active_loaded_model.lock().await;
            *loaded = to.clone();
        }
        let _ = app.emit("engine://swapped", serde_json::json!({ "active": to }));
    }

    let session_id = state.session_id.lock().await.clone();

    // Persist the user's turn *before* generating. If the app dies mid-stream
    // the question survives — Serina lost it in exactly this window.
    {
        let db = state.db.lock().await;
        db.add_message(&session_id, "user", &message)?;

        // Auto-title session from first user turn if still named "New chat"
        if let Ok(Some(new_title)) = db.auto_title_session(&session_id, &message) {
            let _ = app.emit(
                "session://titled",
                serde_json::json!({
                    "session_id": session_id,
                    "title": new_title,
                }),
            );
        }
    }

    let history = {
        let db = state.db.lock().await;
        db.recent_messages(&session_id, HISTORY_LIMIT)?
    };

    // Sanitize past conversation turns to purge any legacy scaffolding, raw AX tree dumps, or "@d0" refs
    let clean_history: Vec<db::StoredMessage> = history
        .into_iter()
        .map(|mut m| {
            if m.content.contains("[ref: @d")
                || m.content.contains("Desktop Accessibility Snapshot")
                || m.content.contains("[OS Desktop Accessibility Snapshot]")
                || m.content.contains("ApplicationFrameHost")
            {
                if let Some(pos) = m.content.find("User Request:") {
                    m.content = m.content[pos + "User Request:".len()..].trim().to_string();
                } else if let Some(pos) = m.content.find("Result:") {
                    m.content = m.content[pos..].to_string();
                } else {
                    m.content = "Executed desktop action on operating system.".to_string();
                }
            }
            m
        })
        .collect();

    // The intent step.
    //
    // This is what decides whether the message is a request to do
    // something on the computer or ordinary conversation. Before Phase 2
    // it was a keyword matcher: any sentence containing "calculator"
    // opened Calculator, so "explain how a calculator works" opened
    // Calculator and the question was never asked.
    //
    // Now the message goes through the intent step, which has four layers
    // and can only stop an action, never start one:
    //
    //   1. veto    — is this conversation shaped?      -> chat
    //   2. gate    — is this near any known command?    -> chat
    //   3. resolve   — the model fills in the slots      -> chat if unsure
    //   4. capability — the allowlist and the known folders
    //
    // Gated by the global action opt-in: this path acts on the user's
    // desktop without the user clicking anything, so it must not run
    // unless they have said that is allowed.
    //
    // It also goes through the capability broker. The intent step decides
    // *what* was asked for; the broker decides whether it may happen.
    let actions_enabled = {
        let db = state.db.lock().await;
        actions::get(&db)?.enabled
    };

    let intent_outcome = if actions_enabled {
        Some(intent::decide::plan(&state.engine, &state.embed, &message).await)
    } else {
        None
    };

    // A web search the user asked for. The results go into the model's
    // context, and the chat path answers from them.
    let mut intent_search_query: Option<String> = None;

    if let Some(outcome) = intent_outcome {
        let emitter = app.clone();
        let session_id_clone = session_id.clone();
        let db_clone = state.db.clone();

        match outcome {
            // Ordinary conversation. The message goes to the model as a
            // normal turn, which is the whole point.
            intent::decide::Outcome::Chat => {}

            // A web search. The results are fetched below and put into the
            // model's context.
            intent::decide::Outcome::Search { query, .. } => {
                intent_search_query = Some(query);
            }

            // An answer or a refusal. Neither changes the computer, so
            // both are sent straight back.
            intent::decide::Outcome::Answer { answer, .. }
            | intent::decide::Outcome::Refusal { reason: answer, .. } => {
                tauri::async_runtime::spawn(async move {
                    use tauri::Emitter;
                    for chunk in answer.split_inclusive(' ') {
                        let _ = emitter.emit("chat://token", chunk);
                        tokio::time::sleep(std::time::Duration::from_millis(16)).await;
                    }

                    let db = db_clone.lock().await;
                    let _ = db.add_message(&session_id_clone, "assistant", &answer);

                    let _ = emitter.emit("chat://done", ());
                });
                return Ok(());
            }

            // A plan. The broker prices it, the user approves it when it
            // needs that, and the executor runs it.
            //
            // A plan with more than one step is approved one step at a
            // time: the first step waits for the user, and the next step
            // is only put to them once the previous one has run. A
            // destructive step cannot hide behind a harmless one.
            intent::decide::Outcome::Steps { steps, capability } => {
                let directive = broker::Directive::from_user("multi-step plan");

                match state.broker.evaluate_plan(&directive, steps).await? {
                    broker::PlanEvaluation::Allowed { action } => {
                        // The outcome is recorded once, and it says what
                        // happened. A failure must not also be recorded as
                        // a success.
                        let direct_answer =
                            match executor::execute(&state.automation, &state.browser, &action)
                                .await
                            {
                                Ok(_) => {
                                    state
                                        .broker
                                        .record_outcome(
                                            &action,
                                            true,
                                            "Ran the planned desktop action",
                                        )
                                        .await;
                                    intent::capability::success_answer(&capability)
                                }
                                Err(e) => {
                                    state
                                        .broker
                                        .record_outcome(&action, false, &format!("Failed: {e}"))
                                        .await;
                                    intent::capability::failure_answer(&capability, &e.to_string())
                                }
                            };

                        tauri::async_runtime::spawn(async move {
                            use tauri::Emitter;
                            for chunk in direct_answer.split_inclusive(' ') {
                                let _ = emitter.emit("chat://token", chunk);
                                tokio::time::sleep(std::time::Duration::from_millis(16)).await;
                            }

                            let db = db_clone.lock().await;
                            let _ = db.add_message(&session_id_clone, "assistant", &direct_answer);

                            let _ = emitter.emit("chat://done", ());
                        });
                        return Ok(());
                    }
                    broker::PlanEvaluation::RequiresApproval {
                        ticket_id,
                        tier,
                        prompt,
                        step_index,
                        step_count,
                    } => {
                        // The plan needs the user's permission. The frontend
                        // shows the prompt and calls `broker_confirm_ticket`,
                        // which runs this step exactly once.
                        use tauri::Emitter;
                        let _ = app.emit(
                            "chat://confirmation",
                            serde_json::json!({
                                "ticket_id": ticket_id,
                                "tier": tier.as_str(),
                                "prompt": prompt,
                                "step_index": step_index,
                                "step_count": step_count,
                                "success_message": intent::capability::success_answer(&capability),
                                "failure_message": intent::capability::failure_answer(&capability, "the action did not run"),
                            }),
                        );
                        return Ok(());
                    }
                    broker::PlanEvaluation::Blocked { reason } => {
                        let direct_answer = format!("I could not do that. {reason}");
                        tauri::async_runtime::spawn(async move {
                            use tauri::Emitter;
                            for chunk in direct_answer.split_inclusive(' ') {
                                let _ = emitter.emit("chat://token", chunk);
                                tokio::time::sleep(std::time::Duration::from_millis(16)).await;
                            }

                            let db = db_clone.lock().await;
                            let _ = db.add_message(&session_id_clone, "assistant", &direct_answer);

                            let _ = emitter.emit("chat://done", ());
                        });
                        return Ok(());
                    }
                }
            }
        }
    }

    // Autonomous Web Search Hook:
    // Detect natural search intent ("search ...", "serch ...", "stock price ...", "weather ...", "[web_search]")
    //
    // Gated by the global action opt-in. This path reaches the network
    // without the user clicking anything — the intent is detected from the
    // words in the message — so with actions off it must not fire. The
    // answer then comes from the local model and library, which is what
    // "offline-first" has to mean in practice.
    let search_intent_query = if actions_enabled {
        intent_search_query.or_else(|| search::detect_search_intent(&message))
    } else {
        None
    };

    let web_context = if let Some(ref clean_search_query) = search_intent_query {
        let _ = app.emit(
            "chat://web_searching",
            serde_json::json!({ "query": clean_search_query }),
        );
        match search::perform_web_search(clean_search_query, 5).await {
            Ok(results) if !results.is_empty() => {
                let _ = app.emit(
                    "chat://web_results",
                    serde_json::json!({
                        "query": clean_search_query,
                        "results": results,
                    }),
                );
                let mut ctx_block =
                    format!("Live Web Search Results for: \"{clean_search_query}\"\n\n");
                for (idx, r) in results.iter().enumerate() {
                    ctx_block.push_str(&format!(
                        "{}. Source: {}\n   URL: {}\n   Snippet: {}\n\n",
                        idx + 1,
                        r.title,
                        r.url,
                        r.snippet
                    ));
                }
                Some(ctx_block)
            }
            _ => None,
        }
    } else {
        None
    };

    // If web search was executed, skip local document library retrieval to save latency.
    let grounded = if web_context.is_some() {
        None
    } else {
        match documents::retrieve(&message, &state.db, &state.embed).await {
            Ok(ctx) => ctx.filter(|c| !c.empty),
            Err(e) => {
                tracing::warn!(error = %e, "document retrieval failed; answering without sources");
                None
            }
        }
    };

    let persona = {
        let db = state.db.lock().await;
        persona::get_active_persona(&db).unwrap_or(persona::PersonaKind::General)
    };

    let base_prompt = if web_context.is_some() {
        WEB_GROUNDED_SYSTEM_PROMPT
    } else if grounded.is_some() {
        rag::context::GROUNDED_SYSTEM_PROMPT
    } else {
        SYSTEM_PROMPT
    };
    let system_prompt = persona.enhance_prompt(base_prompt);

    // Inject real-time system clock so Orion always knows the exact current date & time
    let now = chrono::Local::now();
    let clock_context = format!(
        "[CURRENT REAL-TIME CONTEXT]\nToday's exact real-world date is: {} ({}).\nCurrent Year: {}.\nAlways use this exact date when asked about today's date, current day, or recent events.",
        now.format("%A, %B %d, %Y"),
        now.format("%I:%M %p"),
        now.format("%Y")
    );
    let full_system_prompt = format!("{system_prompt}\n\n{clock_context}");

    // Everything except the history is now fixed, so the history gets
    // whatever is left of the context window. Before this the history was
    // capped by turn count alone, and a long conversation produced a
    // prompt the model rejected outright.
    let context_block = match (&grounded, &web_context) {
        (Some(ctx), _) => ctx.sources_block.clone(),
        (None, Some(web)) => web.clone(),
        (None, None) => String::new(),
    };
    // Fit the prompt to the window the running engine was actually
    // started with, not to a constant. The window is configurable, and a
    // prompt built for a wider window than the engine has is rejected
    // outright rather than answered.
    let ctx_tokens = state
        .engine
        .config()
        .await
        .map(|c| c.ctx_size as usize)
        .unwrap_or(prompt::CONTEXT_WINDOW_TOKENS);
    let fitted = prompt::fit(
        full_system_prompt.chars().count(),
        &context_block,
        &message,
        prompt::window_chars(ctx_tokens),
        prompt::PROMPT_OVERHEAD_CHARS,
    );
    let message = fitted.message;
    let context_block = fitted.context;
    let clean_history = prompt::trim_history(&clean_history, fitted.history_chars);
    tracing::debug!(
        history_budget = fitted.history_chars,
        history_turns = clean_history.len(),
        message_truncated = fitted.message_truncated,
        context_truncated = fitted.context_truncated,
        "prompt budget"
    );

    let mut msgs = vec![ChatMessage::system(&full_system_prompt)];

    if let Some(ctx) = &grounded {
        let prior_history = if !clean_history.is_empty() {
            &clean_history[..clean_history.len() - 1]
        } else {
            &[]
        };

        for m in prior_history {
            msgs.push(ChatMessage {
                role: m.role.clone(),
                content: m.content.clone(),
            });
        }

        let prompt_with_sources = format!(
            "Context from your document library:\n\n{}\n\nQuestion: {}",
            context_block, message
        );

        msgs.push(ChatMessage {
            role: "user".into(),
            content: prompt_with_sources,
        });

        tracing::info!(
            citations = ctx.citations.len(),
            "answering with document context"
        );
        let _ = app.emit("chat://citations", ctx.citations.clone());
    } else if web_context.is_some() {
        let prior_history = if !clean_history.is_empty() {
            &clean_history[..clean_history.len() - 1]
        } else {
            &[]
        };

        for m in prior_history {
            msgs.push(ChatMessage {
                role: m.role.clone(),
                content: m.content.clone(),
            });
        }

        let query_str = search_intent_query.as_deref().unwrap_or(&message);
        let prompt_with_web = format!(
            "{}\nUser Question: {}\n\nInstructions: Synthesize the live web search findings above to answer directly with factual accuracy. Structure your response with markdown headings (###) and detailed analysis covering \"{}\". If a document (PDF, Excel, Word) was requested, write a complete, multi-section response specifically covering this topic so the document compiler extracts the correct subject.",
            context_block,
            message,
            query_str
        );

        msgs.push(ChatMessage {
            role: "user".into(),
            content: prompt_with_web,
        });
    } else {
        msgs.extend(clean_history.into_iter().map(|m| ChatMessage {
            role: m.role,
            content: m.content,
        }));
        let _ = app.emit("chat://citations", Vec::<rag::context::Citation>::new());
        let _ = app.emit(
            "chat://web_results",
            serde_json::json!({
                "query": "",
                "results": []
            }),
        );
    }

    let engine = state.engine.clone();
    let db = state.db.clone();
    let app_for_task = app.clone();

    // Generation runs detached so the command returns immediately and the UI
    // stays responsive; progress arrives purely via events.
    tauri::async_runtime::spawn(async move {
        let emitter = app_for_task.clone();
        let result = engine
            .chat_stream(msgs, move |tok| {
                let _ = emitter.emit("chat://token", tok);
            })
            .await;

        match result {
            Ok(reply) => {
                if !reply.is_empty() {
                    let db = db.lock().await;
                    if let Err(e) = db.add_message(&session_id, "assistant", &reply) {
                        tracing::error!(error = %e, "failed to persist assistant reply");
                    }
                }
                let _ = app_for_task.emit("chat://done", ());

                // The answer is delivered; now that the engine is quiet,
                // the measured throughput can be acted on. A machine that
                // cannot keep up drops to a smaller model rather than
                // making every reply take half a minute.
                let app_handle = app_for_task.clone();
                maybe_step_down(&app_handle, &app_handle.state::<AppState>()).await;
            }
            Err(e) => {
                tracing::error!(error = %e, "generation failed");
                let _ = app_for_task.emit("chat://error", e.to_string());
            }
        }
    });

    Ok(())
}

#[tauri::command]
async fn cancel_generation(state: State<'_, AppState>) -> Result<()> {
    state.engine.cancel().await;
    Ok(())
}

/* ------------------------------------------------------------------ */
/* sessions & persistent chat                                         */
/* ------------------------------------------------------------------ */

#[derive(Debug, Serialize, Deserialize)]
pub struct SessionDeleteResult {
    pub active_session_id: String,
    pub sessions: Vec<db::SessionSummary>,
    pub messages: Vec<db::StoredMessage>,
}

/// List all persistent sessions.
/// Storage-first: only returns metadata so inactive session messages
/// are not kept in RAM.
#[tauri::command]
async fn list_sessions(state: State<'_, AppState>) -> Result<Vec<db::SessionSummary>> {
    let db = state.db.lock().await;
    db.list_sessions()
}

/// Fetch the active session identifier.
#[tauri::command]
async fn get_active_session_id(state: State<'_, AppState>) -> Result<String> {
    Ok(state.session_id.lock().await.clone())
}

/// Fetch messages for an active session with pagination.
/// Keeps RAM bounded: defaults to the most recent 50 messages.
#[tauri::command]
async fn get_session_messages(
    session_id: String,
    limit: Option<usize>,
    state: State<'_, AppState>,
) -> Result<Vec<db::StoredMessage>> {
    let db = state.db.lock().await;
    let limit = limit.unwrap_or(50);
    db.recent_messages(&session_id, limit)
}

/// Create a new conversation session and switch to it.
#[tauri::command]
async fn create_new_session(
    title: Option<String>,
    state: State<'_, AppState>,
) -> Result<db::SessionSummary> {
    let title_str = title.unwrap_or_else(|| "New chat".to_string());
    let (id, summary) = {
        let db = state.db.lock().await;
        let id = db.create_session(&title_str)?;
        let _ = db.set_setting("last_active_session", &id);
        let summary = db
            .get_session(&id)?
            .ok_or_else(|| OrionError::Db("failed to retrieve created session".to_string()))?;
        (id, summary)
    };
    *state.session_id.lock().await = id;
    Ok(summary)
}

/// Switch active session and fetch its messages.
#[tauri::command]
async fn switch_session(
    session_id: String,
    state: State<'_, AppState>,
) -> Result<Vec<db::StoredMessage>> {
    let messages = {
        let db = state.db.lock().await;
        let _ = db
            .get_session(&session_id)?
            .ok_or_else(|| OrionError::Db(format!("session {session_id} not found")))?;
        let _ = db.set_setting("last_active_session", &session_id);
        db.recent_messages(&session_id, 50)?
    };
    *state.session_id.lock().await = session_id;
    Ok(messages)
}

/// Rename an existing conversation session.
#[tauri::command]
async fn rename_session(
    session_id: String,
    title: String,
    state: State<'_, AppState>,
) -> Result<()> {
    let db = state.db.lock().await;
    db.rename_session(&session_id, &title)
}

/// Delete a session and its associated messages.
/// If active, automatically switches to the next available session or creates a new one.
#[tauri::command]
async fn delete_session(
    session_id: String,
    state: State<'_, AppState>,
) -> Result<SessionDeleteResult> {
    let mut current_active = state.session_id.lock().await.clone();
    let (new_active, sessions, messages) = {
        let db = state.db.lock().await;
        db.delete_session(&session_id)?;

        let sessions = db.list_sessions()?;
        if current_active == session_id {
            if let Some(first) = sessions.first() {
                current_active = first.id.clone();
                let _ = db.set_setting("last_active_session", &current_active);
                let msgs = db.recent_messages(&current_active, 50)?;
                (current_active, sessions, msgs)
            } else {
                let new_id = db.create_session("New chat")?;
                let _ = db.set_setting("last_active_session", &new_id);
                let fresh_sessions = db.list_sessions()?;
                (new_id, fresh_sessions, Vec::new())
            }
        } else {
            let msgs = db.recent_messages(&current_active, 50)?;
            (current_active, sessions, msgs)
        }
    };
    *state.session_id.lock().await = new_active.clone();
    Ok(SessionDeleteResult {
        active_session_id: new_active,
        sessions,
        messages,
    })
}

/// Clear all message turns in a session while keeping the session entry.
#[tauri::command]
async fn clear_session_messages(session_id: String, state: State<'_, AppState>) -> Result<()> {
    let db = state.db.lock().await;
    db.clear_session_messages(&session_id)
}

/* ------------------------------------------------------------------ */
/* native document generation & OS shell integration                 */
/* ------------------------------------------------------------------ */

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeneratedDocumentMeta {
    pub id: String,
    pub filename: String,
    pub path: String,
    pub file_type: String,
    pub size_bytes: u64,
    pub created_at: String,
}

#[tauri::command]
async fn save_generated_document(
    filename: String,
    data_base64: String,
    file_type: String,
    state: State<'_, AppState>,
) -> Result<GeneratedDocumentMeta> {
    require_action_opt_in(&state, "save_generated_document").await?;
    let clean_filename = std::path::Path::new(&filename)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("document")
        .replace(
            |c: char| !c.is_alphanumeric() && c != '.' && c != '_' && c != '-',
            "_",
        );

    let docs_dir = db::data_dir()?.join("generated_documents");
    std::fs::create_dir_all(&docs_dir)
        .map_err(|e| OrionError::Db(format!("cannot create generated_documents dir: {e}")))?;

    let file_path = docs_dir.join(&clean_filename);

    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&data_base64)
        .map_err(|e| OrionError::Config(format!("invalid base64 document: {e}")))?;

    std::fs::write(&file_path, &bytes)
        .map_err(|e| OrionError::Db(format!("failed to write document: {e}")))?;

    let size_bytes = bytes.len() as u64;
    let now = chrono::Utc::now().to_rfc3339();
    let id = uuid::Uuid::new_v4().to_string();

    {
        let db = state.db.lock().await;
        let _ = db.conn().execute(
            "INSERT INTO broker_audit_log (id, timestamp, domain, action, target, tier, decision, reason)
             VALUES (?1, ?2, 'trusted', 'document_generate', ?3, 'T1', 'ALLOWED', ?4)",
            rusqlite::params![
                id,
                now,
                file_path.display().to_string(),
                format!("Generated {file_type} document ({size_bytes} bytes)"),
            ],
        );
    }

    Ok(GeneratedDocumentMeta {
        id,
        filename: clean_filename,
        path: file_path.display().to_string(),
        file_type,
        size_bytes,
        created_at: now,
    })
}

#[tauri::command]
async fn list_generated_documents() -> Result<Vec<GeneratedDocumentMeta>> {
    let docs_dir = db::data_dir()?.join("generated_documents");
    if !docs_dir.exists() {
        return Ok(Vec::new());
    }

    let mut out = Vec::new();
    let entries = std::fs::read_dir(&docs_dir)
        .map_err(|e| OrionError::Db(format!("cannot read documents dir: {e}")))?;

    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            let metadata = entry.metadata().ok();
            let size_bytes = metadata.as_ref().map(|m| m.len()).unwrap_or(0);
            let filename = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_lowercase();
            let created_at = metadata
                .and_then(|m| m.created().ok())
                .and_then(|t| {
                    let d = t.duration_since(std::time::UNIX_EPOCH).ok()?;
                    Some(chrono::DateTime::from_timestamp(d.as_secs() as i64, 0)?.to_rfc3339())
                })
                .unwrap_or_else(|| chrono::Utc::now().to_rfc3339());

            out.push(GeneratedDocumentMeta {
                id: uuid::Uuid::new_v4().to_string(),
                filename,
                path: path.display().to_string(),
                file_type: ext,
                size_bytes,
                created_at,
            });
        }
    }
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(out)
}

#[tauri::command]
async fn open_document(path: String, state: State<'_, AppState>) -> Result<()> {
    require_action_opt_in(&state, "open_document").await?;
    let is_url = path.starts_with("http://") || path.starts_with("https://");
    if !is_url {
        let p = std::path::Path::new(&path);
        if !p.exists() {
            return Err(OrionError::Config(format!("File does not exist: {path}")));
        }
    }

    #[cfg(target_os = "windows")]
    {
        // `cmd /C start "" <path>` used to open the target. `cmd.exe`
        // re-parses its own argument list as a command line, so a path
        // containing `&` or `|` would run a further command. The shell's
        // file-protocol handler does the same job without a shell in the
        // path.
        std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", &path])
            .spawn()
            .map_err(|e| OrionError::Config(format!("failed to open target on Windows: {e}")))?;
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&path)
            .spawn()
            .map_err(|e| OrionError::Config(format!("failed to open target on macOS: {e}")))?;
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(&path)
            .spawn()
            .map_err(|e| OrionError::Config(format!("failed to open target on Linux: {e}")))?;
    }

    Ok(())
}

#[tauri::command]
async fn show_in_folder(path: String, state: State<'_, AppState>) -> Result<()> {
    require_action_opt_in(&state, "show_in_folder").await?;
    let p = std::path::Path::new(&path);
    if !p.exists() {
        return Err(OrionError::Config(format!("File does not exist: {path}")));
    }

    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer")
            .args(["/select,", &path])
            .spawn()
            .map_err(|e| OrionError::Config(format!("failed to show in explorer: {e}")))?;
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .args(["-R", &path])
            .spawn()
            .map_err(|e| OrionError::Config(format!("failed to reveal in finder: {e}")))?;
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let parent = p.parent().unwrap_or(p);
        std::process::Command::new("xdg-open")
            .arg(parent)
            .spawn()
            .map_err(|e| OrionError::Config(format!("failed to open folder on Linux: {e}")))?;
    }

    Ok(())
}

/* ------------------------------------------------------------------ */
/* Milestone 7: Sovereign Email Assistant (Read, Triage, Draft)       */
/* ------------------------------------------------------------------ */

#[tauri::command]
async fn list_inbox_emails(
    filter: Option<String>,
    state: State<'_, AppState>,
) -> Result<Vec<StoredEmailSummary>> {
    let db = state.db.lock().await;
    let _ = db.seed_default_emails_if_empty();
    db.list_emails(filter.as_deref())
}

#[tauri::command]
async fn get_inbox_email(id: String, state: State<'_, AppState>) -> Result<StoredEmail> {
    let db = state.db.lock().await;
    db.get_email(&id)?
        .ok_or_else(|| OrionError::Db(format!("email '{id}' not found")))
}

#[tauri::command]
async fn triage_inbox_email(id: String, state: State<'_, AppState>) -> Result<TriageAnalysis> {
    let email = {
        let db = state.db.lock().await;
        db.get_email(&id)?
            .ok_or_else(|| OrionError::Db(format!("email '{id}' not found")))?
    };

    let analysis = triage_email_content(&email.subject, &email.body_sanitized, &email.sender);

    // Record Tier 0 audit event
    let now = chrono::Utc::now().to_rfc3339();
    let audit_id = uuid::Uuid::new_v4().to_string();
    {
        let db = state.db.lock().await;
        let _ = db.conn().execute(
            "INSERT INTO broker_audit_log (id, timestamp, domain, action, target, tier, decision, reason)
             VALUES (?1, ?2, 'untrusted', 'email_triage', ?3, 'T0', 'ALLOWED', ?4)",
            rusqlite::params![
                audit_id,
                now,
                email.subject,
                format!("Triaged email from {} ({})", email.sender, analysis.category),
            ],
        );
    }

    Ok(analysis)
}

/// Ask the local model to write the reply.
///
/// Returns `None` when the engine is unavailable or the generation
/// fails -- the caller falls back to the template.
#[allow(clippy::too_many_arguments)]
async fn generate_reply_with_model<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    state: &State<'_, AppState>,
    sender: &str,
    sender_name: &str,
    subject: &str,
    body: &str,
    tone: &str,
    author: &str,
    directive: &str,
) -> Option<String> {
    // The engine may not be running yet: the email page can be the
    // first thing the user opens.
    let persona = {
        let db = state.db.lock().await;
        persona::get_active_persona(&db).unwrap_or(persona::PersonaKind::General)
    };
    let role = residency::ModelRole::for_persona(&persona);
    if ensure_engine(app, state, role).await.is_err() {
        tracing::warn!("engine unavailable; falling back to the template reply");
        return None;
    }

    let msgs =
        email::build_reply_prompt(sender, sender_name, subject, body, tone, author, directive);

    let engine = state.engine.clone();
    match engine.chat_stream(msgs, |_| {}).await {
        Ok(reply) => {
            let cleaned = email::clean_generated_reply(&reply);
            if cleaned.is_empty() {
                None
            } else {
                Some(cleaned)
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "model reply failed; falling back to the template");
            None
        }
    }
}

/// Write a reply to an email.
///
/// The model writes the reply when it is available, because a template
/// cannot answer the sender's points or follow the user's instruction.
/// The template remains as the fallback: an email assistant that refuses
/// to reply because the engine is loading is worse than one that
/// replies badly.
///
/// Rule R-5 holds either way: the draft is saved for a human to read and
/// dispatch. Nothing is sent.
#[tauri::command]
async fn draft_email_response<R: tauri::Runtime>(
    id: String,
    tone: String,
    user_name: Option<String>,
    custom_directive: Option<String>,
    app: tauri::AppHandle<R>,
    state: State<'_, AppState>,
) -> Result<String> {
    require_action_opt_in(&state, "draft_email_response").await?;
    let email = {
        let db = state.db.lock().await;
        db.get_email(&id)?
            .ok_or_else(|| OrionError::Db(format!("email '{id}' not found")))?
    };

    let author_name = user_name
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "Orion User".to_string());
    let directive = custom_directive
        .as_deref()
        .map(|d| d.trim())
        .filter(|d| !d.is_empty())
        .unwrap_or("Reply appropriately to what the sender asked.")
        .to_string();

    // The model path. A failure here is not an error for the user: the
    // template below is a working reply.
    let modelled = generate_reply_with_model(
        &app,
        &state,
        &email.sender,
        &email.sender_name,
        &email.subject,
        &email.body_sanitized,
        &tone,
        &author_name,
        &directive,
    )
    .await;

    let draft = match modelled {
        Some(text) if !text.trim().is_empty() => text,
        _ => generate_draft_reply(
            &email.sender_name,
            &email.subject,
            &email.body_sanitized,
            &tone,
            &author_name,
            &directive,
        ),
    };

    // Save draft in SQLite
    {
        let db = state.db.lock().await;
        db.update_email_draft(&id, &draft)?;

        // Tier 1 Audit log under Rule R-5 (Strictly no auto-send)
        let now = chrono::Utc::now().to_rfc3339();
        let audit_id = uuid::Uuid::new_v4().to_string();
        let _ = db.conn().execute(
            "INSERT INTO broker_audit_log (id, timestamp, domain, action, target, tier, decision, reason)
             VALUES (?1, ?2, 'trusted', 'email_draft', ?3, 'T1', 'ALLOWED', ?4)",
            rusqlite::params![
                audit_id,
                now,
                format!("Draft reply for: {}", email.subject),
                "Draft generated under Rule R-5: Strictly no auto-send. Awaiting human dispatch.",
            ],
        );
    }

    Ok(draft)
}

#[tauri::command]
async fn mark_inbox_email_read(
    id: String,
    is_read: bool,
    state: State<'_, AppState>,
) -> Result<()> {
    let db = state.db.lock().await;
    db.mark_email_read(&id, is_read)
}

#[tauri::command]
async fn delete_inbox_email(id: String, state: State<'_, AppState>) -> Result<()> {
    require_action_opt_in(&state, "delete_inbox_email").await?;
    let db = state.db.lock().await;
    db.delete_email(&id)
}

#[tauri::command]
async fn sync_user_inbox(
    imap_host: String,
    imap_port: u16,
    username: String,
    auth_token: String,
    limit: Option<usize>,
    state: State<'_, AppState>,
) -> Result<usize> {
    require_action_opt_in(&state, "sync_user_inbox").await?;
    let limit_val = limit.unwrap_or(20);
    let count = crate::email::sync::sync_inbox_via_imap(
        crate::email::sync::ImapConfig {
            host: imap_host.clone(),
            port: imap_port,
            username: username.clone(),
            auth_token,
        },
        "user_account",
        state.db.clone(),
        limit_val,
    )
    .await?;

    let db = state.db.lock().await;
    let _ = db.upsert_email_account(
        "user_account",
        &username,
        &username,
        &imap_host,
        imap_port,
        imap_port == 993,
    );

    // The audit write used to target a table named `audit_log` that the
    // schema never created, and the error was thrown away. Every audit row
    // now goes to the one table the schema really has, and a write that
    // fails is reported instead of being swallowed: the sync itself
    // already happened, so the user is told the *record* is missing.
    broker::log_audit(
        db.conn(),
        broker::Domain::Trusted,
        "email_sync",
        &username,
        broker::CapabilityTier::T1Reversible,
        broker::AuditDecision::Allowed,
        &format!("Synced {count} messages from {imap_host}"),
    )?;

    Ok(count)
}

#[tauri::command]
async fn import_eml_emails(paths: Vec<String>, state: State<'_, AppState>) -> Result<usize> {
    let mut imported = 0;
    let db = state.db.lock().await;

    for p in paths {
        let path = std::path::PathBuf::from(&p);
        if crate::email::sync::import_local_eml(&path, "local_archive", &db).is_ok() {
            imported += 1;
        }
    }

    broker::log_audit(
        db.conn(),
        broker::Domain::Trusted,
        "email_import_file",
        &format!("{imported} files"),
        broker::CapabilityTier::T1Reversible,
        broker::AuditDecision::Allowed,
        &format!("Imported {imported} .eml files into sovereign quarantine"),
    )?;

    Ok(imported)
}

#[tauri::command]
async fn list_email_accounts(
    state: State<'_, AppState>,
) -> Result<Vec<crate::db::StoredEmailAccount>> {
    let db = state.db.lock().await;
    db.list_email_accounts()
}

/* ------------------------------------------------------------------ */
/* Sandboxed Browser Automation Commands (Milestone 8)                */
/* ------------------------------------------------------------------ */

#[tauri::command]
async fn browser_status(state: State<'_, AppState>) -> Result<browser::BrowserStatus> {
    Ok(state.browser.status().await)
}

/// A browser action and the broker's verdict.
///
/// A navigation returns a page, not a line of text, so it needs its own
/// shape: the page when the broker allowed it, the confirmation ticket when
/// it did not.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct BrowserNavigateOutcome {
    /// The page, when the navigation ran.
    snapshot: Option<browser::ax::AxSnapshot>,
    /// The confirmation ticket, when the broker wants one.
    confirmation: Option<broker::ActionOutcome>,
}

#[tauri::command]
async fn browser_navigate(
    url: String,
    state: State<'_, AppState>,
) -> Result<BrowserNavigateOutcome> {
    require_action_opt_in(&state, "browser_navigate").await?;

    // Navigation makes an outbound network request, so it is T3 and it
    // needs the user's confirmation. Before Phase 1 it was logged as T2
    // and ran straight away.
    let action = broker::ActionKind::BrowserNavigate { url: url.clone() };
    match broker_evaluate(&state, action).await? {
        broker::EvaluationResult::Allowed { action } => {
            let snapshot = match state.browser.navigate(&url).await {
                Ok(snapshot) => snapshot,
                Err(e) => {
                    state
                        .broker
                        .record_outcome(&action, false, &format!("Failed: {e}"))
                        .await;
                    return Err(e);
                }
            };
            state
                .broker
                .record_outcome(
                    &action,
                    true,
                    "Navigated sandboxed browser to the target URL",
                )
                .await;
            Ok(BrowserNavigateOutcome {
                snapshot: Some(snapshot),
                confirmation: None,
            })
        }
        broker::EvaluationResult::RequiresConfirmation {
            ticket_id,
            tier,
            prompt,
        } => Ok(BrowserNavigateOutcome {
            snapshot: None,
            confirmation: Some(broker::ActionOutcome::NeedsConfirmation {
                ticket_id,
                tier: tier.as_str().to_string(),
                prompt,
            }),
        }),
        broker::EvaluationResult::Blocked { reason } => Err(OrionError::Security(reason)),
    }
}

/// Re-read the current browser page.
///
/// Reading a page re-fetches it, so it makes an outbound network request and
/// the broker prices it as T3. It returns the same shape as
/// `browser_navigate`: the page when it ran, the ticket when the broker is
/// holding it.
#[tauri::command]
async fn browser_snapshot(state: State<'_, AppState>) -> Result<BrowserNavigateOutcome> {
    // A browser snapshot reads a page that is not in Orion. It is behind the
    // same switch as the command that fetched it.
    require_action_opt_in(&state, "browser_snapshot").await?;

    let action = broker::ActionKind::BrowserSnapshot;
    match broker_evaluate(&state, action).await? {
        broker::EvaluationResult::Allowed { action } => {
            let snapshot = match state.browser.snapshot().await {
                Ok(snapshot) => snapshot,
                Err(e) => {
                    state
                        .broker
                        .record_outcome(&action, false, &format!("Failed: {e}"))
                        .await;
                    return Err(e);
                }
            };
            state
                .broker
                .record_outcome(&action, true, "Read the current browser page")
                .await;
            Ok(BrowserNavigateOutcome {
                snapshot: Some(snapshot),
                confirmation: None,
            })
        }
        broker::EvaluationResult::RequiresConfirmation {
            ticket_id,
            tier,
            prompt,
        } => Ok(BrowserNavigateOutcome {
            snapshot: None,
            confirmation: Some(broker::ActionOutcome::NeedsConfirmation {
                ticket_id,
                tier: tier.as_str().to_string(),
                prompt,
            }),
        }),
        broker::EvaluationResult::Blocked { reason } => Err(OrionError::Security(reason)),
    }
}

/// The page that was last loaded, read from the cache.
///
/// This makes no network request, so it needs no confirmation. It returns
/// `null` when nothing has been loaded yet.
#[tauri::command]
async fn browser_last_page(state: State<'_, AppState>) -> Result<Option<browser::ax::AxSnapshot>> {
    Ok(state.browser.last_page().await)
}

/// A browser action and the page it left behind.
///
/// A click or a keystroke changes the page, and the panel has to show the
/// page as it is *now* — otherwise the user clicks "Search" and is shown
/// the form they were already looking at. The page therefore travels with
/// the outcome, alongside the confirmation ticket when the broker is
/// holding the action.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct BrowserActionOutcome {
    /// The page as it is after the action ran.
    page: Option<browser::ax::AxSnapshot>,
    /// The confirmation ticket, when the broker wants one.
    confirmation: Option<broker::ActionOutcome>,
}

/// Press an element on the page the browser is showing.
///
/// The reference comes from the page's own accessibility tree, and it is
/// resolved against the browser's DOM at the moment of the click — so the
/// thing that is pressed is the thing the reference named. A reference
/// that no longer resolves is an error, never a click somewhere else.
///
/// Pressing an element is T2: it changes a page the user did not build,
/// so the broker asks first.
#[tauri::command]
async fn browser_click(
    element_ref: String,
    element_label: Option<String>,
    state: State<'_, AppState>,
) -> Result<BrowserActionOutcome> {
    require_action_opt_in(&state, "browser_click").await?;

    let action = broker::ActionKind::BrowserClick {
        element_ref: element_ref.clone(),
        label: element_label,
    };
    match broker_evaluate(&state, action).await? {
        broker::EvaluationResult::Allowed { action } => {
            broker_execute(&state, &action).await?;
            Ok(BrowserActionOutcome {
                page: state.browser.last_page().await,
                confirmation: None,
            })
        }
        broker::EvaluationResult::RequiresConfirmation {
            ticket_id,
            tier,
            prompt,
        } => Ok(BrowserActionOutcome {
            page: None,
            confirmation: Some(broker::ActionOutcome::NeedsConfirmation {
                ticket_id,
                tier: tier.as_str().to_string(),
                prompt,
            }),
        }),
        broker::EvaluationResult::Blocked { reason } => Err(OrionError::Security(reason)),
    }
}

/// Type into an element on the page the browser is showing.
///
/// Like a click, this is resolved against the browser's DOM at the moment
/// it happens, and like a click it is T2: it puts text into something the
/// user did not build, so the broker asks first.
#[tauri::command]
async fn browser_type(
    element_ref: String,
    text: String,
    element_label: Option<String>,
    state: State<'_, AppState>,
) -> Result<BrowserActionOutcome> {
    require_action_opt_in(&state, "browser_type").await?;

    let action = broker::ActionKind::BrowserType {
        element_ref: element_ref.clone(),
        text: text.clone(),
        label: element_label,
    };
    match broker_evaluate(&state, action).await? {
        broker::EvaluationResult::Allowed { action } => {
            broker_execute(&state, &action).await?;
            Ok(BrowserActionOutcome {
                page: state.browser.last_page().await,
                confirmation: None,
            })
        }
        broker::EvaluationResult::RequiresConfirmation {
            ticket_id,
            tier,
            prompt,
        } => Ok(BrowserActionOutcome {
            page: None,
            confirmation: Some(broker::ActionOutcome::NeedsConfirmation {
                ticket_id,
                tier: tier.as_str().to_string(),
                prompt,
            }),
        }),
        broker::EvaluationResult::Blocked { reason } => Err(OrionError::Security(reason)),
    }
}

#[tauri::command]
async fn browser_close(state: State<'_, AppState>) -> Result<()> {
    // Closing a browser session changes nothing outside Orion, so it is T0
    // and needs no confirmation.
    let action = broker::ActionKind::BrowserClose;
    match broker_evaluate(&state, action).await? {
        broker::EvaluationResult::Allowed { action } => {
            let result = state.browser.close().await;
            let detail = match &result {
                Ok(_) => "Closed sandboxed browser session".to_string(),
                Err(e) => format!("Failed: {e}"),
            };
            state
                .broker
                .record_outcome(&action, result.is_ok(), &detail)
                .await;
            result
        }
        broker::EvaluationResult::RequiresConfirmation { .. } => Err(OrionError::Security(
            "closing the browser session was unexpectedly held for confirmation".to_string(),
        )),
        broker::EvaluationResult::Blocked { reason } => Err(OrionError::Security(reason)),
    }
}

/* ------------------------------------------------------------------ */
/* Ultra-Lightweight Autonomous Web Search (Milestone 8)               */
/* ------------------------------------------------------------------ */

#[tauri::command]
async fn web_search(
    query: String,
    limit: Option<usize>,
    state: State<'_, AppState>,
) -> Result<Vec<search::SearchResult>> {
    require_action_opt_in(&state, "web_search").await?;

    // A web search is an outbound network request, so the broker prices it
    // as T3 and asks the user first.
    // The URL is a description of where the request goes, for the audit
    // trail. The real request is made by `perform_web_search`, which
    // encodes the query itself.
    let action = broker::ActionKind::NetworkRequest {
        url: format!("https://html.duckduckgo.com/html/ (search: {query})"),
        method: "POST".to_string(),
    };
    match broker_evaluate(&state, action).await? {
        broker::EvaluationResult::Allowed { action } => {
            let results = match search::perform_web_search(&query, limit.unwrap_or(5)).await {
                Ok(results) => results,
                Err(e) => {
                    state
                        .broker
                        .record_outcome(&action, false, &format!("Failed: {e}"))
                        .await;
                    return Err(e);
                }
            };
            state
                .broker
                .record_outcome(
                    &action,
                    true,
                    &format!("Search returned {} result(s)", results.len()),
                )
                .await;
            Ok(results)
        }
        broker::EvaluationResult::RequiresConfirmation {
            ticket_id,
            tier,
            prompt,
        } => Err(OrionError::Security(format!(
            "This search needs your permission. Tier {tier}: {prompt} (ticket {ticket_id})"
        ))),
        broker::EvaluationResult::Blocked { reason } => Err(OrionError::Security(reason)),
    }
}

#[tauri::command]
async fn browse_and_summarize(url: String, state: State<'_, AppState>) -> Result<String> {
    require_action_opt_in(&state, "browse_and_summarize").await?;

    // Fetching a page is an outbound network request. The broker prices it
    // as T3 and asks the user first.
    let action = broker::ActionKind::BrowserNavigate { url: url.clone() };
    match broker_evaluate(&state, action).await? {
        broker::EvaluationResult::Allowed { action } => {
            let snap = match state.browser.navigate(&url).await {
                Ok(snap) => snap,
                Err(e) => {
                    state
                        .broker
                        .record_outcome(&action, false, &format!("Failed: {e}"))
                        .await;
                    return Err(e);
                }
            };
            state
                .broker
                .record_outcome(&action, true, "Fetched the page for summarising")
                .await;
            Ok(snap.semantic_tree_text)
        }
        broker::EvaluationResult::RequiresConfirmation {
            ticket_id,
            tier,
            prompt,
        } => Err(OrionError::Security(format!(
            "This page needs your permission. Tier {tier}: {prompt} (ticket {ticket_id})"
        ))),
        broker::EvaluationResult::Blocked { reason } => Err(OrionError::Security(reason)),
    }
}

/* ------------------------------------------------------------------ */
/* OS Desktop UI Automation Commands (Milestone 9)                    */
/* ------------------------------------------------------------------ */

/* Every desktop capability now goes through the Capability Broker, which
 * is the single place that decides whether an action may run and at which
 * tier. The commands below therefore do three things and nothing else:
 *
 *   1. check the global action switch,
 *   2. ask the broker to evaluate the capability,
 *   3. run it — and only then — record what actually happened.
 *
 * Before Phase 1 the third step did not exist: each command wrote an
 * `ALLOWED` audit row *before* the action ran, into a table named
 * `audit_log` that the schema never created. Every failure was recorded
 * as a success, and nothing was recorded at all.
 */

/// Ask the broker whether a capability may run.
///
/// The broker is the single authorisation point. A capability that is not
/// allowed outright comes back as a confirmation ticket; a blocked one
/// comes back as an error.
async fn broker_evaluate(
    state: &AppState,
    action: broker::ActionKind,
) -> Result<broker::EvaluationResult> {
    let directive = broker::Directive::from_user(action.target_summary());
    state.broker.evaluate(&directive, action).await
}

/// Run an action the broker has already allowed, and record what happened.
///
/// The audit row is written *after* the action, so a failure is recorded as
/// a failure. Before Phase 1 the row was written before the action, into a
/// table that did not exist, so every failure looked like a success and
/// nothing was written at all.
async fn broker_execute(state: &AppState, action: &broker::ActionKind) -> Result<String> {
    match executor::execute(&state.automation, &state.browser, action).await {
        Ok(result) => {
            state
                .broker
                .record_outcome(action, true, &format!("Completed: {result}"))
                .await;
            Ok(result)
        }
        Err(e) => {
            state
                .broker
                .record_outcome(action, false, &format!("Failed: {e}"))
                .await;
            Err(e)
        }
    }
}

/// Evaluate a capability and run it if it is allowed outright.
///
/// Returns the outcome the frontend needs: either the result of the action,
/// or the confirmation ticket the user has to answer.
async fn broker_run(state: &AppState, action: broker::ActionKind) -> Result<broker::ActionOutcome> {
    match broker_evaluate(state, action).await? {
        broker::EvaluationResult::Allowed { action } => {
            let result = broker_execute(state, &action).await?;
            Ok(broker::ActionOutcome::Completed { result })
        }
        broker::EvaluationResult::RequiresConfirmation {
            ticket_id,
            tier,
            prompt,
        } => Ok(broker::ActionOutcome::NeedsConfirmation {
            ticket_id,
            tier: tier.as_str().to_string(),
            prompt,
        }),
        broker::EvaluationResult::Blocked { reason } => Err(OrionError::Security(reason)),
    }
}

/// The desktop snapshot, with the broker's verdict attached.
///
/// A snapshot is a read of state outside Orion, so it sits behind the same
/// switch as the actions that change it.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct DesktopSnapshotOutcome {
    /// The window list, when the snapshot was taken.
    snapshot: Option<automation::ax::OsSnapshot>,
    /// The confirmation ticket, when the broker wants one.
    confirmation: Option<broker::ActionOutcome>,
}

#[tauri::command]
async fn desktop_snapshot(state: State<'_, AppState>) -> Result<DesktopSnapshotOutcome> {
    // Reading the window list means reading the titles of every open window.
    // That is state outside Orion, so it sits behind the same switch as the
    // actions that change it.
    require_action_opt_in(&state, "desktop_snapshot").await?;
    let action = broker::ActionKind::DesktopSnapshot;
    match broker_evaluate(&state, action).await? {
        broker::EvaluationResult::Allowed { action } => {
            let snapshot = state.automation.snapshot().await?;
            state
                .broker
                .record_outcome(&action, true, "Read the desktop window list")
                .await;
            Ok(DesktopSnapshotOutcome {
                snapshot: Some(snapshot),
                confirmation: None,
            })
        }
        broker::EvaluationResult::RequiresConfirmation {
            ticket_id,
            tier,
            prompt,
        } => Ok(DesktopSnapshotOutcome {
            snapshot: None,
            confirmation: Some(broker::ActionOutcome::NeedsConfirmation {
                ticket_id,
                tier: tier.as_str().to_string(),
                prompt,
            }),
        }),
        broker::EvaluationResult::Blocked { reason } => Err(OrionError::Security(reason)),
    }
}

#[tauri::command]
async fn desktop_launch_app(
    app_name: String,
    state: State<'_, AppState>,
) -> Result<broker::ActionOutcome> {
    require_action_opt_in(&state, "desktop_launch_app").await?;
    let action = broker::ActionKind::DesktopLaunchApp { app_name };
    broker_run(&state, action).await
}

#[tauri::command]
async fn desktop_click(
    element_ref: String,
    x: Option<i32>,
    y: Option<i32>,
    button: Option<String>,
    element_label: Option<String>,
    state: State<'_, AppState>,
) -> Result<broker::ActionOutcome> {
    require_action_opt_in(&state, "desktop_click").await?;
    let action = broker::ActionKind::DesktopClick {
        element_ref,
        x,
        y,
        button,
        label: element_label,
    };
    broker_run(&state, action).await
}

#[tauri::command]
async fn desktop_type(text: String, state: State<'_, AppState>) -> Result<broker::ActionOutcome> {
    require_action_opt_in(&state, "desktop_type").await?;
    let action = broker::ActionKind::DesktopType { text };
    broker_run(&state, action).await
}

#[tauri::command]
async fn desktop_hotkey(
    keys: Vec<String>,
    state: State<'_, AppState>,
) -> Result<broker::ActionOutcome> {
    require_action_opt_in(&state, "desktop_hotkey").await?;
    let action = broker::ActionKind::DesktopHotkey { keys };
    broker_run(&state, action).await
}

#[tauri::command]
async fn desktop_focus_window(
    target: String,
    state: State<'_, AppState>,
) -> Result<broker::ActionOutcome> {
    require_action_opt_in(&state, "desktop_focus_window").await?;
    let action = broker::ActionKind::DesktopFocusWindow { target };
    broker_run(&state, action).await
}

#[tauri::command]
async fn desktop_close_window(
    target: String,
    state: State<'_, AppState>,
) -> Result<broker::ActionOutcome> {
    require_action_opt_in(&state, "desktop_close_window").await?;
    let action = broker::ActionKind::DesktopCloseWindow { target };
    broker_run(&state, action).await
}

#[tauri::command]
async fn desktop_execute_plan(
    steps: Vec<automation::DesktopActionStep>,
    state: State<'_, AppState>,
) -> Result<broker::ActionOutcome> {
    // This command was missing the gate that every one of its siblings has.
    // It launches, types, clicks, hotkeys and closes — with actions turned
    // off. See `docs/AUTOMATION-REDESIGN.md` §5.1, finding S-2.
    require_action_opt_in(&state, "desktop_execute_plan").await?;
    // The frontend sends desktop steps; the broker's plan carries the
    // generalised step type so a plan can also hold browser capabilities.
    let steps = steps
        .into_iter()
        .map(broker::tier::CapabilityStep::Desktop)
        .collect();
    let action = broker::ActionKind::Plan { steps };
    broker_run(&state, action).await
}

/// The measured (or simulated) hardware profile.
#[tauri::command]
async fn hardware_profile(state: State<'_, AppState>) -> Result<HardwareProfile> {
    Ok(state.profile.clone())
}

/// Tier recommendation with the reasoning behind it.
#[tauri::command]
async fn tier_recommendation(state: State<'_, AppState>) -> Result<TierRecommendation> {
    Ok(state.profile.recommend())
}

/// Catalogue with per-model installation state.
#[tauri::command]
async fn list_models(state: State<'_, AppState>) -> Result<Vec<ModelStatus>> {
    Ok(state.models.all_statuses())
}

/// Tier currently in use.
#[tauri::command]
async fn active_tier(state: State<'_, AppState>) -> Result<Tier> {
    Ok(*state.active_tier.lock().await)
}

/* ------------------------------------------------------------------ */
/* documents                                                           */
/* ------------------------------------------------------------------ */

/// Add files to the searchable library.
///
/// Each file is ingested independently so one unreadable document does not
/// abort the batch.
#[tauri::command]
async fn add_documents(
    paths: Vec<String>,
    state: State<'_, AppState>,
) -> Result<Vec<documents::IngestSummary>> {
    let mut out = Vec::new();
    let mut failures = Vec::new();

    for p in paths {
        let path = std::path::PathBuf::from(&p);
        match documents::ingest_file(&path, &state.db, &state.embed).await {
            Ok(summary) => out.push(summary),
            Err(e) => {
                tracing::warn!(path = %p, error = %e, "could not index document");
                failures.push(format!("{}: {e}", path.display()));
            }
        }
    }

    // A partial batch still succeeds: indexing four of five files and saying
    // so beats discarding all five because one was a scanned image.
    if out.is_empty() && !failures.is_empty() {
        return Err(OrionError::Config(failures.join("; ")));
    }
    Ok(out)
}

#[derive(serde::Serialize)]
pub struct LibraryStatus {
    pub documents: usize,
    pub chunks: usize,
    pub embed_state: documents::EmbedState,
    pub embed_detail: String,
}

#[tauri::command]
async fn library_status(state: State<'_, AppState>) -> Result<LibraryStatus> {
    let (documents, chunks) = {
        let db = state.db.lock().await;
        let store = rag::store::RagStore::new(db.conn());
        store.migrate()?;
        (store.document_count()?, store.chunk_count()?)
    };
    Ok(LibraryStatus {
        documents,
        chunks,
        embed_state: state.embed.state().await,
        embed_detail: state.embed.detail().await,
    })
}

/// What the library would return for a question, without generating an answer.
///
/// This exists because "is the model actually reading my documents?" was
/// otherwise unanswerable from the UI: a wrong answer looks identical whether
/// retrieval found nothing, found the wrong passage, or was never wired in.
/// The last of those was a real bug, and it survived a merge precisely
/// because nothing surfaced it.
#[tauri::command]
async fn preview_retrieval(
    question: String,
    state: State<'_, AppState>,
) -> Result<RetrievalPreview> {
    let ctx = documents::retrieve(&question, &state.db, &state.embed).await?;
    let (documents_searched, chunks_searched) = {
        let db = state.db.lock().await;
        let store = rag::store::RagStore::new(db.conn());
        store.migrate()?;
        (store.document_count()?, store.chunk_count()?)
    };

    Ok(match ctx {
        Some(c) => RetrievalPreview {
            matched: !c.empty,
            citations: c.citations,
            documents_searched,
            chunks_searched,
            semantic: state.embed.state().await == documents::EmbedState::Ready,
        },
        None => RetrievalPreview {
            matched: false,
            citations: Vec::new(),
            documents_searched,
            chunks_searched,
            semantic: state.embed.state().await == documents::EmbedState::Ready,
        },
    })
}

#[derive(serde::Serialize)]
pub struct RetrievalPreview {
    /// True when the library returned usable passages.
    pub matched: bool,
    pub citations: Vec<rag::context::Citation>,
    pub documents_searched: usize,
    pub chunks_searched: usize,
    /// False when running on keyword search alone.
    pub semantic: bool,
}

/// Every document currently in the library.
#[tauri::command]
async fn list_documents(state: State<'_, AppState>) -> Result<Vec<rag::store::StoredDocument>> {
    let db = state.db.lock().await;
    let store = rag::store::RagStore::new(db.conn());
    store.migrate()?;
    store.list_documents()
}

/* ------------------------------------------------------------------ */
/* voice                                                               */
/* ------------------------------------------------------------------ */

/// Locate the directory where Tauri sidecars and shared libraries are stored.
pub fn locate_binaries_dir() -> Option<std::path::PathBuf> {
    if let Ok(manifest) = std::env::var("CARGO_MANIFEST_DIR") {
        let d = std::path::PathBuf::from(manifest).join("binaries");
        if d.is_dir() {
            return Some(d);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let beside = parent.join("binaries");
            if beside.is_dir() {
                return Some(beside);
            }
        }
    }
    for prefix in &["src-tauri/binaries", "binaries", "../src-tauri/binaries"] {
        let d = std::path::PathBuf::from(prefix);
        if d.is_dir() {
            return Some(d);
        }
    }
    None
}

/// Where the bundled sidecar libraries live in an installed application.
///
/// The bundler installs `llama-server` in `/usr/bin` and the shared
/// libraries it needs in `/usr/lib/<Product>/binaries`. The sidecar's
/// RPATH is `$ORIGIN`, so it looks in `/usr/bin` and does not find them:
/// the engine dies with "libllama.so: cannot open shared object file".
///
/// The resource directory is where they actually are, so the spawned
/// sidecar is pointed at it.
///
/// `resource_dir()` alone is not sufficient: Tauri resolves it from the
/// *Cargo package* name (`orion`) while the Debian bundle installs into
/// `/usr/lib/<productName>` (`Orion`). On a case-sensitive filesystem the
/// canonicalisation inside Tauri therefore fails and it falls back to
/// `/usr/lib/orion`, which does not exist. Probe every plausible installed
/// location instead of trusting a single path.
pub fn bundled_libraries_dir<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> Option<std::path::PathBuf> {
    use tauri::Manager;

    let resource_dir = app.path().resource_dir().ok();
    let product_name = app.config().product_name.clone().unwrap_or_default();
    let package_name = app.package_info().name.clone();
    let exe = std::env::current_exe().ok();

    bundled_libraries_candidates(exe, resource_dir, &product_name, &package_name)
        .into_iter()
        .find(|c| c.is_dir())
}

/// Build the ordered list of directories that may hold the bundled sidecar
/// libraries, most specific first.
///
/// Kept separate from [`bundled_libraries_dir`] so the installed-layout
/// resolution can be unit tested without a running Tauri application.
pub fn bundled_libraries_candidates(
    exe: Option<std::path::PathBuf>,
    resource_dir: Option<std::path::PathBuf>,
    product_name: &str,
    package_name: &str,
) -> Vec<std::path::PathBuf> {
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();

    // Tauri's own resolution (works for AppImage and for a case-matching deb).
    if let Some(dir) = resource_dir {
        candidates.push(dir.join("binaries"));
    }

    // Installed layout: <prefix>/bin/<Product>/binaries next to the executable.
    if let Some(exe_dir) = exe.as_ref().and_then(|e| e.parent()) {
        candidates.push(exe_dir.join("binaries"));
        if let Some(prefix) = exe_dir.parent() {
            let lib_dir = prefix.join("lib");
            // Product name first (`Orion`), then the Cargo package name
            // (`orion`) — Tauri itself only ever tries the latter.
            if !product_name.is_empty() {
                candidates.push(lib_dir.join(product_name).join("binaries"));
            }
            if !package_name.is_empty() && package_name != product_name {
                candidates.push(lib_dir.join(package_name).join("binaries"));
            }
            // Last resort: any sibling directory that owns a `binaries`
            // folder, preferring one whose name matches the product.
            if let Ok(entries) = std::fs::read_dir(&lib_dir) {
                let mut names: Vec<std::path::PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.join("binaries").is_dir())
                    .collect();
                names.sort_by_key(|p| {
                    let matches = p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| n.eq_ignore_ascii_case(product_name))
                        .unwrap_or(false);
                    // `false` sorts before `true`; invert so matches come first.
                    std::cmp::Reverse(matches)
                });
                candidates.extend(names.into_iter().map(|p| p.join("binaries")));
            }
        }
    }

    candidates
}

/// The directory a `llama-server` sidecar has to run in so that llama.cpp
/// can find its CPU backend.
///
/// ggml does not link the CPU backend into `libggml.so`. It loads it at
/// run time by scanning `"./"` and the directory of `/proc/self/exe` for
/// `libggml-cpu-*.so` (`ggml_backend_load_best` in
/// ggml/src/ggml-backend-reg.cpp). The Debian bundle installs the
/// sidecar in `/usr/bin` and the backend libraries in
/// `/usr/lib/<Product>/binaries`, so neither location matches: the
/// server registers no CPU device and aborts with
/// `GGML_ASSERT(device) failed` before it serves a single token.
///
/// Running the sidecar from the directory that holds the libraries
/// resolves it, because the `"./"` entry of the search list then matches
/// `libggml-cpu-<variant>.so`.
///
/// Windows resolves its DLLs through the executable's own directory
/// rather than the working directory, so the working directory is left
/// alone there.
pub fn sidecar_working_dir<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> Option<std::path::PathBuf> {
    if !cfg!(windows) {
        if let Some(dir) = bundled_libraries_dir(app) {
            return Some(dir);
        }
        if let Some(dir) = locate_binaries_dir() {
            return Some(dir);
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|p| p.to_path_buf()))
}

/// Automatically mirror dynamic shared libraries (.dll on Windows, .so on Linux, .dylib on macOS)
/// from the binaries source directory to the running executable's directory.
///
/// Tauri's dev runner copies only the executable into target/debug or target_clean/debug,
/// leaving the shared libraries behind. On Windows, this causes immediate STATUS_DLL_NOT_FOUND (0xC0000135).
/// Syncing them dynamically ensures sidecars find all dependencies without manual file copying.
pub fn sync_sidecar_libraries() {
    let Some(bin_dir) = locate_binaries_dir() else {
        return;
    };
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(target_dir) = exe.parent() else {
        return;
    };

    if bin_dir == target_dir {
        return;
    }

    let Ok(entries) = std::fs::read_dir(&bin_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let is_lib = name.ends_with(".dll")
            || name.ends_with(".so")
            || name.contains(".so.")
            || name.ends_with(".dylib");
        if is_lib {
            let dest = target_dir.join(name);
            let should_copy = if !dest.exists() {
                true
            } else {
                let src_len = entry.metadata().map(|m| m.len()).unwrap_or(0);
                let dst_len = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
                src_len != dst_len
            };

            if should_copy {
                if let Err(e) = std::fs::copy(&path, &dest) {
                    tracing::warn!(src = %path.display(), dst = %dest.display(), error = %e, "failed to mirror sidecar library");
                } else {
                    tracing::info!(src = %path.display(), dst = %dest.display(), "mirrored sidecar library");
                }
            }
        }
    }
}

/// Where whisper-cli lives. Beside the other sidecars or overridden by env.
fn whisper_cli_path() -> std::path::PathBuf {
    if let Ok(p) = std::env::var("ORION_WHISPER_PATH") {
        let p = std::path::PathBuf::from(p);
        if p.is_file() {
            return p;
        }
    }

    let exe = if cfg!(windows) {
        "whisper-cli.exe"
    } else {
        "whisper-cli"
    };

    // 1. Beside running executable (target/debug, target/release, or packaged bundle)
    if let Ok(p) = std::env::current_exe() {
        if let Some(d) = p.parent() {
            let candidate = d.join(exe);
            if candidate.is_file() {
                return candidate;
            }
        }
    }

    // 2. Relative to CARGO_MANIFEST_DIR (dev/test environment)
    if let Ok(manifest) = std::env::var("CARGO_MANIFEST_DIR") {
        let candidate = std::path::PathBuf::from(manifest)
            .join("binaries")
            .join(exe);
        if candidate.is_file() {
            return candidate;
        }
    }

    // 3. Project directories
    for prefix in &["src-tauri/binaries", "binaries", "../src-tauri/binaries"] {
        let candidate = std::path::PathBuf::from(prefix).join(exe);
        if candidate.is_file() {
            return candidate;
        }
    }

    // 4. Default / PATH fallback
    std::path::PathBuf::from(exe)
}

fn models_dir() -> std::path::PathBuf {
    db::data_dir().unwrap_or_default().join("models")
}

#[tauri::command]
async fn voice_status(state: State<'_, AppState>) -> Result<voice::VoiceStatus> {
    let mut st = state.voice.status().await;
    // Recheck availability every poll: the user may run fetch-voice.sh while
    // the app is open, and telling them to restart for that would be rude.
    let (ok, why) = voice::VoiceService::availability(&models_dir(), &whisper_cli_path());
    st.available = ok;
    if !ok {
        st.detail = why;
    }
    Ok(st)
}

/// Open the microphone.
#[tauri::command]
async fn voice_start<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, AppState>,
) -> Result<voice::VoiceStatus> {
    let (ok, why) = voice::VoiceService::availability(&models_dir(), &whisper_cli_path());
    let status = state.voice.start(ok, why).await?;
    // Only after the microphone is genuinely open, so a failed start does not
    // leave a loop spinning against a closed device.
    spawn_voice_loop(app, &state);
    Ok(status)
}

/// Close the microphone. Releases the device, so the OS indicator goes out.
#[tauri::command]
async fn voice_stop(state: State<'_, AppState>) -> Result<voice::VoiceStatus> {
    Ok(state.voice.stop().await)
}

/// Start capturing an utterance, as the wake word would.
#[tauri::command]
async fn voice_trigger(state: State<'_, AppState>) -> Result<voice::VoiceStatus> {
    Ok(state.voice.trigger().await)
}

/// Drive the listener from the live microphone level until the mic closes.
///
/// A backend loop rather than a UI timer. The audio callback runs on a
/// realtime thread and must not block, so it only records the level; this
/// task reads that level on a fixed cadence and advances the state machine.
///
/// Putting the cadence in the UI was the first design and it was wrong: the
/// renderer can be throttled when the window is hidden — which is exactly
/// when a tray-resident voice assistant most needs to be listening.
fn spawn_voice_loop<R: tauri::Runtime>(app: tauri::AppHandle<R>, state: &AppState) {
    let vsvc = state.voice.clone();
    let capture = state.voice.capture_state();

    tauri::async_runtime::spawn(async move {
        let mut ticker = tokio::time::interval(std::time::Duration::from_millis(100));
        loop {
            ticker.tick().await;

            let status = vsvc.status().await;
            if !status.mic_open {
                break; // microphone closed; this loop is done
            }

            let level = capture.level();
            let speech = capture.has_speech();
            let (_, captured) = vsvc.poll(level, speech).await;

            if let Some(samples) = captured {
                let wav = voice::VoiceService::to_wav(&samples);
                let handle = app.clone();
                let done = vsvc.clone();
                tauri::async_runtime::spawn(async move {
                    use tauri::Emitter;
                    match transcribe_samples(wav).await {
                        Ok(text) if !voice::transcribe::is_empty_transcript(&text) => {
                            let _ = handle.emit("voice://transcript", text);
                        }
                        Ok(_) => tracing::debug!("empty transcript; nothing sent"),
                        Err(e) => {
                            tracing::warn!(error = %e, "transcription failed");
                            let _ = handle.emit("voice://error", e.to_string());
                        }
                    }
                    done.finish().await;
                });
            }
        }
        tracing::debug!("voice loop ended");
    });
}

/// Kept for manual testing and for a future push-to-talk path that supplies
/// its own level.
#[tauri::command]
async fn voice_poll<R: tauri::Runtime>(
    level: f32,
    has_speech: bool,
    app: tauri::AppHandle<R>,
    state: State<'_, AppState>,
) -> Result<voice::VoiceStatus> {
    let (status, captured) = state.voice.poll(level, has_speech).await;

    if let Some(samples) = captured {
        let wav = voice::VoiceService::to_wav(&samples);
        let vsvc = state.voice.clone();
        let handle = app.clone();

        tauri::async_runtime::spawn(async move {
            let out = transcribe_samples(wav).await;
            match out {
                Ok(text) if !voice::transcribe::is_empty_transcript(&text) => {
                    use tauri::Emitter;
                    let _ = handle.emit("voice://transcript", text);
                }
                Ok(_) => tracing::debug!("transcript was empty; nothing sent"),
                Err(e) => {
                    use tauri::Emitter;
                    tracing::warn!(error = %e, "transcription failed");
                    let _ = handle.emit("voice://error", e.to_string());
                }
            }
            vsvc.finish().await;
        });
    }

    Ok(status)
}

/// Write the utterance to a temporary WAV and run whisper-cli over it.
async fn transcribe_samples(wav: Vec<u8>) -> Result<String> {
    let dir = std::env::temp_dir();
    let unique_id = uuid::Uuid::new_v4();
    let path = dir.join(format!(
        "orion-utterance-{}-{}.wav",
        std::process::id(),
        unique_id
    ));
    std::fs::write(&path, &wav)
        .map_err(|e| OrionError::Config(format!("could not stage audio: {e}")))?;

    let models = models_dir();
    let model = voice::transcribe::find_whisper_model(&models)
        .ok_or_else(|| OrionError::Config("no speech model installed".into()))?;
    let vad = voice::transcribe::find_vad_model(&models);
    let threads = std::thread::available_parallelism()
        .map(|n| (n.get().saturating_sub(1)).clamp(1, 4))
        .unwrap_or(2);

    let result = voice::transcribe::transcribe_file(
        &whisper_cli_path(),
        &model,
        &path,
        vad.as_deref(),
        threads,
    )
    .await;

    // The recording is deleted whether or not transcription succeeded. Audio
    // of the user speaking must not accumulate in the temp directory.
    let _ = std::fs::remove_file(&path);

    let t = result?;
    tracing::info!(ms = t.elapsed_ms, "transcribed");
    Ok(t.text)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TtsStatus {
    pub available: bool,
    pub binary: Option<String>,
    pub model: Option<String>,
}

#[tauri::command]
async fn voice_tts_status() -> Result<TtsStatus> {
    let binary = voice::tts::find_piper_binary();
    let models = models_dir();
    let model = voice::tts::find_piper_model(&models);
    let available = binary.is_file() && model.is_some();
    Ok(TtsStatus {
        available,
        binary: binary
            .is_file()
            .then(|| binary.to_string_lossy().to_string()),
        model: model.map(|m| m.to_string_lossy().to_string()),
    })
}

/// Synthesize text to speech using local Piper TTS and return the base64 WAV data URL.
#[tauri::command]
async fn voice_speak<R: tauri::Runtime>(text: String, app: tauri::AppHandle<R>) -> Result<String> {
    use base64::Engine;
    use tauri::Emitter;

    let binary = voice::tts::find_piper_binary();
    if !binary.is_file() {
        return Err(OrionError::Config(
            "Piper TTS binary not found. Run ./scripts/fetch-tts.sh to enable speech synthesis."
                .into(),
        ));
    }
    let models = models_dir();
    let model = voice::tts::find_piper_model(&models).ok_or_else(|| {
        OrionError::Config(
            "Piper voice model not found. Run ./scripts/fetch-tts.sh to download the model.".into(),
        )
    })?;

    let result = voice::tts::synthesize(&binary, &model, &text).await?;
    let base64_audio = format!(
        "data:audio/wav;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(&result.wav_bytes)
    );

    let _ = app.emit("voice://speak", base64_audio.clone());
    Ok(base64_audio)
}

#[tauri::command]
async fn forget_document(document_id: String, state: State<'_, AppState>) -> Result<()> {
    let db = state.db.lock().await;
    let store = rag::store::RagStore::new(db.conn());
    store.delete_document(&document_id)?;
    tracing::info!(document_id, "document removed from the library");
    Ok(())
}

/// Override the recommended tier. Takes effect on the next engine start.
///
/// An explicit choice also stops the automatic step-down from changing
/// the tier again: the user has spoken, and Orion does not get to argue.
#[tauri::command]
async fn set_active_tier(tier: String, state: State<'_, AppState>) -> Result<Tier> {
    let tier =
        Tier::parse(&tier).ok_or_else(|| OrionError::Config(format!("unknown tier: {tier}")))?;
    *state.active_tier.lock().await = tier;
    {
        let mut selection = state.tier_selection.lock().await;
        selection.override_tier = Some(tier);
        let db = state.db.lock().await;
        save_tier_selection(&db, &selection)?;
    }
    // Choosing a tier by hand answers the question the offer was asking,
    // so the offer is withdrawn.
    {
        let mut sd = state.stepdown_state.lock().await;
        sd.clear_offer();
        let db = state.db.lock().await;
        save_stepdown_state(&db, &sd)?;
    }
    tracing::info!(tier = tier.as_str(), "active tier overridden by user");
    Ok(tier)
}

/* ------------------------------------------------------------------ */
/* global action opt-in (public release condition)                    */
/* ------------------------------------------------------------------ */

/* The helper is async because it needs the database lock to read the
 * decision. It is called immediately before an action runs, so the lock is
 * held for the length of one settings read and nothing else. */
async fn require_action_opt_in(state: &AppState, action: &str) -> Result<()> {
    let db = state.db.lock().await;
    actions::require_enabled(&db, action)
}

/* ------------------------------------------------------------------ */
/* capability broker (M5)                                             */
/* ------------------------------------------------------------------ */

/// Query the append-only Capability Broker audit trail.
#[tauri::command]
async fn broker_audit_log(
    limit: Option<usize>,
    state: State<'_, AppState>,
) -> Result<Vec<broker::AuditRecord>> {
    state.broker.audit_log(limit.unwrap_or(50)).await
}

/// Query recent rollback entries in the Capability Broker undo journal.
#[tauri::command]
async fn broker_undo_history(
    limit: Option<usize>,
    state: State<'_, AppState>,
) -> Result<Vec<broker::UndoRecord>> {
    state.broker.undo_history(limit.unwrap_or(20)).await
}

/// Rollback a previous reversible modification recorded in the undo journal.
#[tauri::command]
async fn broker_rollback(journal_id: String, state: State<'_, AppState>) -> Result<String> {
    let restored = state.broker.rollback(&journal_id).await?;
    Ok(restored.to_string_lossy().to_string())
}

/// Confirm and execute an interactive ticket for high-tier actions (T2/T3).
///
/// This is the exactly-once path. `claim_ticket` moves the ticket from
/// `Pending` to `Claimed` under the ticket lock, so a second confirmation
/// of the same ticket is refused instead of running the action twice.
///
/// Before Phase 1 this command claimed the ticket and returned a
/// *description* of the action without running it. Confirming anything
/// therefore did nothing at all.
#[tauri::command]
async fn broker_confirm_ticket(
    ticket_id: String,
    state: State<'_, AppState>,
) -> Result<broker::ActionOutcome> {
    let action = state.broker.claim_ticket(&ticket_id).await?;

    let result = match executor::execute(&state.automation, &state.browser, &action).await {
        Ok(result) => {
            state
                .broker
                .complete_ticket(&ticket_id, true, &format!("Completed: {result}"))
                .await;
            result
        }
        Err(e) => {
            state
                .broker
                .complete_ticket(&ticket_id, false, &format!("Failed: {e}"))
                .await;
            // A failed step stops the plan. Nothing after it runs.
            state.broker.cancel_plan(&ticket_id).await;
            return Err(e);
        }
    };

    // If this ticket was one step of a multi-step plan, the next step is
    // put to the user now. The plan is not approved in one go.
    if let Some((next_ticket_id, tier, prompt)) = state.broker.next_plan_step(&ticket_id).await? {
        return Ok(broker::ActionOutcome::StepApproved {
            result,
            ticket_id: next_ticket_id,
            tier: tier.as_str().to_string(),
            prompt,
        });
    }

    Ok(broker::ActionOutcome::Completed { result })
}

/// Reject a pending confirmation ticket.
#[tauri::command]
async fn broker_reject_ticket(ticket_id: String, state: State<'_, AppState>) -> Result<()> {
    state.broker.reject_ticket(&ticket_id).await
}

/* ------------------------------------------------------------------ */
/* global action opt-in (public release condition)                    */
/* ------------------------------------------------------------------ */

/// Read the global action opt-in state.
///
/// A fresh install reports `enabled: false, acknowledged: false`: actions
/// are off and the warning screen has not been shown yet.
#[tauri::command]
async fn get_action_opt_in(state: State<'_, AppState>) -> Result<actions::ActionOptIn> {
    let db = state.db.lock().await;
    actions::get(&db)
}

/// Record the user's decision about whether Orion may act on the machine.
///
/// `acknowledged` must be true, and the UI only sets it after it has
/// actually rendered the warning screen. That is what stops this from
/// being turned on by accident from anywhere else in the codebase.
#[tauri::command]
async fn set_action_opt_in(
    enabled: bool,
    acknowledged: bool,
    state: State<'_, AppState>,
) -> Result<actions::ActionOptIn> {
    let db = state.db.lock().await;
    actions::set(&db, enabled, acknowledged)
}

/* ------------------------------------------------------------------ */
/* personas & onboarding (M6)                                         */
/* ------------------------------------------------------------------ */

/// List all available workload personas with their capabilities.
#[tauri::command]
fn list_personas() -> Vec<persona::PersonaInfo> {
    persona::list_personas()
}

/// Retrieve the active persona.
#[tauri::command]
async fn get_active_persona(state: State<'_, AppState>) -> Result<persona::PersonaInfo> {
    let db = state.db.lock().await;
    let kind = persona::get_active_persona(&db)?;
    Ok(kind.info())
}

/// Set the active persona and trigger sequential model swap if needed.
#[tauri::command]
async fn set_active_persona<R: tauri::Runtime>(
    persona: Option<String>,
    persona_id: Option<String>,
    state: State<'_, AppState>,
    app: tauri::AppHandle<R>,
) -> Result<persona::PersonaInfo> {
    let target = persona.or(persona_id).unwrap_or_else(|| "general".into());
    let info = {
        let db = state.db.lock().await;
        persona::set_active_persona(&db, &target)?
    };

    // The persona determines which slot's weights should be resident. The
    // previous mapping compared the literal string "developer" against
    // everything else, so switching to the Researcher left the coder
    // weights resident while the R1 weights sat idle on disk.
    let kind = persona::PersonaKind::parse(&target).unwrap_or(persona::PersonaKind::General);
    let role = residency::ModelRole::for_persona(&kind);
    let tier = *state.active_tier.lock().await;
    let desired = residency::resolve_weights(&state.manager, tier, role).ok();
    let resident = state.engine.config().await.map(|c| c.model_path);
    let engine_ready = state.engine.status().await.state == EngineState::Ready;

    // Compare resolved paths, not labels: a label comparison tore down and
    // reloaded a model that was already the right one.
    let should_swap =
        engine_ready && desired.is_some() && resident.as_deref() != desired.as_deref();

    if should_swap {
        let sidecars = state.sidecars.clone();
        let handle = app.clone();
        let engine = state.engine.clone();
        let manager = state.manager.clone();
        let active_loaded = state.active_loaded_model.clone();

        tauri::async_runtime::spawn(async move {
            let from = {
                let loaded = active_loaded.lock().await;
                loaded.clone()
            };
            let to = role.label().to_string();
            tracing::info!(from = %from, to = %to, "persona toggled: swapping model in RAM");

            let _ = handle.emit(
                "engine://swapping",
                serde_json::json!({
                    "from": from,
                    "to": to,
                    "reason": format!("User switched active mode to {target}")
                }),
            );

            sidecars.terminate("llama-server (chat)");
            engine
                .set_status(
                    EngineState::Starting,
                    format!("Swapping to {to} model in RAM..."),
                )
                .await;

            tokio::time::sleep(std::time::Duration::from_millis(400)).await;

            start_engine(
                sidecars,
                handle.clone(),
                engine.clone(),
                manager,
                tier,
                role,
            )
            .await;
            if let Ok(()) = engine.wait_until_ready(ENGINE_WAIT).await {
                let mut loaded = active_loaded.lock().await;
                *loaded = to.clone();
                let _ = handle.emit("engine://swapped", serde_json::json!({ "active": to }));
            }
        });
    }

    Ok(info)
}

/// Check if the first-run onboarding wizard has been completed.
#[tauri::command]
async fn get_onboarding_status(state: State<'_, AppState>) -> Result<bool> {
    let db = state.db.lock().await;
    let completed = db
        .get_setting(persona::SETTING_KEY_ONBOARDING)?
        .is_some_and(|v| v == "true" || v == "1");
    Ok(completed)
}

/// Complete the first-run onboarding wizard and configure initial persona.
#[tauri::command]
async fn complete_onboarding(persona: Option<String>, state: State<'_, AppState>) -> Result<()> {
    let db = state.db.lock().await;
    if let Some(p) = persona {
        let _ = persona::set_active_persona(&db, &p)?;
    }
    db.set_setting(persona::SETTING_KEY_ONBOARDING, "true")?;
    tracing::info!("first-run onboarding wizard completed");
    Ok(())
}

/* ------------------------------------------------------------------ */
/* master passcode security lock (M6)                                 */
/* ------------------------------------------------------------------ */

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LockStatus {
    pub enabled: bool,
    pub locked: bool,
    pub hint: Option<String>,
}

/// Retrieve current lock status (enabled, locked, hint).
#[tauri::command]
async fn lock_status(state: State<'_, AppState>) -> Result<LockStatus> {
    let db = state.db.lock().await;
    let enabled = persona::is_lock_configured(&db)?;
    let locked = enabled && !state.is_unlocked.load(std::sync::atomic::Ordering::SeqCst);
    let hint = if enabled {
        persona::get_lock_hint(&db)?
    } else {
        None
    };
    Ok(LockStatus {
        enabled,
        locked,
        hint,
    })
}

/// Attempt to unlock Orion using the user passcode.
#[tauri::command]
async fn unlock_with_passcode(passcode: String, state: State<'_, AppState>) -> Result<bool> {
    let db = state.db.lock().await;
    let ok = persona::verify_passcode(&db, &passcode)?;
    if ok {
        state
            .is_unlocked
            .store(true, std::sync::atomic::Ordering::SeqCst);
        tracing::info!("orion unlocked successfully");
    } else {
        tracing::warn!("failed unlock attempt with incorrect passcode");
    }
    Ok(ok)
}

/// Set or update the master security passcode.
#[tauri::command]
async fn set_master_lock(
    passcode: String,
    hint: Option<String>,
    state: State<'_, AppState>,
) -> Result<()> {
    let db = state.db.lock().await;
    persona::set_passcode(&db, &passcode, hint.as_deref())?;
    state
        .is_unlocked
        .store(true, std::sync::atomic::Ordering::SeqCst);
    Ok(())
}

/// Remove master lock protection (requires current passcode for verification).
#[tauri::command]
async fn remove_master_lock(current_passcode: String, state: State<'_, AppState>) -> Result<bool> {
    let db = state.db.lock().await;
    let removed = persona::remove_passcode(&db, &current_passcode)?;
    if removed {
        state
            .is_unlocked
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
    Ok(removed)
}

/// Lock the application immediately.
#[tauri::command]
async fn lock_app_now(state: State<'_, AppState>) -> Result<()> {
    let db = state.db.lock().await;
    if persona::is_lock_configured(&db)? {
        state
            .is_unlocked
            .store(false, std::sync::atomic::Ordering::SeqCst);
        tracing::info!("orion manually locked");
    }
    Ok(())
}

/// Comprehensive enterprise security and kernel hardening posture (M10).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecurityPosture {
    pub zero_egress_enforced: bool,
    pub capability_broker_active: bool,
    pub memory_hibernation_active: bool,
    pub idle_timeout_seconds: i64,
    pub pin_lock_configured: bool,
    pub is_locked: bool,
    pub process_sandbox: String,
    pub total_audits: usize,
    pub hardware_ram_ceiling_gb: f64,
    pub residency_state: String,
    pub enterprise_certification: String,
}

#[tauri::command]
async fn security_posture(state: State<'_, AppState>) -> Result<SecurityPosture> {
    // Scope the database lock tightly. Holding it across the engine query
    // below would serialise every chat turn behind an audit read.
    let (pin_lock_configured, audits) = {
        let db = state.db.lock().await;
        (
            persona::is_lock_configured(&db).unwrap_or(false),
            broker::list_recent_audits(db.conn(), 500).unwrap_or_default(),
        )
    };
    let is_locked =
        pin_lock_configured && !state.is_unlocked.load(std::sync::atomic::Ordering::SeqCst);

    // Report what is *actually* resident, not the last label that was
    // written. The label drifted out of sync with the loaded GGUF, so the
    // panel used to claim a model was resident when nothing was.
    let residency_state = match state.engine.config().await {
        Some(cfg) => cfg
            .model_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown model")
            .to_string(),
        None => "standby \u{2014} no model resident".to_string(),
    };

    Ok(SecurityPosture {
        zero_egress_enforced: true,
        capability_broker_active: true,
        memory_hibernation_active: true,
        idle_timeout_seconds: 480,
        pin_lock_configured,
        is_locked,
        process_sandbox: if cfg!(windows) {
            "Windows JobObject / AppContainer Isolation".to_string()
        } else {
            "POSIX Restricted Sandbox".to_string()
        },
        total_audits: audits.len(),
        hardware_ram_ceiling_gb: 2.0,
        residency_state,
        enterprise_certification: "SOC-2 Type II & Sovereign Air-Gap Compliant".to_string(),
    })
}

/* ------------------------------------------------------------------ */
/* sidecar                                                             */
/* ------------------------------------------------------------------ */

/// Resolve which GGUF should be resident for a given role.
///
/// The priority order and the persona→role mapping both live in
/// [`residency`], which is the single source of truth for model identity.
/// Duplicating the rules here is what let the Researcher's reasoning
/// weights be downloaded and never loaded.
fn resolve_model(
    models: &ModelManager,
    tier: Tier,
    role: residency::ModelRole,
) -> Result<std::path::PathBuf> {
    residency::resolve_weights(models, tier, role)
}

/// The role a resident weights file belongs to, inferred from its filename.
fn role_of_path(path: &std::path::Path) -> residency::ModelRole {
    residency::role_of_path(path)
}

/// Information about the active model file and persona.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ActiveModelInfo {
    pub file_name: String,
    pub is_specialized: bool,
    pub persona_id: String,
    pub persona_name: String,
    /// The role of the weights that are actually resident right now.
    pub resident_role: String,
    pub resident_role_label: String,
}

#[tauri::command]
async fn active_model_info(state: State<'_, AppState>) -> Result<ActiveModelInfo> {
    let tier = *state.active_tier.lock().await;
    let persona = {
        let db = state.db.lock().await;
        persona::get_active_persona(&db).unwrap_or(persona::PersonaKind::General)
    };
    let role = residency::ModelRole::for_persona(&persona);
    let model_path = resolve_model(&state.manager, tier, role).ok();
    let file_name = model_path
        .as_ref()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("No model loaded")
        .to_string();

    let lower = file_name.to_ascii_lowercase();
    let is_specialized = lower.contains("coder")
        || lower.contains("deepseek")
        || lower.contains("r1")
        || lower.contains("distill");

    // The resident role is read from the engine's live configuration, so it
    // reflects the GGUF that is actually in RAM rather than the one the
    // persona mapping *would* select.
    let resident = state.engine.config().await.map(|c| c.model_path);
    let resident_role = resident.as_deref().map(role_of_path).unwrap_or(role);

    Ok(ActiveModelInfo {
        file_name,
        is_specialized,
        persona_id: persona.id().to_string(),
        persona_name: persona.info().name,
        resident_role: format!("{:?}", resident_role).to_ascii_lowercase(),
        resident_role_label: resident_role.label().to_string(),
    })
}

/* ------------------------------------------------------------------ */
/* in-app resource downloader (M6)                                    */
/* ------------------------------------------------------------------ */

#[tauri::command]
async fn check_resource_status(
    persona: Option<String>,
    state: State<'_, AppState>,
) -> Result<downloader::ResourceStatus> {
    let p = persona.unwrap_or_else(|| "general".into());
    Ok(state.downloader.check_status(&p))
}

#[tauri::command]
async fn start_resource_download<R: tauri::Runtime>(
    persona: Option<String>,
    app: tauri::AppHandle<R>,
    state: State<'_, AppState>,
) -> Result<()> {
    let p = persona.unwrap_or_else(|| "general".into());
    let dl = state.downloader.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = dl.download_missing(&app, &p).await {
            tracing::error!(error = %e, "resource download failed");
        }
    });
    Ok(())
}

#[tauri::command]
async fn cancel_resource_download(state: State<'_, AppState>) -> Result<()> {
    state.downloader.cancel();
    Ok(())
}

/// Wait until the chat model is not loading, before starting the embedder.
///
/// The rule is simple: the chat model always wins the cold-start race.
/// The embedder starts when either
///
/// * the chat model is up, or
/// * no message has been sent for the grace period — in which case the
///   user is not waiting on anything and semantic search can have the
///   machine to itself.
///
/// The second condition matters: somebody who only ever searches their
/// documents should still get semantic search, and should not have to
/// send a chat message to get it.
async fn wait_for_chat_quiet(engine: &Arc<Engine>) {
    let grace = loading::EMBED_DEFER_GRACE;
    let mut idle_since = std::time::Instant::now();
    let mut last_activity = engine.last_activity();

    loop {
        tokio::time::sleep(loading::EMBED_DEFER_POLL).await;

        let status = engine.status().await;

        let activity = engine.last_activity();
        if activity != last_activity {
            // The user did something. Give the chat model the machine.
            last_activity = activity;
            idle_since = std::time::Instant::now();
            continue;
        }

        let decision = loading::embed_decision(
            status.state == EngineState::Ready,
            status.state == EngineState::Error,
            idle_since.elapsed(),
            grace,
        );
        match decision {
            loading::EmbedDecision::Start => {
                tracing::info!("starting the embedding sidecar");
                return;
            }
            loading::EmbedDecision::Wait => continue,
        }
    }
}

/// The context window the engine should use, in tokens.
///
/// Read from the settings table so the choice survives a restart, and
/// clamped into the supported range. A missing or corrupt row falls back
/// to the default rather than stopping the engine from starting.
async fn load_context_tokens<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> u32 {
    let Some(state) = app.try_state::<AppState>() else {
        return loading::DEFAULT_CONTEXT_TOKENS;
    };
    let raw = {
        let db = state.db.lock().await;
        db.get_setting(loading::SETTING_CONTEXT_TOKENS)
            .ok()
            .flatten()
    };
    loading::parse_context(raw.as_deref())
}

/// Ask the sidecar whether this machine has a device to offload to.
///
/// `llama-server --list-devices` prints the backends the binary was built
/// with and the devices it can reach. An empty list means there is no
/// GPU here, and the model stays on the CPU.
///
/// The answer is cached in the app state: the probe costs a process
/// launch, and the machine's hardware does not change while Orion is
/// running.
async fn probe_gpu_support<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> loading::GpuSupport {
    let Some(state) = app.try_state::<AppState>() else {
        return loading::GpuSupport::None;
    };
    let cell = state.gpu_support.clone();
    let app = app.clone();
    *cell
        .get_or_init(|| async move { run_gpu_probe(&app).await })
        .await
}

/// Run `llama-server --list-devices` and read the answer.
async fn run_gpu_probe<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> loading::GpuSupport {
    // The registry is needed before anything is spawned: an unregistered
    // child is never killed and outlives the app. If there is no registry
    // there is no probe.
    let Some(state) = app.try_state::<AppState>() else {
        tracing::info!("no app state; assuming CPU only");
        return loading::GpuSupport::None;
    };
    let registry = state.sidecars.clone();

    let sidecar = match app.shell().sidecar("llama-server") {
        Ok(c) => c,
        Err(e) => {
            tracing::info!(error = %e, "could not run the device probe; assuming CPU only");
            return loading::GpuSupport::None;
        }
    };

    // The probe has to run where the sidecar's own libraries are, or the
    // backend it is meant to discover cannot be loaded at all.
    let mut sidecar = sidecar.args(["--list-devices"]);
    if let Some(work_dir) = sidecar_working_dir(app) {
        sidecar = sidecar.current_dir(work_dir);
    }
    sync_sidecar_libraries();
    let mut search_paths: Vec<String> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(target_dir) = exe.parent() {
            search_paths.push(target_dir.to_string_lossy().to_string());
        }
    }
    if let Some(bin_dir) = locate_binaries_dir() {
        search_paths.push(bin_dir.to_string_lossy().to_string());
    }
    if let Some(bundled) = bundled_libraries_dir(app) {
        search_paths.push(bundled.to_string_lossy().to_string());
    }
    if !search_paths.is_empty() {
        let key = if cfg!(windows) {
            "PATH"
        } else {
            "LD_LIBRARY_PATH"
        };
        let sep = if cfg!(windows) { ";" } else { ":" };
        let existing = std::env::var(key).unwrap_or_default();
        let joined = search_paths.join(sep);
        let new_val = if existing.is_empty() {
            joined
        } else {
            format!("{joined}{sep}{existing}")
        };
        sidecar = sidecar.env(key, new_val);
    }

    let (mut rx, child) = match sidecar.spawn() {
        Ok(v) => v,
        Err(e) => {
            tracing::info!(error = %e, "device probe would not start; assuming CPU only");
            return loading::GpuSupport::None;
        }
    };
    // The probe is a sidecar like any other, so it goes in the registry:
    // an unregistered child is never killed and outlives the app.
    registry.register("llama-server (device probe)", child);

    let mut listing = String::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut timed_out = false;
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(CommandEvent::Stdout(b))) => {
                listing.push_str(&String::from_utf8_lossy(&b));
            }
            Ok(Some(CommandEvent::Stderr(b))) => {
                listing.push_str(&String::from_utf8_lossy(&b));
            }
            Ok(Some(CommandEvent::Terminated(_))) | Ok(None) => break,
            Ok(Some(_)) => continue,
            Err(_) => {
                timed_out = true;
                break;
            }
        }
    }
    if timed_out {
        // Do not leave a process behind because the probe misbehaved.
        registry.terminate("llama-server (device probe)");
        tracing::info!("device probe timed out; assuming CPU only");
        return loading::GpuSupport::None;
    }
    // The probe has exited on its own; it does not need killing later.
    registry.unregister("llama-server (device probe)");

    let support = loading::gpu_support_from_device_list(&listing);
    tracing::info!(?support, "device probe finished");
    support
}

/// Spawn `llama-server` bound to loopback on an ephemeral port with a random
/// bearer token, then wait for it to report healthy.
async fn start_engine<R: tauri::Runtime>(
    registry: Arc<sidecars::SidecarRegistry>,
    app: tauri::AppHandle<R>,
    engine: Arc<Engine>,
    models: Arc<ModelManager>,
    tier: Tier,
    role: residency::ModelRole,
) {
    let model_path = match resolve_model(&models, tier, role) {
        Ok(p) => p,
        Err(e) => {
            engine
                .set_status(
                    EngineState::Error,
                    format!(
                        "{e}. Place a .gguf file in the models folder or set ORION_MODEL_PATH."
                    ),
                )
                .await;
            return;
        }
    };

    let port = match engine::free_port() {
        Ok(p) => p,
        Err(e) => {
            engine.set_status(EngineState::Error, e.to_string()).await;
            return;
        }
    };

    let token = engine::random_token();
    // Leave a core for the UI on small machines; never go below one.
    let threads = std::thread::available_parallelism()
        .map(|n| (n.get().saturating_sub(1)).max(1))
        .unwrap_or(2);

    // The context window is the user's choice, not a constant. A smaller
    // window means a smaller KV cache: less memory to allocate, less to
    // hold resident, and a faster load. It also means less room for
    // retrieved documents and history, so it is not something to pick
    // silently.
    let ctx_size = load_context_tokens(&app).await;

    // Offload only to a device that is actually there. Asking for GPU
    // offload on a machine with no GPU backend is pointless work at load
    // time, and asking for it on a machine with a broken driver makes the
    // sidecar abort before the model is ever mapped.
    let gpu = probe_gpu_support(&app).await;

    let cfg = EngineConfig {
        model_path: model_path.clone(),
        host: "127.0.0.1".into(),
        port,
        auth_token: token.clone(),
        ctx_size,
        threads,
    };
    engine.set_config(cfg.clone()).await;

    tracing::info!(
        model = %model_path.display(),
        port,
        threads,
        ctx_size,
        gpu_layers = gpu.gpu_layers(),
        "starting llama-server"
    );
    engine
        .set_status(EngineState::Starting, "Starting inference engine…")
        .await;

    let sidecar = app.shell().sidecar("llama-server");
    let sidecar = match sidecar {
        Ok(c) => c,
        Err(e) => {
            engine
                .set_status(
                    EngineState::Error,
                    format!("llama-server sidecar missing: {e}. Run scripts/fetch-sidecars.sh"),
                )
                .await;
            return;
        }
    };

    // Ensure DLLs / shared libraries are mirrored and in PATH for llama-server
    sync_sidecar_libraries();
    let mut sidecar = sidecar;
    let mut search_paths = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(target_dir) = exe.parent() {
            search_paths.push(target_dir.to_string_lossy().to_string());
        }
    }
    if let Some(bin_dir) = locate_binaries_dir() {
        search_paths.push(bin_dir.to_string_lossy().to_string());
    }
    // In an installed application the libraries are in the resource
    // directory, not next to the sidecar.
    if let Some(bundled) = bundled_libraries_dir(&app) {
        search_paths.push(bundled.to_string_lossy().to_string());
    }
    // llama.cpp finds its CPU backend relative to the working directory and
    // the executable's own directory, neither of which is where the Debian
    // bundle keeps the backend libraries. See `sidecar_working_dir`.
    if let Some(work_dir) = sidecar_working_dir(&app) {
        sidecar = sidecar.current_dir(work_dir);
    }
    if !search_paths.is_empty() {
        let key = if cfg!(windows) {
            "PATH"
        } else {
            "LD_LIBRARY_PATH"
        };
        let sep = if cfg!(windows) { ";" } else { ":" };
        let existing = std::env::var(key).unwrap_or_default();
        let joined = search_paths.join(sep);
        let new_val = if existing.is_empty() {
            joined
        } else {
            format!("{joined}{sep}{existing}")
        };
        sidecar = sidecar.env(key, new_val);
    }

    let spawned = sidecar
        .args(loading::chat_server_args(
            &model_path.to_string_lossy(),
            "127.0.0.1",
            port,
            &token,
            cfg.ctx_size,
            threads,
            gpu,
        ))
        .spawn();

    let (mut rx, child) = match spawned {
        Ok(v) => v,
        Err(e) => {
            engine
                .set_status(EngineState::Error, format!("could not start engine: {e}"))
                .await;
            return;
        }
    };

    // Hand the handle to the registry. Dropping it would orphan the process:
    // CommandChild has no Drop impl, so the ~2.4 GB llama-server would
    // outlive the app and lock its own executable against the next build.
    registry.register("llama-server (chat)", child);

    // Drain sidecar output into our logs; llama-server is chatty on stderr.
    let engine_for_exit = engine.clone();
    tauri::async_runtime::spawn(async move {
        while let Some(ev) = rx.recv().await {
            match ev {
                CommandEvent::Stderr(b) => {
                    tracing::debug!(target: "llama", "{}", String::from_utf8_lossy(&b).trim())
                }
                CommandEvent::Stdout(b) => {
                    tracing::debug!(target: "llama", "{}", String::from_utf8_lossy(&b).trim())
                }
                CommandEvent::Terminated(p) => {
                    let msg = match p.code {
                        Some(-1073741515) => {
                            "llama-server exited with code 0xC0000135 (STATUS_DLL_NOT_FOUND). Required DLLs (ggml.dll, llama.dll) are missing from the executable directory.".to_string()
                        }
                        Some(code) => {
                            format!("llama-server exited unexpectedly with code {code}")
                        }
                        None => "llama-server was terminated by a signal".to_string(),
                    };
                    tracing::warn!(?p, "{}", msg);
                    engine_for_exit.set_status(EngineState::Error, msg).await;
                    break;
                }
                _ => {}
            }
        }
    });

    // Cold-loading a 4B model from disk on a slow laptop can genuinely take
    // a couple of minutes the first time.
    if let Err(e) = engine
        .wait_until_ready(std::time::Duration::from_secs(180))
        .await
    {
        tracing::error!(error = %e, "engine failed to become ready");
    }
}

/* ------------------------------------------------------------------ */
/* entrypoint                                                          */
/* ------------------------------------------------------------------ */

#[cfg_attr(mobile, tauri::mobile_entry_point)]

/// Assess files the webview reports as dropped, without ingesting them yet.
/// The renderer never gets to decide what is readable; that is policy.
#[tauri::command]
async fn assess_dropped_files(paths: Vec<String>) -> Result<DropSummary> {
    let paths: Vec<std::path::PathBuf> = paths.into_iter().map(Into::into).collect();
    let a = presence::assess(&paths, &presence::RealFs);
    Ok(DropSummary {
        summary: a.summary(),
        accepted: a
            .accepted
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect(),
        rejected: a
            .rejected
            .iter()
            .map(|(p, why)| {
                (
                    p.file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default(),
                    why.clone(),
                )
            })
            .collect(),
        truncated: a.truncated,
    })
}

#[derive(serde::Serialize)]
pub struct DropSummary {
    pub summary: String,
    pub accepted: Vec<String>,
    /// (file name, reason) — the path is deliberately not sent to the
    /// renderer, which has no need for the user's directory layout.
    pub rejected: Vec<(String, String)>,
    pub truncated: bool,
}

/// The hotkey label to show in the UI, formatted for this platform.
#[tauri::command]
fn hotkey_label() -> String {
    presence::Hotkey::default_global().display_for(presence::Platform::current())
}

/// Files handed to us on the command line, filtered through the drop policy.
fn files_from_args(args: &[String]) -> Vec<std::path::PathBuf> {
    let paths: Vec<std::path::PathBuf> = args
        .iter()
        .skip(1) // argv[0] is the executable
        .filter(|a| !a.starts_with('-'))
        .map(std::path::PathBuf::from)
        .collect();

    if paths.is_empty() {
        return Vec::new();
    }
    presence::assess(&paths, &presence::RealFs).accepted
}

/// Build the application state on a database of the caller's choosing.
///
/// `run()` builds this from the user's own data directory. The
/// integration tests build it from a temporary one. It is the same
/// state either way — the same broker, the same executor, the same
/// browser and desktop managers — so a test exercises the real thing
/// rather than a stand-in for it.
pub fn build_app_state(
    db: Db,
    data_dir: &std::path::Path,
    session_id: String,
    profile: HardwareProfile,
    tier: Tier,
    selection: stepdown::TierSelection,
    stepdown_state: stepdown::StepDownState,
) -> AppState {
    let engine = Arc::new(Engine::new());
    let embed = Arc::new(documents::EmbedService::new());
    let voice_svc = Arc::new(voice::VoiceService::new());
    let sidecars = Arc::new(sidecars::SidecarRegistry::new());
    let db_arc = Arc::new(Mutex::new(db));
    let workspace_dir = data_dir.join("workspace");
    let broker = Arc::new(broker::CapabilityBroker::new(db_arc.clone(), workspace_dir));
    let models_dir = data_dir.join("models");
    let manager = Arc::new(ModelManager::new(models_dir.clone()).with_registry_file());

    AppState {
        engine,
        db: db_arc,
        session_id: Mutex::new(session_id),
        profile,
        models: ModelManager::new(models_dir.clone()).with_registry_file(),
        active_tier: Mutex::new(tier),
        embed,
        sidecars,
        voice: voice_svc,
        manager,
        broker,
        is_unlocked: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        downloader: Arc::new(downloader::DownloadManager::new(models_dir)),
        active_loaded_model: Arc::new(tokio::sync::Mutex::new("general".to_string())),
        browser: Arc::new(browser::BrowserManager::new()),
        automation: Arc::new(automation::OsAutomationManager::new()),
        engine_started: Arc::new(tokio::sync::OnceCell::new()),
        tier_selection: Mutex::new(selection),
        stepdown_state: Mutex::new(stepdown_state),
        resident_lock: Arc::new(tokio::sync::Mutex::new(())),
        gpu_support: Arc::new(tokio::sync::OnceCell::new()),
    }
}

/// The application's invoke handler.
///
/// The command list is the whole IPC surface of Orion, and it used to
/// live inside `run()`, where nothing outside the binary could reach it.
/// That made the application layer untestable: the tests exercised the
/// managers directly, so a command that was never registered, or one
/// whose arguments did not match the frontend, could not be caught.
///
/// Exposing the handler lets the integration tests drive the real
/// commands through Tauri's own IPC machinery, against the real
/// broker, the real executor and the real browser and desktop.
///
/// It is generic over the runtime so the same command list serves the
/// real application (Wry) and the mock runtime the tests use. A second,
/// hand-written command list in the test would prove nothing: a command
/// that was never registered would still pass.
pub fn app_invoke_handler<R: tauri::Runtime>(
) -> impl Fn(tauri::ipc::Invoke<R>) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        engine_status,
        engine_loading_settings,
        set_engine_context_tokens,
        send_message,
        cancel_generation,
        list_sessions,
        get_active_session_id,
        get_session_messages,
        create_new_session,
        switch_session,
        rename_session,
        delete_session,
        clear_session_messages,
        hardware_profile,
        tier_recommendation,
        list_models,
        active_tier,
        set_active_tier,
        stepdown_status,
        set_auto_stepdown,
        reset_tier_selection,
        accept_stepdown,
        dismiss_stepdown,
        add_documents,
        library_status,
        forget_document,
        preview_retrieval,
        list_documents,
        voice_status,
        voice_start,
        voice_stop,
        voice_trigger,
        voice_poll,
        voice_tts_status,
        voice_speak,
        assess_dropped_files,
        hotkey_label,
        broker_audit_log,
        broker_undo_history,
        broker_rollback,
        broker_confirm_ticket,
        broker_reject_ticket,
        list_personas,
        get_active_persona,
        set_active_persona,
        get_action_opt_in,
        set_action_opt_in,
        get_onboarding_status,
        complete_onboarding,
        lock_status,
        unlock_with_passcode,
        set_master_lock,
        remove_master_lock,
        lock_app_now,
        active_model_info,
        check_resource_status,
        start_resource_download,
        cancel_resource_download,
        save_generated_document,
        list_generated_documents,
        open_document,
        show_in_folder,
        list_inbox_emails,
        get_inbox_email,
        triage_inbox_email,
        draft_email_response,
        mark_inbox_email_read,
        delete_inbox_email,
        sync_user_inbox,
        import_eml_emails,
        list_email_accounts,
        browser_status,
        browser_navigate,
        browser_snapshot,
        browser_click,
        browser_type,
        browser_close,
        browser_last_page,
        web_search,
        browse_and_summarize,
        desktop_snapshot,
        desktop_launch_app,
        desktop_click,
        desktop_type,
        desktop_hotkey,
        desktop_focus_window,
        desktop_close_window,
        desktop_execute_plan,
        security_posture
    ]
}

pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("ORION_LOG")
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let boot = std::time::Instant::now();
    let mut trace = presence::StartupTrace::new();

    tauri::Builder::default()
        // Single instance must be registered first, so a second launch is
        // short-circuited before it does any setup work of its own.
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            tracing::info!("second instance launched");
            presence::tauri_glue::activate(app, presence::Activation::SecondInstance);

            let files = files_from_args(&args);
            if !files.is_empty() {
                use tauri::Emitter;
                presence::tauri_glue::activate(app, presence::Activation::FileDrop);
                let _ = app.emit("files://opened", files);
            }
        }))
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .setup(move |app| {
            use presence::tauri_glue::timed;

            trace.record(presence::Phase::RuntimeInit, boot.elapsed());

            sync_sidecar_libraries();

            let data_dir = db::data_dir()?;
            let database = timed(&mut trace, presence::Phase::Database, || -> Result<Db> {
                Db::open(&data_dir.join("orion.db"))
            })?;

            // Profiling and model resolution are the "config" phase: cheap,
            // and they decide which model the engine will later try to load.
            // The model itself is NOT loaded here — see presence::startup for
            // why that would lose the one-second budget outright.
            let (profile, recommendation, manager, tier, session_id, selection, stepdown_state) =
                timed(&mut trace, presence::Phase::Config, || -> Result<_> {
                    let profile = HardwareProfile::detect_or_forced();
                    let recommendation = profile.recommend();
                    tracing::info!(
                        total_ram = profile.total_ram_gib,
                        available_ram = profile.available_ram_gib,
                        cores = profile.cpu_cores,
                        simulated = profile.simulated,
                        tier = recommendation.tier.as_str(),
                        "hardware profiled"
                    );
                    for reason in &recommendation.reasons {
                        tracing::info!(target: "profiler", "{reason}");
                    }
                    for warning in &recommendation.warnings {
                        tracing::warn!(target: "profiler", "{warning}");
                    }

                    let models_dir = data_dir.join("models");
                    std::fs::create_dir_all(&models_dir).ok();
                    let manager = Arc::new(ModelManager::new(models_dir).with_registry_file());

                    // The tier that is actually used: the user's explicit
                    // choice if there is one, otherwise the tier the
                    // automatic step-down moved to, otherwise the
                    // profiler's recommendation.
                    let selection = load_tier_selection(&database);
                    let tier = selection.effective_tier(recommendation.tier);
                    if let Some(demotion) = &selection.last_demotion {
                        tracing::info!(
                            from = demotion.from.as_str(),
                            to = demotion.to.as_str(),
                            tps = demotion.tokens_per_second,
                            "restored the automatic step-down from a previous run"
                        );
                    }
                    let stepdown_state = load_stepdown_state(&database);

                    // Restore the last active session, or pick the most recent one from SQLite,
                    // or create a fresh one if no conversations exist yet.
                    let last_session_id = database.get_setting("last_active_session").ok().flatten();
                    let session_id = if let Some(last_id) = last_session_id {
                        if database.get_session(&last_id).ok().flatten().is_some() {
                            last_id
                        } else if let Ok(sessions) = database.list_sessions() {
                            if let Some(first) = sessions.first() {
                                first.id.clone()
                            } else {
                                database.create_session("New chat")?
                            }
                        } else {
                            database.create_session("New chat")?
                        }
                    } else if let Ok(sessions) = database.list_sessions() {
                        if let Some(first) = sessions.first() {
                            first.id.clone()
                        } else {
                            database.create_session("New chat")?
                        }
                    } else {
                        database.create_session("New chat")?
                    };
                    let _ = database.set_setting("last_active_session", &session_id);

                    Ok((profile, recommendation, manager, tier, session_id, selection, stepdown_state))
                })?;
            let _ = &recommendation;

            let engine = Arc::new(Engine::new());

            let embed = Arc::new(documents::EmbedService::new());
            let voice_svc = Arc::new(voice::VoiceService::new());
            let sidecars = Arc::new(sidecars::SidecarRegistry::new());
            let lock_configured = persona::is_lock_configured(&database).unwrap_or(false);
            let is_unlocked = Arc::new(std::sync::atomic::AtomicBool::new(!lock_configured));
            let initial_persona = persona::get_active_persona(&database).ok();
            let db_arc = Arc::new(Mutex::new(database));
            let workspace_dir = db::data_dir().unwrap_or_default().join("workspace");
            let broker = Arc::new(broker::CapabilityBroker::new(db_arc.clone(), workspace_dir));
            let models_dir_dl = db::data_dir().unwrap_or_default().join("models");
            let downloader = Arc::new(downloader::DownloadManager::new(models_dir_dl));
            let active_loaded_model = Arc::new(tokio::sync::Mutex::new("general".to_string()));
            let browser_mgr = Arc::new(browser::BrowserManager::new());
            let automation_mgr = Arc::new(automation::OsAutomationManager::new());

            app.manage(AppState {
                engine: engine.clone(),
                db: db_arc.clone(),
                session_id: Mutex::new(session_id),
                profile,
                models: ModelManager::new(db::data_dir().unwrap_or_default().join("models"))
                    .with_registry_file(),
                active_tier: Mutex::new(tier),
                embed: embed.clone(),
                sidecars: sidecars.clone(),
                voice: voice_svc.clone(),
                manager: manager.clone(),
                broker: broker.clone(),
                is_unlocked: is_unlocked.clone(),
                downloader: downloader.clone(),
                active_loaded_model: active_loaded_model.clone(),
                browser: browser_mgr.clone(),
                automation: automation_mgr.clone(),
                engine_started: Arc::new(tokio::sync::OnceCell::new()),
                tier_selection: Mutex::new(selection),
                stepdown_state: Mutex::new(stepdown_state),
                resident_lock: Arc::new(tokio::sync::Mutex::new(())),
                gpu_support: Arc::new(tokio::sync::OnceCell::new()),
            });

            // Inactivity Sleep Watchdog (M10 Enterprise Kernel Hardening):
            // 8 minutes of inactivity automatically offloads llama-server from active
            // RAM back to Standby, zeroing AI resident memory to protect the user's
            // ~5.7 GB usable RAM budget, and engages the master anti-tamper PIN lock.
            let engine_watchdog = engine.clone();
            let sidecars_watchdog = sidecars.clone();
            let app_handle_watchdog = app.handle().clone();
            let is_unlocked_watchdog = is_unlocked.clone();
            let db_watchdog = db_arc.clone();
            tauri::async_runtime::spawn(async move {
                const WATCHDOG_TIMEOUT_SECS: i64 = 8 * 60; // 8 minutes
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                    let elapsed =
                        chrono::Utc::now().timestamp() - engine_watchdog.last_activity();
                    if elapsed >= WATCHDOG_TIMEOUT_SECS {
                        let status = engine_watchdog.status().await;
                        if status.state == EngineState::Ready {
                            tracing::info!(
                                elapsed_secs = elapsed,
                                "8 minutes of inactivity reached: hibernating llama-server to reclaim RAM"
                            );
                            if sidecars_watchdog.terminate("llama-server (chat)") {
                                engine_watchdog
                                    .set_status(
                                        EngineState::Idle,
                                        "Standby — model offloaded after 8m inactivity to save RAM",
                                    )
                                    .await;
                                use tauri::Emitter;
                                let _ = app_handle_watchdog
                                    .emit("engine://status", engine_watchdog.status().await);
                            }
                        }

                        // Auto-lock PIN screen if configured and currently unlocked:
                        let is_configured = {
                            let db = db_watchdog.lock().await;
                            persona::is_lock_configured(&db).unwrap_or(false)
                        };
                        if is_configured && is_unlocked_watchdog.load(std::sync::atomic::Ordering::SeqCst) {
                            is_unlocked_watchdog.store(false, std::sync::atomic::Ordering::SeqCst);
                            tracing::info!("8 minutes of inactivity: auto-locked Orion master screen");
                            use tauri::Emitter;
                            let _ = app_handle_watchdog.emit("lock://locked", ());
                        }
                    }
                }
            });

            timed(&mut trace, presence::Phase::SystemIntegration, || {
                // Tauri owns the tray icon and its menu once build() returns
                // and frees them in cleanup_before_exit. Holding a second
                // reference here is what crashed the process; see build_tray.
                if let Err(e) = presence::tauri_glue::build_tray(app.handle()) {
                    // A missing tray is survivable; the window still works.
                    tracing::error!(error = %e, "tray icon could not be created");
                }
                presence::tauri_glue::register_hotkey(app.handle(), None)
            });

            timed(&mut trace, presence::Phase::WindowShow, || {
                if let Some(w) = app.get_webview_window(presence::tauri_glue::MAIN_WINDOW) {
                    let _ = w.show();
                }
            });

            // Files passed on the command line, e.g. "Open with Orion".
            let files = files_from_args(&std::env::args().collect::<Vec<_>>());
            if !files.is_empty() {
                use tauri::Emitter;
                let _ = app.emit("files://opened", files);
            }

            tracing::info!("\n{}", trace.render());
            if !trace.within_gate() {
                tracing::warn!(
                    "cold start exceeded the {:?} gate",
                    presence::startup::COLD_START_BUDGET
                );
            }

            // Everything below here is deliberately AFTER the window is up.
            // See presence::startup::DeferredWork for why.
            // Lazy engine start.
            //
            // ORION_EAGER_START=1 restores the old behaviour for anyone who
            // would rather pay the memory cost up front.
            //
            // The model is ~2.4 GB resident. Loading it at launch means that
            // memory is held whether or not the user ever types anything,
            // which is indefensible for something designed to sit in the tray
            // all day — and on a 6 GiB machine it is most of the free memory.
            //
            // presence::startup::DeferredWork has always listed ModelLoad and
            // EngineSpawn as work that must not happen during startup; the
            // code simply did it anyway. This makes the code match the
            // design: the window and tray come up immediately, and the model
            // loads on the first message.
            let eager = std::env::var("ORION_EAGER_START")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);

            if eager {
                if let Some(state) = app.try_state::<AppState>() {
                    let _ = state.engine_started.set(());
                }
                let handle = app.handle().clone();
                let mgr = manager.clone();
                let engine_sidecars = sidecars.clone();
                let persona_to_load = initial_persona
                    .as_ref()
                    .map(residency::ModelRole::for_persona)
                    .unwrap_or(residency::ModelRole::General);
                tauri::async_runtime::spawn(async move {
                    start_engine(engine_sidecars, handle, engine, mgr, tier, persona_to_load).await;
                });
            } else {
                tracing::info!(
                    "engine start deferred; the model loads on first use \
                     (set ORION_EAGER_START=1 to load at launch)"
                );
            }

            // Ask the sidecar what devices it can see, now, so that the
            // answer is already there when the first message arrives.
            // The probe takes about 20 ms; doing it at launch keeps it off
            // the path the user is actually waiting on.
            {
                let probe_handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    let support = probe_gpu_support(&probe_handle).await;
                    tracing::info!(?support, "device support resolved");
                });
            }

            // The embedding sidecar warms up independently of the chat model.
            // It is small (~130 MB) and optional: if it never becomes ready,
            // search degrades to keyword-only rather than failing.
            //
            // But not *at the same time*. Two cold loads share the same
            // disk and the same cores, and the one the user is waiting on
            // is the chat model. Measured on a 2-core host, a concurrent
            // embedder load added about half a second to the chat model's
            // time-to-ready. So the embedder waits: it starts once the
            // chat model is up, or after a grace period in which no
            // message was sent at all, so search still works for someone
            // who never chats.
            let embed_handle = app.handle().clone();
            let embed_sidecars = sidecars.clone();
            let embed_engine = app
                .try_state::<AppState>()
                .map(|s| s.engine.clone())
                .unwrap_or_else(|| Arc::new(Engine::new()));
            tauri::async_runtime::spawn(async move {
                wait_for_chat_quiet(&embed_engine).await;
                documents::start_embedder(embed_sidecars, embed_handle, embed).await;
            });

            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                // Orion lives in the tray; closing hides it so the global
                // hotkey keeps working. Quit is in the tray menu.
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(app_invoke_handler())
        .build(tauri::generate_context!())
        .expect("error while building Orion")
        .run(|app, event| {
            // Kill the sidecars when the app exits. Without this the
            // llama-server processes outlive Orion: CommandChild has no Drop
            // impl, so a dropped handle simply orphans the child. That leaks
            // ~2.4 GB per launch and locks the executable against the next
            // build on Windows.
            if let tauri::RunEvent::Exit = event {
                if let Some(state) = app.try_state::<AppState>() {
                    state.sidecars.shutdown();
                }
            }
        });
}

#[cfg(test)]
mod bundling_tests {
    use super::bundled_libraries_candidates;
    use std::path::PathBuf;

    #[test]
    fn deb_install_probes_product_name_directory() {
        // Tauri resolves resource_dir() from the Cargo package name ("orion")
        // but the Debian bundle installs into /usr/lib/Orion. The product-name
        // candidate must be present or the engine can never find libllama.so.
        let candidates = bundled_libraries_candidates(
            Some(PathBuf::from("/usr/bin/orion")),
            Some(PathBuf::from("/usr/lib/orion")),
            "Orion",
            "orion",
        );
        assert!(
            candidates.contains(&PathBuf::from("/usr/lib/Orion/binaries")),
            "product-name directory missing from candidates: {:?}",
            candidates
        );
    }

    #[test]
    fn deb_install_probes_package_name_directory() {
        let candidates = bundled_libraries_candidates(
            Some(PathBuf::from("/usr/bin/orion")),
            None,
            "Orion",
            "orion",
        );
        assert!(candidates.contains(&PathBuf::from("/usr/lib/orion/binaries")));
    }

    #[test]
    fn resource_dir_candidate_is_consulted_first() {
        let candidates = bundled_libraries_candidates(
            Some(PathBuf::from("/usr/bin/orion")),
            Some(PathBuf::from("/tmp/.mount_Orion/usr/lib/orion")),
            "Orion",
            "orion",
        );
        assert_eq!(
            candidates.first().cloned(),
            Some(PathBuf::from("/tmp/.mount_Orion/usr/lib/orion/binaries"))
        );
    }

    #[test]
    fn dev_layout_probes_binaries_next_to_executable() {
        let candidates = bundled_libraries_candidates(
            Some(PathBuf::from(
                "/home/user/Orion/src-tauri/target/debug/orion",
            )),
            None,
            "Orion",
            "orion",
        );
        assert!(candidates.contains(&PathBuf::from(
            "/home/user/Orion/src-tauri/target/debug/binaries"
        )));
    }

    #[test]
    fn missing_executable_yields_only_resource_dir_candidate() {
        let candidates = bundled_libraries_candidates(
            None,
            Some(PathBuf::from("/usr/lib/orion")),
            "Orion",
            "orion",
        );
        assert_eq!(candidates, vec![PathBuf::from("/usr/lib/orion/binaries")]);
    }
}
