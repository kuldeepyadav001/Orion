//! The intent step: working out what the user actually wants.
//!
//! # WHY THIS EXISTS
//!
//! Before Phase 2 the only thing between a sentence and the operating
//! system was a keyword matcher. It fired on the word "calculator"
//! anywhere in the sentence, so "explain how a calculator works" opened
//! Calculator and never asked the question.
//!
//! The intent step replaces that with four layers, each of which can
//! only *stop* an action from happening:
//!
//! ```text
//!   message
//!     ↓
//!   1. VETO      — is this ordinary conversation?   → Chat
//!     ↓
//!   2. GATE      — is this near a command?           → below the floor: Chat
//!     ↓
//!   3. RESOLVE   — the model fills in the slots      → unsure: Chat
//!     ↓
//!   4. CAPABILITY — the allowlist, the known folders → steps | answer | refusal
//!     ↓
//!   5. BROKER    — the broker decides, the executor runs
//! ```
//!
//! The rule that matters: **there is no path from a sentence to the
//! computer that does not go through the broker.** The intent step only
//! decides *what* was asked for. Whether it may happen is the broker's
//! job, and Phase 1 made that answer final.
//!
//! # THREE JOBS, KEPT APART
//!
//! *Should anything happen* is the veto's and the gate's job. *What does
//! the user want* is the model's. *Which concrete thing is that* is the
//! allowlist's, and the mapping layer does it — the model is not asked
//! whether "file manager" is an application or a folder, because that is
//! a fact about Orion's allowlist rather than a matter of opinion. See
//! `capability::correct_target`.

pub mod capability;
pub mod decide;
pub mod exemplars;
pub mod gate;
pub mod resolve;
pub mod veto;

use serde::{Deserialize, Serialize};

/// The capabilities the intent step can recognise.
///
/// These are the *shapes* of a request. They are not permissions: the
/// broker decides whether the request that falls into one of these shapes
/// may run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityKind {
    /// Open an application.
    LaunchApp,
    /// Open a folder in the file manager.
    OpenFolder,
    /// Open a web address.
    BrowseUrl,
    /// Search the web for something, and answer from the results.
    SearchWeb,
    /// Open the browser and search for something.
    SearchInBrowser,
    /// Write some text.
    TypeText,
    /// Close a window or an application.
    CloseWindow,
    /// Bring a window to the front.
    FocusWindow,
    /// Work out a number.
    Calculate,
}

impl CapabilityKind {
    /// Parse a name the model produced.
    ///
    /// The model is told the exact names, and mostly uses them. When it
    /// does not, it uses a near-synonym instead — `open_app` for
    /// `launch_app`, `open_dir` for `open_folder`. Those are not new
    /// capabilities; they are the same capability with a different word
    /// for it, so they are read as the capability they clearly mean.
    ///
    /// A name that is not a near-synonym of any capability is refused.
    /// The set below is closed, and it is a list of *spellings*, not a
    /// matcher over the user's words: it is applied to what the model
    /// wrote in a typed field, after the model has already said what it
    /// wants.
    pub fn parse(name: &str) -> Option<Self> {
        let name = name.trim().to_ascii_lowercase();
        if let Some(kind) = Self::all().iter().copied().find(|k| k.as_str() == name) {
            return Some(kind);
        }
        Self::all().iter().copied().find(|k| {
            SYNONYMS
                .iter()
                .any(|(synonym, target)| *synonym == name && *target == k.as_str())
        })
    }

    /// The stable name used in the model's tool schema and in the
    /// exemplar corpus.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::LaunchApp => "launch_app",
            Self::OpenFolder => "open_folder",
            Self::BrowseUrl => "browse_url",
            Self::SearchWeb => "search_web",
            Self::SearchInBrowser => "search_in_browser",
            Self::TypeText => "type_text",
            Self::CloseWindow => "close_window",
            Self::FocusWindow => "focus_window",
            Self::Calculate => "calculate",
        }
    }

    /// Every capability, in a stable order.
    pub fn all() -> &'static [CapabilityKind] {
        &[
            Self::LaunchApp,
            Self::OpenFolder,
            Self::BrowseUrl,
            Self::SearchWeb,
            Self::SearchInBrowser,
            Self::TypeText,
            Self::CloseWindow,
            Self::FocusWindow,
            Self::Calculate,
        ]
    }
}

/// Alternative spellings the model uses for the same capability.
///
/// This is a closed list of spellings, applied only to the `action`
/// field of the model's own answer. It is not a matcher over the
/// user's sentence, and it cannot cause an action on its own: the
/// confidence floor, the gate and the allowlist all still apply.
const SYNONYMS: &[(&str, &str)] = &[
    ("open_app", "launch_app"),
    ("open_application", "launch_app"),
    ("launch", "launch_app"),
    ("run_app", "launch_app"),
    ("start_app", "launch_app"),
    ("open_dir", "open_folder"),
    ("open_directory", "open_folder"),
    ("open_folders", "open_folder"),
    ("browse", "browse_url"),
    ("open_url", "browse_url"),
    ("navigate", "browse_url"),
    ("visit", "browse_url"),
    ("web_search", "search_web"),
    ("google", "search_web"),
    ("search_in_browser_window", "search_in_browser"),
    ("browser_search", "search_in_browser"),
    ("search_browser", "search_in_browser"),
    ("type", "type_text"),
    ("write_text", "type_text"),
    ("write", "type_text"),
    ("close_app", "close_window"),
    ("close", "close_window"),
    ("quit", "close_window"),
    ("focus", "focus_window"),
    ("bring_to_front", "focus_window"),
    ("switch_to", "focus_window"),
    ("calc", "calculate"),
    ("compute", "calculate"),
    ("do_math", "calculate"),
];

/// A capability the model recognised, with its slots filled in.
#[derive(Debug, Clone, PartialEq)]
pub struct Capability {
    /// What the user wants done.
    pub kind: CapabilityKind,
    /// Which application, window or folder, when the capability needs one.
    pub target: Option<String>,
    /// The text to type, or the thing to search for.
    pub text: Option<String>,
    /// How sure the model was, from 0 to 1.
    pub confidence: f32,
    /// Why the model chose this, for the audit trail.
    pub reason: String,
}

/// What the intent step decided.
#[derive(Debug, Clone, PartialEq)]
pub enum Intent {
    /// Ordinary conversation. Nothing happens on the computer, and the
    /// message goes to the model as a normal turn.
    Chat,
    /// The user asked for something, and the slots were filled in.
    Capability(Capability),
}

/// The confidence below which nothing happens.
///
/// Below this the model is guessing, and a guess is not allowed to touch
/// the computer. The value is deliberately high: it is better to answer a
/// request in chat than to open the wrong window.
pub const CONFIDENCE_FLOOR: f32 = 0.7;

/// The absolute embedding similarity below which nothing happens.
///
/// This is a sanity check, not the decision. The decision is the margin
/// between the command examples and the conversation examples — see
/// `gate::MARGIN_FLOOR`. The absolute score is only low enough to catch a
/// sentence that is nowhere near anything Orion knows about.
pub const SIMILARITY_FLOOR: f32 = 0.45;

/// The local model, used as the intent reader.
///
/// The model is asked to name a capability and fill in its slots, and it
/// answers with a tool call. When the model is not running, the call
/// fails, and the intent step treats the sentence as ordinary
/// conversation.
impl decide::IntentModel for std::sync::Arc<crate::engine::Engine> {
    fn classify<'a>(&'a self, message: &'a str) -> decide::BoxFuture<'a, Option<Capability>> {
        self.as_ref().classify(message)
    }
}

impl decide::IntentModel for crate::engine::Engine {
    fn classify<'a>(&'a self, message: &'a str) -> decide::BoxFuture<'a, Option<Capability>> {
        Box::pin(async move {
            let messages = resolve::messages(message);
            let reply = self
                .chat_tool(messages.clone(), vec![resolve::tool_spec()])
                .await
                .ok()?;
            // The raw model answer, for when the pipeline does something
            // surprising and the reader has to be blamed for it.
            //
            // Off by default: it prints the model's whole answer, and the
            // answer can be a long piece of prose. Set
            // ORION_INTENT_TRACE=1 to see it.
            if std::env::var("ORION_INTENT_TRACE").as_deref() == Ok("1") {
                eprintln!(
                    "intent trace: message={message:?} call={:?} content={:?}",
                    reply.call, reply.content
                );
            }

            // The usual path: the model answered with a tool call.
            //
            // The reason for a failure is kept, because it goes into the
            // repair message.
            let problem: &'static str;

            if let Some(call) = &reply.call {
                match resolve::read_answer_detailed(call) {
                    Ok(Some(capability)) => return Some(capability),
                    // The model said it was unsure. That is an answer, not
                    // a mistake, and it is believed.
                    Ok(None) => return None,
                    Err(reason) => problem = reason,
                }
            } else {
                // A model that does not support tool calling answers with
                // text. It is read only when the text is a structured
                // answer in its own right — prose is never a command.
                match resolve::read_text_answer_detailed(&reply.content) {
                    Ok(Some(capability)) => return Some(capability),
                    Ok(None) => return None,
                    Err(reason) => problem = reason,
                }
            }

            // The answer could not be read. The model is asked once more,
            // and told what was wrong with it.
            //
            // This is a second reading of the *model's own* answer, not a
            // fallback to a keyword matcher. The model knew what the user
            // wanted — it wrote the wrong shape. If the second answer is
            // still unreadable, the message is ordinary conversation.
            let repair = resolve::repair_message(problem);
            let mut retry = messages;
            retry.push(crate::engine::ChatMessage::user(repair));

            let reply = self
                .chat_tool(retry, vec![resolve::tool_spec()])
                .await
                .ok()?;

            if let Some(call) = &reply.call {
                if let Some(capability) = resolve::read_answer(call) {
                    return Some(capability);
                }
            }
            resolve::read_text_answer(&reply.content)
        })
    }
}
