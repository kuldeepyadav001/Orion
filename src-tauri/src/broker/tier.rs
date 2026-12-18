//! Capability permission tiers (M5).
//!
//! Every action in Orion is assigned to a strict capability tier that dictates
//! its execution gate, audit obligations, and user confirmation requirements.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Capability permission levels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum CapabilityTier {
    /// Safe, read-only operations (list directory, read allowlisted file, library status).
    /// Executed automatically without blocking the user.
    T0Read,

    /// Low-risk, fully reversible modifications (write draft note, scratchpad create).
    /// Executed with non-blocking user notification and automatic pre-image undo logging.
    T1Reversible,

    /// High-risk or destructive actions (file delete, overwrite, mass rename).
    /// Requires explicit interactive user confirmation before execution.
    T2Destructive,

    /// Shell execution or outbound network activity (running commands, external APIs).
    /// Strict per-call confirmation ticket with ephemeral single-use lifetime.
    T3System,

    /// Permanently blocked actions (self-config modification, credential theft, system paths).
    /// Invariant: permanently forbidden regardless of user prompts or configurations.
    Blocked,
}

impl CapabilityTier {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::T0Read => "T0",
            Self::T1Reversible => "T1",
            Self::T2Destructive => "T2",
            Self::T3System => "T3",
            Self::Blocked => "BLOCKED",
        }
    }

    /// True if the tier requires explicit user approval before running.
    pub fn requires_confirmation(&self) -> bool {
        matches!(self, Self::T2Destructive | Self::T3System)
    }

    /// True if the tier is permanently forbidden.
    pub fn is_blocked(&self) -> bool {
        matches!(self, Self::Blocked)
    }
}

impl std::fmt::Display for CapabilityTier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

/// The specific action requested by a capability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ActionKind {
    /// Read file content within allowlisted workspace.
    ReadFile { path: PathBuf },
    /// List entries in an allowlisted directory.
    ListDirectory { path: PathBuf },
    /// Query internal RAG library index status.
    LibraryStats,

    /// Create or append a draft/scratchpad document.
    WriteDraft { path: PathBuf, content: String },

    /// Overwrite an existing document in the workspace.
    OverwriteFile { path: PathBuf, content: String },
    /// Move a document to the OS recycle bin/trash.
    DeleteFile { path: PathBuf },
    /// Rename a document within the workspace.
    RenameFile { from: PathBuf, to: PathBuf },

    /// Execute an external executable with strictly separated arguments.
    ExecuteCommand { program: String, args: Vec<String> },
    /// Make an outbound network request.
    NetworkRequest { url: String, method: String },

    /// Modification of Orion's internal config, allowlist, or binary.
    ModifyOrionConfig { target: String },
    /// Access to system credentials (SSH, AWS, GPG, .env).
    AccessCredentials { target: String },
    /// Access to OS system root or system binaries.
    AccessSystemPath { target: String },

    /// Navigate headless sandboxed browser to a URL (M8).
    BrowserNavigate { url: String },
    /// Extract accessibility DOM snapshot or text from active browser page (M8).
    BrowserSnapshot,
    /// Click an element in the browser accessibility tree by ref (M8).
    ///
    /// `label` is the element's accessible name, when the caller knows it.
    /// It exists so the confirmation prompt can say *what* is being
    /// clicked instead of printing an internal reference such as `e12`.
    /// The reference itself stays internal.
    BrowserClick {
        element_ref: String,
        #[serde(default)]
        label: Option<String>,
    },
    /// Type text into an input in the browser accessibility tree (M8).
    BrowserType {
        element_ref: String,
        text: String,
        #[serde(default)]
        label: Option<String>,
    },
    /// Close the headless browser session (M8).
    BrowserClose,

    /// Capture active OS desktop windows and UI accessibility tree (M9).
    DesktopSnapshot,
    /// Launch an OS application or utility (M9).
    DesktopLaunchApp { app_name: String },
    /// Click an element in the OS accessibility tree or desktop coordinates (M9).
    DesktopClick {
        element_ref: String,
        x: Option<i32>,
        y: Option<i32>,
        /// Which mouse button to use: `left`, `right` or `middle`.
        button: Option<String>,
        /// The element's accessible name, when the caller knows it.
        #[serde(default)]
        label: Option<String>,
    },
    /// Type text into an OS UI element or active window (M9).
    DesktopType { text: String },
    /// Send an OS keyboard shortcut or hotkey sequence (M9).
    DesktopHotkey { keys: Vec<String> },
    /// Bring an OS window to the foreground (M9).
    ///
    /// This variant did not exist before Phase 1, so the capability could not
    /// be tiered at all.
    DesktopFocusWindow { target: String },
    /// Close an OS window (M9).
    ///
    /// This variant did not exist before Phase 1, so the capability could not
    /// be tiered at all.
    DesktopCloseWindow { target: String },
    /// Open a folder in the file manager.
    ///
    /// Opening a folder changes nothing and can be undone by closing the
    /// window, so it is a reversible capability rather than a destructive
    /// one. The path is resolved from a fixed list of well-known folders
    /// before it reaches here — a path the user typed is never passed
    /// through.
    DesktopOpenFolder { path: String },
    /// Wait before the next step of a workflow (M9).
    ///
    /// A wait has no effect on the machine, so it is the lowest tier. It
    /// exists in the vocabulary because a plan containing it must still be
    /// describable.
    DesktopWait { ms: u64 },
    /// A multi-step workflow (M9).
    ///
    /// A plan is only as safe as its least safe step, so its tier is the
    /// highest tier among its steps. The confirmation prompt lists every
    /// step, so a destructive step cannot hide behind a harmless one.
    Plan { steps: Vec<CapabilityStep> },
}

/// One step of a capability.
///
/// A capability can act on the desktop or in the browser, so the step
/// vocabulary has to cover both. Phase 1 had desktop steps only, which
/// meant a request like "open the browser and search for X" could not be
/// expressed as one plan — the launch and the navigation were two
/// unrelated things with no shared authorisation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityStep {
    /// Something on the desktop.
    Desktop(DesktopActionStep),
    /// Open a URL in the sandboxed browser.
    BrowserNavigate { url: String },
    /// Read the page the browser is showing.
    BrowserSnapshot,
    /// Press an element in the page the browser is showing.
    BrowserClick {
        element_ref: String,
        #[serde(default)]
        label: Option<String>,
    },
    /// Type into an element in the page the browser is showing.
    BrowserType {
        element_ref: String,
        text: String,
        #[serde(default)]
        label: Option<String>,
    },
    /// Close the browser session.
    BrowserClose,
}

impl CapabilityStep {
    /// The capability this step exercises.
    pub fn to_action_kind(&self) -> ActionKind {
        match self {
            Self::Desktop(step) => step.to_action_kind(),
            Self::BrowserNavigate { url } => ActionKind::BrowserNavigate { url: url.clone() },
            Self::BrowserSnapshot => ActionKind::BrowserSnapshot,
            Self::BrowserClick { element_ref, label } => ActionKind::BrowserClick {
                element_ref: element_ref.clone(),
                label: label.clone(),
            },
            Self::BrowserType {
                element_ref,
                text,
                label,
            } => ActionKind::BrowserType {
                element_ref: element_ref.clone(),
                text: text.clone(),
                label: label.clone(),
            },
            Self::BrowserClose => ActionKind::BrowserClose,
        }
    }

    /// A one-line description for a confirmation prompt.
    pub fn describe(&self) -> String {
        match self {
            Self::Desktop(step) => step.describe(),
            Self::BrowserNavigate { url } => format!("open '{url}' in the browser"),
            Self::BrowserSnapshot => "read the current browser page".to_string(),
            Self::BrowserClick { label, .. } => {
                format!(
                    "click {}",
                    element_name(label, "an element on the browser page")
                )
            }
            Self::BrowserType { text, label, .. } => format!(
                "type '{}' into {}",
                summarise(text),
                element_name(label, "an element on the browser page")
            ),
            Self::BrowserClose => "close the browser session".to_string(),
        }
    }
}

/// How an element is named to a person.
///
/// A reference such as `@d3` or `e12` is an internal handle. Orion's rules
/// say those never reach the user, so a prompt names the element by its
/// accessible label when the caller knows one, and says "an element" when
/// it does not. Either way the reference stays inside Orion.
pub fn element_name(label: &Option<String>, fallback: &str) -> String {
    match label {
        Some(name) if !name.trim().is_empty() => format!("'{}'", name.trim()),
        _ => fallback.to_string(),
    }
}

/// One step of a desktop workflow.
///
/// This type lives here rather than in `automation` so that the broker can
/// describe a plan without depending on the module that executes it. The
/// serde representation is unchanged from where it used to live, so the
/// frontend contract is unaffected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum DesktopActionStep {
    /// Launch an application.
    Launch { app: String },
    /// Bring a window to the foreground.
    Focus { target: String },
    /// Type text into the focused control.
    Type { text: String },
    /// Send a keyboard shortcut.
    Hotkey { keys: Vec<String> },
    /// Click an element or a coordinate.
    Click {
        element_ref: Option<String>,
        x: Option<i32>,
        y: Option<i32>,
        /// The element's accessible name, when the caller knows it.
        #[serde(default)]
        label: Option<String>,
    },
    /// Wait a fixed number of milliseconds.
    Wait { ms: u64 },
    /// Close a window.
    Close { target: String },
    /// Open a folder in the file manager.
    OpenFolder { path: String },
}

impl DesktopActionStep {
    /// The capability this step exercises.
    ///
    /// A step is tiered on its own, so the plan's tier is the maximum over
    /// its steps rather than a blanket judgement about the whole workflow.
    pub fn to_action_kind(&self) -> ActionKind {
        match self {
            Self::Launch { app } => ActionKind::DesktopLaunchApp {
                app_name: app.clone(),
            },
            Self::Focus { target } => ActionKind::DesktopFocusWindow {
                target: target.clone(),
            },
            Self::Type { text } => ActionKind::DesktopType { text: text.clone() },
            Self::Hotkey { keys } => ActionKind::DesktopHotkey { keys: keys.clone() },
            Self::Click {
                element_ref,
                x,
                y,
                label,
            } => ActionKind::DesktopClick {
                element_ref: element_ref.clone().unwrap_or_default(),
                x: *x,
                y: *y,
                button: None,
                label: label.clone(),
            },
            Self::Wait { ms } => ActionKind::DesktopWait { ms: *ms },
            Self::Close { target } => ActionKind::DesktopCloseWindow {
                target: target.clone(),
            },
            Self::OpenFolder { path } => ActionKind::DesktopOpenFolder { path: path.clone() },
        }
    }

    /// A one-line description for a confirmation prompt.
    pub fn describe(&self) -> String {
        match self {
            Self::Launch { app } => format!("open {app}"),
            Self::Focus { target } => format!("bring '{target}' to the front"),
            Self::Type { text } => format!("type '{}'", summarise(text)),
            Self::Hotkey { keys } => format!("press {}", keys.join("+")),
            Self::Click { label, .. } => {
                format!("click {}", element_name(label, "a desktop element"))
            }
            Self::Wait { ms } => format!("wait {ms}ms"),
            Self::Close { target } => format!("close '{target}'"),
            Self::OpenFolder { path } => format!("open the folder '{path}'"),
        }
    }
}

/// Shorten a long value for a prompt.
fn summarise(value: &str) -> String {
    const LIMIT: usize = 40;
    if value.chars().count() <= LIMIT {
        return value.to_string();
    }
    let head: String = value.chars().take(LIMIT).collect();
    format!("{head}…")
}

impl ActionKind {
    /// Returns the target identifier (path, URL, or resource name) for auditing.
    pub fn target_summary(&self) -> String {
        match self {
            Self::ReadFile { path }
            | Self::ListDirectory { path }
            | Self::WriteDraft { path, .. }
            | Self::OverwriteFile { path, .. }
            | Self::DeleteFile { path } => path.to_string_lossy().to_string(),
            Self::RenameFile { from, to } => {
                format!("{} -> {}", from.display(), to.display())
            }
            Self::LibraryStats => "library".to_string(),
            Self::ExecuteCommand { program, args } => {
                format!("{} {}", program, args.join(" "))
            }
            Self::NetworkRequest { url, method } => format!("{method} {url}"),
            Self::ModifyOrionConfig { target }
            | Self::AccessCredentials { target }
            | Self::AccessSystemPath { target } => target.clone(),
            Self::BrowserNavigate { url } => format!("navigate: {url}"),
            Self::BrowserSnapshot => "browser_snapshot".to_string(),
            Self::BrowserClick { element_ref, .. } => format!("click: {element_ref}"),
            Self::BrowserType {
                element_ref, text, ..
            } => {
                format!("type: {element_ref} ('{text}')")
            }
            Self::BrowserClose => "browser_close".to_string(),
            Self::DesktopSnapshot => "desktop_snapshot".to_string(),
            Self::DesktopLaunchApp { app_name } => format!("launch: {app_name}"),
            Self::DesktopClick {
                element_ref,
                x,
                y,
                button,
                ..
            } => {
                let which = button.as_deref().unwrap_or("left");
                if let (Some(cx), Some(cy)) = (x, y) {
                    format!("click {which}: {element_ref} at ({cx}, {cy})")
                } else {
                    format!("click {which}: {element_ref}")
                }
            }
            Self::DesktopType { text } => format!("type: '{}'", summarise(text)),
            Self::DesktopHotkey { keys } => format!("hotkey: {}", keys.join("+")),
            Self::DesktopFocusWindow { target } => format!("focus: {target}"),
            Self::DesktopCloseWindow { target } => format!("close: {target}"),
            Self::DesktopOpenFolder { path } => format!("folder: {path}"),
            Self::DesktopWait { ms } => format!("wait: {ms}ms"),
            Self::Plan { steps } => {
                let described: Vec<String> = steps.iter().map(|s| s.describe()).collect();
                format!("plan: {}", described.join(", "))
            }
        }
    }

    /// Default baseline tier classification.
    ///
    /// The desktop tiers were corrected in Phase 1. Before that:
    ///
    /// * `DesktopLaunchApp` was T2 ("destructive"). On Linux it was really
    ///   `ExecuteCommand` — the launcher handed the user's words to
    ///   `Command::new(program).args(args)`. Now that the launcher is an
    ///   allowlist, launching an allowlisted application is T1: it is
    ///   reversible, because you can close it again.
    /// * `DesktopFocusWindow` and `DesktopCloseWindow` had no variants at
    ///   all, so they could not be tiered and could not be authorised.
    /// * `BrowserNavigate` was T2 and `BrowserSnapshot` was T0, but both
    ///   make an outbound network request, which is what T3 is for.
    pub fn default_tier(&self) -> CapabilityTier {
        match self {
            Self::ReadFile { .. }
            | Self::ListDirectory { .. }
            | Self::LibraryStats
            | Self::BrowserClose
            | Self::DesktopSnapshot
            | Self::DesktopWait { .. } => CapabilityTier::T0Read,
            Self::WriteDraft { .. }
            | Self::DesktopLaunchApp { .. }
            | Self::DesktopFocusWindow { .. } => CapabilityTier::T1Reversible,
            Self::OverwriteFile { .. }
            | Self::DeleteFile { .. }
            | Self::RenameFile { .. }
            | Self::BrowserClick { .. }
            | Self::BrowserType { .. }
            | Self::DesktopClick { .. }
            | Self::DesktopType { .. }
            | Self::DesktopHotkey { .. }
            | Self::DesktopCloseWindow { .. } => CapabilityTier::T2Destructive,
            // Opening a folder changes nothing that cannot be undone by
            // closing the window, so it sits with the reversible actions.
            Self::DesktopOpenFolder { .. } => CapabilityTier::T1Reversible,
            Self::ExecuteCommand { .. }
            | Self::NetworkRequest { .. }
            | Self::BrowserNavigate { .. }
            | Self::BrowserSnapshot => CapabilityTier::T3System,
            // A plan is exactly as dangerous as its worst step.
            Self::Plan { steps } => steps
                .iter()
                .map(|s| s.to_action_kind().default_tier())
                .max()
                .unwrap_or(CapabilityTier::T0Read),
            Self::ModifyOrionConfig { .. }
            | Self::AccessCredentials { .. }
            | Self::AccessSystemPath { .. } => CapabilityTier::Blocked,
        }
    }

    /// Returns human-readable description for confirmation dialogs.
    pub fn confirmation_prompt(&self) -> String {
        match self {
            Self::DeleteFile { path } => {
                format!("Permanently move '{}' to trash?", path.display())
            }
            Self::OverwriteFile { path, .. } => {
                format!("Overwrite existing file '{}'?", path.display())
            }
            Self::RenameFile { from, to } => {
                format!("Rename '{}' to '{}'?", from.display(), to.display())
            }
            Self::ExecuteCommand { program, args } => {
                format!(
                    "Run external process '{}' with arguments {:?}?",
                    program, args
                )
            }
            Self::NetworkRequest { url, method } => {
                format!("Send outbound {method} request to '{url}'?")
            }
            Self::BrowserNavigate { url } => {
                format!("Allow sandboxed browser to navigate to '{url}'?")
            }
            Self::BrowserClick { label, .. } => {
                format!(
                    "Allow the browser to click {}?",
                    element_name(label, "an element on the page")
                )
            }
            Self::BrowserType { text, label, .. } => {
                format!(
                    "Allow the browser to type '{}' into {}?",
                    summarise(text),
                    element_name(label, "an element on the page")
                )
            }
            Self::DesktopLaunchApp { app_name } => {
                format!("Allow launching application '{app_name}' on desktop?")
            }
            Self::DesktopClick { button, label, .. } => {
                let which = button.as_deref().unwrap_or("left");
                format!(
                    "Allow a {which} mouse click on {}?",
                    element_name(label, "a desktop element")
                )
            }
            Self::DesktopType { .. } => {
                "Allow entering text into the active desktop window?".to_string()
            }
            Self::DesktopHotkey { keys } => {
                format!(
                    "Allow sending hotkey [{}] to the active desktop window?",
                    keys.join("+")
                )
            }
            Self::DesktopFocusWindow { target } => {
                format!("Allow bringing window '{target}' to the foreground?")
            }
            Self::DesktopCloseWindow { target } => {
                format!("Allow closing window '{target}'? Unsaved work may be lost.")
            }
            Self::DesktopOpenFolder { path } => {
                format!("Allow opening the folder '{path}'?")
            }
            Self::DesktopWait { ms } => {
                format!("Wait {ms} milliseconds before the next step?")
            }
            Self::Plan { steps } => {
                // Every step is named. A destructive step inside a workflow
                // must not be able to hide behind a harmless one.
                let described: Vec<String> = steps.iter().map(|s| s.describe()).collect();
                format!("Allow this workflow?\n\n- {}", described.join("\n- "))
            }
            _ => format!("Authorize action on '{}'?", self.target_summary()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_tier_confirmations() {
        assert!(!CapabilityTier::T0Read.requires_confirmation());
        assert!(!CapabilityTier::T1Reversible.requires_confirmation());
        assert!(CapabilityTier::T2Destructive.requires_confirmation());
        assert!(CapabilityTier::T3System.requires_confirmation());
        assert!(CapabilityTier::Blocked.is_blocked());
    }

    #[test]
    fn classifies_actions_accurately() {
        let read = ActionKind::ReadFile {
            path: PathBuf::from("/workspace/notes.md"),
        };
        assert_eq!(read.default_tier(), CapabilityTier::T0Read);

        let draft = ActionKind::WriteDraft {
            path: PathBuf::from("/workspace/draft.md"),
            content: "hello".into(),
        };
        assert_eq!(draft.default_tier(), CapabilityTier::T1Reversible);

        let delete = ActionKind::DeleteFile {
            path: PathBuf::from("/workspace/report.pdf"),
        };
        assert_eq!(delete.default_tier(), CapabilityTier::T2Destructive);

        let exec = ActionKind::ExecuteCommand {
            program: "curl".into(),
            args: vec!["https://example.com".into()],
        };
        assert_eq!(exec.default_tier(), CapabilityTier::T3System);

        let creds = ActionKind::AccessCredentials {
            target: "~/.ssh/id_rsa".into(),
        };
        assert_eq!(creds.default_tier(), CapabilityTier::Blocked);
    }
}
