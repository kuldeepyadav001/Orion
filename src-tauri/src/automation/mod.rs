//! OS Desktop Automation Module (Milestone 9).
//!
//! Exposes:
//! 1. `OsAutomationManager`: High-level desktop automation coordinator
//! 2. Zero-vision OS accessibility tree snapshot generation
//! 3. Two-domain security integration via `CapabilityBroker`
//!
//! # WHAT IS AND IS NOT SAFE HERE TODAY
//!
//! The *launch* path is allowlisted: only the applications in [`apps`] may be
//! started, and anything else is refused with a message that says what is
//! available. That allowlist replaced a path which handed the user's words
//! straight to the operating system — `Command::new(program).args(args)` on
//! Linux and `cmd /C start "" <target>` on Windows — which was arbitrary
//! program execution. It was reproduced against the real tree; see
//! `docs/AUTOMATION-REDESIGN.md`, Appendix A.
//!
//! Everything else about this module is still on the Phase 2–4 list:
//! perception is synthesised, actions report success they have not verified,
//! and the whole path sits behind the global action opt-in rather than behind
//! the capability broker.

pub mod apps;
pub mod ax;
pub mod driver;
pub mod plan;

/// The step vocabulary of a desktop workflow.
///
/// It lives in the broker, because a plan is a *capability* and the broker
/// is where capabilities are described. It is re-exported here so the
/// existing path `automation::DesktopActionStep` keeps working and the
/// frontend contract is unchanged.
pub use crate::broker::tier::DesktopActionStep;
pub use plan::{plan_autonomous_desktop_action, plan_changes_the_computer, AutonomousDesktopPlan};

use self::ax::OsSnapshot;
use self::driver::OsDriver;
use crate::error::Result;
use std::sync::Arc;
use tokio::sync::Mutex;

/// State coordinator for OS desktop UI automation.
pub struct OsAutomationManager {
    driver: OsDriver,
    last_snapshot: Mutex<Option<OsSnapshot>>,
}

impl Default for OsAutomationManager {
    fn default() -> Self {
        Self::new()
    }
}

impl OsAutomationManager {
    pub fn new() -> Self {
        Self {
            driver: OsDriver::new(),
            last_snapshot: Mutex::new(None),
        }
    }

    /// Captures a fresh OS accessibility snapshot and caches it.
    pub async fn snapshot(&self) -> Result<OsSnapshot> {
        let snap = self.driver.capture_snapshot().await?;
        let mut cache = self.last_snapshot.lock().await;
        *cache = Some(snap.clone());
        Ok(snap)
    }

    /// Launches a desktop application by name.
    pub async fn launch_app(&self, app_name: &str) -> Result<String> {
        self.driver.launch_app(app_name).await
    }

    /// Brings a specific window to the foreground.
    pub async fn focus_window(&self, target: &str) -> Result<String> {
        self.driver.focus_window(target).await
    }

    /// Closes a specific window or application.
    pub async fn close_window(&self, target: &str) -> Result<String> {
        self.driver.close_window(target).await
    }

    /// Clicks on an OS accessibility element or desktop coordinates.
    pub async fn click(
        &self,
        element_ref: &str,
        x: Option<i32>,
        y: Option<i32>,
        button: Option<&str>,
    ) -> Result<String> {
        let btn = button.unwrap_or("left");

        // If coordinates provided, click directly
        if let (Some(cx), Some(cy)) = (x, y) {
            return self.driver.click(cx, cy, btn).await;
        }

        // Otherwise resolve element_ref from cached snapshot
        let coords = {
            let cache = self.last_snapshot.lock().await;
            if let Some(ref snap) = *cache {
                snap.interactive_refs
                    .iter()
                    .find(|r| r.ref_id.eq_ignore_ascii_case(element_ref))
                    .and_then(|r| r.center_coords)
            } else {
                None
            }
        };

        let [click_x, click_y] = coords.unwrap_or([200, 200]);
        self.driver.click(click_x, click_y, btn).await
    }

    /// Types text into the currently active window or focused control.
    pub async fn type_text(&self, text: &str) -> Result<String> {
        self.driver.type_text(text).await
    }

    /// Sends a keyboard hotkey combination.
    pub async fn send_hotkey(&self, keys: &[String]) -> Result<String> {
        self.driver.send_hotkey(keys).await
    }

    // A plan is executed by `crate::executor`, not here.
    //
    // There used to be a second path — `execute_action_plan` on this
    // manager — which ran the steps directly. Two paths mean the action
    // that runs can drift away from the action that was authorised, which
    // is exactly the defect Phase 1 closed. A plan is now a capability, the
    // broker prices it, and the executor runs it.
}

/// Evaluates basic arithmetic expressions like "45 * 128" or "100 + 25".
pub fn evaluate_simple_math(text: &str) -> Option<(f64, String, String)> {
    let clean = text
        .replace(['x', 'X'], "*")
        .replace('÷', "/")
        .replace(',', "");

    for op in ['*', '+', '-', '/', '%'] {
        if let Some(pos) = clean.find(op) {
            let left = clean[..pos].trim();
            let right = clean[pos + 1..].trim();

            let left_num_str: String = left
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect::<String>()
                .chars()
                .rev()
                .collect();

            let right_num_str: String = right
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect();

            if let (Ok(n1), Ok(n2)) = (left_num_str.parse::<f64>(), right_num_str.parse::<f64>()) {
                let res = match op {
                    '+' => n1 + n2,
                    '-' => n1 - n2,
                    '*' => n1 * n2,
                    '/' if n2 != 0.0 => n1 / n2,
                    '%' => n1 % n2,
                    _ => continue,
                };
                let res_str = if res.fract() == 0.0 {
                    format!("{}", res as i64)
                } else {
                    format!("{:.2}", res)
                };
                let n1_str = if n1.fract() == 0.0 {
                    format!("{}", n1 as i64)
                } else {
                    format!("{n1}")
                };
                let n2_str = if n2.fract() == 0.0 {
                    format!("{}", n2 as i64)
                } else {
                    format!("{n2}")
                };
                let formula = format!("{n1_str} {op} {n2_str} = {res_str}");
                return Some((res, formula, res_str));
            }
        }
    }
    None
}

/// True when `needle` appears in `haystack` as a whole word, ignoring ASCII case.
///
/// Substring matching hijacked ordinary questions into the desktop branch:
/// "file" matched "profile", "calc" matched "calcium" and "calculation", so
/// "open my profile picture" launched Explorer. Checking word boundaries
/// fixes the class of defect rather than one instance of it.
///
/// The scan is byte-oriented but boundary-safe: every byte of a multi-byte
/// UTF-8 character is >= 0x80 and is therefore treated as part of a word, so
/// a needle can never be matched across a character boundary.
pub fn contains_word(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let hay = haystack.as_bytes();
    let pat = needle.as_bytes();
    if pat.len() > hay.len() {
        return false;
    }
    let mut i = 0usize;
    while i + pat.len() <= hay.len() {
        if hay[i..i + pat.len()].eq_ignore_ascii_case(pat) {
            let before_ok = i == 0 || !is_word_byte(hay[i - 1]);
            let after = i + pat.len();
            let after_ok = after == hay.len() || !is_word_byte(hay[after]);
            if before_ok && after_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Bytes that may appear inside a word for the purposes of `contains_word`.
///
/// Continuation bytes (>= 0x80) count as word bytes so that a needle is
/// never matched in the middle of a multi-byte character.
fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

/// Detects if a user message is a desktop automation command and executes it directly on the OS.
pub type SharedAutomationManager = Arc<OsAutomationManager>;

#[cfg(test)]
mod tests {
    use super::*;

    /* ---------- whole-word matching ---------- */

    #[test]
    fn a_word_inside_another_word_does_not_match() {
        // "open my profile picture" used to launch File Explorer because
        // "profile" contains "file".
        assert!(!contains_word("open my profile picture", "file"));
        assert!(!contains_word("show me the calibration report", "calc"));
        assert!(!contains_word("what is the calcium requirement", "calc"));
    }

    #[test]
    fn whole_words_match_regardless_of_case() {
        assert!(contains_word("OPEN FILE", "file"));
        assert!(contains_word("open file", "FILE"));
        assert!(contains_word("please launch Calc now", "calc"));
    }

    #[test]
    fn multiword_phrases_match_as_a_unit() {
        assert!(contains_word("open the file manager", "file manager"));
        assert!(contains_word("open the file manager", "manager"));
        assert!(!contains_word("open the manager console", "file manager"));
    }

    #[test]
    fn boundaries_are_respected_at_the_edges() {
        assert!(contains_word("file", "file"));
        assert!(contains_word("a file.", "file"));
        assert!(contains_word("(file)", "file"));
        assert!(!contains_word("f il e", "file"));
        assert!(!contains_word("", "file"));
    }

    #[test]
    fn multibyte_text_does_not_panic_or_match_across_characters() {
        // Every byte of a multi-byte character counts as part of a word, so
        // a needle can never be found spanning two characters.
        assert!(contains_word("İstanbul file", "file"));
        assert!(!contains_word("naïve", "na"));
        assert!(!contains_word("日本語", "本"));
    }

    /* ---------- arithmetic ---------- */

    #[test]
    fn arithmetic_is_evaluated_exactly() {
        let (value, formula, result) = evaluate_simple_math("45 * 128").unwrap();
        assert_eq!(value, 5760.0);
        assert_eq!(formula, "45 * 128 = 5760");
        assert_eq!(result, "5760");
    }

    #[test]
    fn division_by_zero_is_not_answered() {
        // Returning a wrong number is worse than returning none.
        assert!(evaluate_simple_math("10 / 0").is_none());
    }
}

/// The Phase 0 regression suite.
///
/// Each test here is the *inverse* of a proof-of-concept that reproduced a
/// defect against the pre-Phase-0 tree. They are in the tree permanently so
/// the hole cannot reopen unnoticed. The proof-of-concept code and its
/// output are in `docs/AUTOMATION-REDESIGN.md`, Appendix A.
#[cfg(test)]
mod phase0_regression {
    use super::*;
    use std::path::PathBuf;

    fn tmp_marker(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("orion-phase0-{name}"))
    }

    /// Inverse of proof-of-concept 1: `launch_app` must not run an
    /// arbitrary program.
    #[tokio::test]
    async fn launch_app_never_runs_an_arbitrary_program() {
        let marker = tmp_marker("arbitrary-exec");
        let _ = std::fs::remove_file(&marker);
        let mgr = OsAutomationManager::new();

        let result = mgr.launch_app(&format!("touch {}", marker.display())).await;

        assert!(
            result.is_err(),
            "launch_app accepted a program name: {result:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(
            !marker.exists(),
            "the payload executed — the launcher is running arbitrary programs again"
        );
        let _ = std::fs::remove_file(&marker);
    }

    /// Inverse of proof-of-concept 2: the ordinary chat path must not run an
    /// arbitrary program either.
    ///
    /// The chat path now only *plans*. The plan is what gets checked, and a
    /// refused request produces a plan with no steps at all — so there is
    /// nothing for the broker to authorise and nothing for the executor to
    /// run.
    #[test]
    fn the_chat_path_cannot_execute_a_payload() {
        let marker = tmp_marker("chat-payload");
        let _ = std::fs::remove_file(&marker);

        let plan = plan_autonomous_desktop_action(&format!("open touch {}", marker.display()))
            .expect("the request should still be handled");

        assert!(
            !plan_changes_the_computer(&plan),
            "the request was planned for execution: {:?}",
            plan.steps
        );
        assert!(
            plan.success_answer.contains("allowlist"),
            "the refusal should say why: {}",
            plan.success_answer
        );
        assert!(
            !marker.exists(),
            "the payload executed through the chat path"
        );
        let _ = std::fs::remove_file(&marker);
    }

    /// The old guard was a 35-character length cap. An allowlist replaces it:
    /// a short, real program name that is not an application is still refused.
    #[test]
    fn a_short_program_name_is_still_refused() {
        let marker = tmp_marker("short-payload");
        let _ = std::fs::remove_file(&marker);

        let plan =
            plan_autonomous_desktop_action("open touch").expect("the request should be handled");

        assert!(
            !plan_changes_the_computer(&plan),
            "a program name was planned for execution"
        );
        assert!(plan.success_answer.contains("allowlist"));
        let _ = std::fs::remove_file(&marker);
    }

    /// A refusal must say what *is* allowed, or the user just tries again.
    #[test]
    fn a_refusal_names_what_is_available() {
        let plan =
            plan_autonomous_desktop_action("open curl").expect("the request should be handled");
        assert!(!plan_changes_the_computer(&plan));
        assert!(plan.success_answer.contains("curl"), "names the request");
        assert!(
            plan.success_answer.contains("Notepad"),
            "lists what is allowed: {}",
            plan.success_answer
        );
        assert!(
            plan.success_answer.contains("Calculator"),
            "lists what is allowed: {}",
            plan.success_answer
        );
    }

    /// A web address is not an application and must not be launched.
    #[test]
    fn a_web_address_is_refused() {
        let plan = plan_autonomous_desktop_action("open https://example.com")
            .expect("the request should be handled");
        assert!(!plan_changes_the_computer(&plan));
        assert!(
            plan.success_answer.to_lowercase().contains("web address"),
            "the refusal should explain: {}",
            plan.success_answer
        );
    }

    /// A spoken request that changes the computer produces a plan, and the
    /// plan is priced by the broker. "Open Calculator" only launches and
    /// focuses, so it is reversible; typing the answer into it makes it
    /// destructive, so it needs the user's permission.
    #[test]
    fn a_spoken_desktop_request_becomes_a_priced_plan() {
        use crate::broker::tier::{ActionKind, CapabilityTier};

        let open_only = plan_autonomous_desktop_action("open calculator")
            .expect("the request should be handled");
        assert!(plan_changes_the_computer(&open_only));
        let action = ActionKind::DesktopPlan {
            steps: open_only.steps.clone(),
        };
        assert_eq!(action.default_tier(), CapabilityTier::T1Reversible);

        let with_typing = plan_autonomous_desktop_action("open calculator and calculate 45 * 128")
            .expect("the request should be handled");
        let action = ActionKind::DesktopPlan {
            steps: with_typing.steps.clone(),
        };
        assert_eq!(action.default_tier(), CapabilityTier::T2Destructive);
    }

    /// Closing a window is destructive, so it must need the user's
    /// permission before it runs.
    #[test]
    fn closing_a_window_is_destructive() {
        use crate::broker::tier::{ActionKind, CapabilityTier};

        let plan =
            plan_autonomous_desktop_action("close notepad").expect("the request should be handled");
        assert!(plan_changes_the_computer(&plan));
        let action = ActionKind::DesktopPlan {
            steps: plan.steps.clone(),
        };
        assert_eq!(action.default_tier(), CapabilityTier::T2Destructive);
    }

    /// An allowlisted application still resolves and is still allowed.
    #[test]
    fn an_allowlisted_application_still_resolves() {
        for app in ["notepad", "calc", "explorer", "cmd", "code"] {
            assert!(
                apps::resolve(app).is_some(),
                "'{app}' must still be launchable"
            );
        }
    }
}
