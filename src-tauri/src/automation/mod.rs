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

    /// Executes a sequence of desktop automation steps.
    pub async fn execute_action_plan(&self, steps: Vec<DesktopActionStep>) -> Result<Vec<String>> {
        let mut results = Vec::new();
        for step in steps {
            match step {
                DesktopActionStep::Launch { app } => {
                    results.push(self.launch_app(&app).await?);
                }
                DesktopActionStep::Focus { target } => {
                    results.push(self.focus_window(&target).await?);
                }
                DesktopActionStep::Type { text } => {
                    results.push(self.type_text(&text).await?);
                }
                DesktopActionStep::Hotkey { keys } => {
                    results.push(self.send_hotkey(&keys).await?);
                }
                DesktopActionStep::Click { element_ref, x, y } => {
                    results.push(
                        self.click(element_ref.as_deref().unwrap_or("@d1"), x, y, None)
                            .await?,
                    );
                }
                DesktopActionStep::Wait { ms } => {
                    tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                    results.push(format!("Waited {ms}ms"));
                }
                DesktopActionStep::Close { target } => {
                    results.push(self.close_window(&target).await?);
                }
            }
        }
        Ok(results)
    }
}

/// A single step in an automated multi-step desktop workflow.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type")]
pub enum DesktopActionStep {
    Launch {
        app: String,
    },
    Focus {
        target: String,
    },
    Type {
        text: String,
    },
    Hotkey {
        keys: Vec<String>,
    },
    Click {
        element_ref: Option<String>,
        x: Option<i32>,
        y: Option<i32>,
    },
    Wait {
        ms: u64,
    },
    Close {
        target: String,
    },
}

/// Result of an autonomous desktop action executed directly on the OS.
#[derive(Debug, Clone)]
pub struct AutonomousDesktopResult {
    pub executed: bool,
    pub action_type: String,
    pub description: String,
    pub direct_answer: String,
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
/// Launch an allowlisted application, turning a failure into an honest result.
///
/// The old code wrote `let _ = manager.launch_app(...)`, which threw the
/// error away and then reported "Successfully launched ..." regardless of
/// what had happened. A refusal and a failure are different things: a
/// refusal means Orion will not do it, a failure means Orion tried and could
/// not. The result says which one it was.
async fn launch_or_report(
    manager: &OsAutomationManager,
    app: &str,
    label: &str,
) -> std::result::Result<(), AutonomousDesktopResult> {
    match manager.launch_app(app).await {
        Ok(_) => Ok(()),
        Err(e) => Err(AutonomousDesktopResult {
            executed: false,
            action_type: "launch".into(),
            description: format!("Could not launch {label}: {e}"),
            direct_answer: format!("I tried to open **{label}** but could not: {e}"),
        }),
    }
}

pub async fn detect_and_execute_desktop_action(
    message: &str,
    manager: &OsAutomationManager,
) -> Option<AutonomousDesktopResult> {
    // 1. Strip any prompt wrapper if injected
    let clean_message = if let Some(pos) = message.find("User Request:") {
        message[pos + "User Request:".len()..].trim()
    } else {
        message.trim()
    };
    let lower = clean_message.to_ascii_lowercase();

    // 2. Calculator & Math
    //    Whole-word matching: "calcium" and "calculation" are not requests
    //    for a calculator.
    if contains_word(&lower, "calculator")
        || contains_word(&lower, "calc")
        || lower.starts_with("calculate ")
    {
        let math_eval = evaluate_simple_math(clean_message);
        if let Err(failure) = launch_or_report(manager, "calc", "Calculator").await {
            return Some(failure);
        }
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let _ = manager.focus_window("Calculator").await;

        if let Some((_, formula, res_str)) = math_eval {
            let send_text = format!("{}=", formula.split('=').next().unwrap_or("").trim());
            let _ = manager.type_text(&send_text).await;
            return Some(AutonomousDesktopResult {
                executed: true,
                action_type: "calculator".into(),
                description: format!("Launched Calculator on your desktop and computed {formula}."),
                direct_answer: format!(
                    "I have opened **Calculator** on your screen and executed the calculation:\n\n**Calculation:** `{formula}`\n\n**Result:** `{res_str}`"
                ),
            });
        }

        return Some(AutonomousDesktopResult {
            executed: true,
            action_type: "calculator".into(),
            description: "Launched Calculator on your desktop.".into(),
            direct_answer:
                "I have opened **Calculator** on your screen ready for your calculations.".into(),
        });
    }

    // 3. Notepad & Notes
    if (contains_word(&lower, "notepad") || contains_word(&lower, "notes"))
        && (lower.contains("open")
            || lower.contains("launch")
            || lower.contains("write")
            || lower.contains("paste"))
    {
        if let Err(failure) = launch_or_report(manager, "notepad", "Notepad").await {
            return Some(failure);
        }
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        let _ = manager.focus_window("Notepad").await;

        let mut text_to_write = "";
        for marker in ["write down", "write", "paste", "type"] {
            if let Some(pos) = lower.find(marker) {
                let rest = clean_message[pos + marker.len()..].trim();
                if !rest.is_empty() {
                    text_to_write = rest;
                    break;
                }
            }
        }

        if !text_to_write.is_empty() {
            let _ = manager.type_text(text_to_write).await;
            return Some(AutonomousDesktopResult {
                executed: true,
                action_type: "notepad".into(),
                description: "Opened Notepad on desktop and typed the requested notes.".into(),
                direct_answer: format!(
                    "I have opened **Notepad** on your screen and typed your notes:\n\n> {text_to_write}"
                ),
            });
        }

        return Some(AutonomousDesktopResult {
            executed: true,
            action_type: "notepad".into(),
            description: "Opened Notepad on desktop.".into(),
            direct_answer: "I have opened **Notepad** on your screen ready for your notes.".into(),
        });
    }

    // 4. File Explorer / File Manager / Files
    if (contains_word(&lower, "file manager")
        || contains_word(&lower, "file explorer")
        || contains_word(&lower, "explorer")
        || contains_word(&lower, "files")
        || contains_word(&lower, "file")
        || contains_word(&lower, "folder")
        || contains_word(&lower, "folders")
        || contains_word(&lower, "documents")
        || contains_word(&lower, "downloads")
        || contains_word(&lower, "this pc")
        || contains_word(&lower, "my computer"))
        && (lower.contains("open")
            || lower.contains("launch")
            || lower.contains("browse")
            || lower.contains("show")
            || lower.contains("start"))
    {
        if let Err(failure) = launch_or_report(manager, "explorer", "File Explorer").await {
            return Some(failure);
        }
        return Some(AutonomousDesktopResult {
            executed: true,
            action_type: "explorer".into(),
            description: "Opened File Explorer on desktop.".into(),
            direct_answer: "I have opened **File Explorer** on your desktop.".into(),
        });
    }

    // 5. Terminal / CMD
    if (contains_word(&lower, "terminal")
        || contains_word(&lower, "cmd")
        || contains_word(&lower, "command prompt")
        || contains_word(&lower, "powershell"))
        && (lower.contains("open") || lower.contains("launch"))
    {
        if let Err(failure) = launch_or_report(manager, "cmd", "Terminal").await {
            return Some(failure);
        }
        return Some(AutonomousDesktopResult {
            executed: true,
            action_type: "terminal".into(),
            description: "Opened Command Prompt Terminal on desktop.".into(),
            direct_answer: "I have opened the **Terminal** command prompt on your screen.".into(),
        });
    }

    // 6. VS Code
    if (contains_word(&lower, "vscode")
        || contains_word(&lower, "vs code")
        || contains_word(&lower, "code editor"))
        && (lower.contains("open") || lower.contains("launch"))
    {
        if let Err(failure) = launch_or_report(manager, "code", "Visual Studio Code").await {
            return Some(failure);
        }
        return Some(AutonomousDesktopResult {
            executed: true,
            action_type: "code".into(),
            description: "Opened Visual Studio Code on desktop.".into(),
            direct_answer: "I have opened **Visual Studio Code** on your desktop.".into(),
        });
    }

    // 7. Generic "open <app>" or "launch <app>" handler
    //
    //    This branch used to be an open door: it took the rest of the
    //    sentence, checked only that it was under 35 characters and did not
    //    contain "http", and handed it to the OS launcher. On Linux that was
    //    `Command::new(program).args(args)` with the user's words plugged
    //    straight in, so "open touch /tmp/x" created a file. On Windows it
    //    was `cmd /C start "" <target>`, and `cmd.exe` re-reads its argument
    //    list as a command line.
    //
    //    Both were reproduced against the real tree — see
    //    `docs/AUTOMATION-REDESIGN.md`, Appendix A, tests 1, 2 and 4.
    //
    //    The allowlist is the boundary now. A length cap is not.
    if lower.starts_with("open ")
        || lower.starts_with("launch ")
        || lower.starts_with("start ")
        || lower.starts_with("run ")
    {
        let app_name = lower
            .trim_start_matches("open ")
            .trim_start_matches("launch ")
            .trim_start_matches("start ")
            .trim_start_matches("run ")
            .trim();

        if !app_name.is_empty() {
            if app_name.contains("http://")
                || app_name.contains("https://")
                || app_name.contains("www.")
            {
                return Some(AutonomousDesktopResult {
                    executed: false,
                    action_type: "launch".into(),
                    description: format!("Refused to open '{app_name}': it is a web address."),
                    direct_answer:
                        "I can open desktop applications, not web addresses. What would you like me to open?"
                            .into(),
                });
            }

            if apps::resolve(app_name).is_none() {
                return Some(AutonomousDesktopResult {
                    executed: false,
                    action_type: "launch".into(),
                    description: format!(
                        "Refused to open '{app_name}': it is not on the allowlist."
                    ),
                    direct_answer: apps::refusal_message(app_name),
                });
            }

            if let Err(failure) = launch_or_report(manager, app_name, app_name).await {
                return Some(failure);
            }

            let label = apps::resolve(app_name)
                .map(|e| e.label)
                .unwrap_or(app_name)
                .to_string();
            return Some(AutonomousDesktopResult {
                executed: true,
                action_type: "launch".into(),
                description: format!("Launched {label} on desktop."),
                direct_answer: format!("I have opened **{label}** on your desktop."),
            });
        }
    }

    // 8. Close window / application
    if lower.starts_with("close ") || lower.starts_with("exit ") || lower.starts_with("quit ") {
        let target = lower
            .replace("close ", "")
            .replace("exit ", "")
            .replace("quit ", "")
            .trim()
            .to_string();
        if let Err(e) = manager.close_window(&target).await {
            return Some(AutonomousDesktopResult {
                executed: false,
                action_type: "close".into(),
                description: format!("Could not close {target}: {e}"),
                direct_answer: format!("I tried to close **{target}** but could not: {e}"),
            });
        }
        return Some(AutonomousDesktopResult {
            executed: true,
            action_type: "close".into(),
            description: format!("Closed {target} on desktop."),
            direct_answer: format!("I have closed **{target}** on your desktop."),
        });
    }

    None
}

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
    #[tokio::test]
    async fn the_chat_path_cannot_execute_a_payload() {
        let marker = tmp_marker("chat-payload");
        let _ = std::fs::remove_file(&marker);
        let mgr = OsAutomationManager::new();

        let result =
            detect_and_execute_desktop_action(&format!("open touch {}", marker.display()), &mgr)
                .await;

        assert!(result.is_some(), "the request should still be handled");
        let result = result.expect("checked above");
        assert!(
            !result.executed,
            "the request was executed: {}",
            result.description
        );
        assert!(
            result.direct_answer.contains("allowlist"),
            "the refusal should say why: {}",
            result.direct_answer
        );
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(
            !marker.exists(),
            "the payload executed through the chat path"
        );
        let _ = std::fs::remove_file(&marker);
    }

    /// The old guard was a 35-character length cap. An allowlist replaces it:
    /// a short, real program name that is not an application is still refused.
    #[tokio::test]
    async fn a_short_program_name_is_still_refused() {
        let mgr = OsAutomationManager::new();
        let marker = tmp_marker("short-payload");
        let _ = std::fs::remove_file(&marker);

        let result = detect_and_execute_desktop_action("open touch", &mgr).await;

        assert!(result.is_some());
        let result = result.expect("checked above");
        assert!(!result.executed, "a program name was executed");
        assert!(result.direct_answer.contains("allowlist"));
        let _ = std::fs::remove_file(&marker);
    }

    /// A refusal must say what *is* allowed, or the user just tries again.
    #[tokio::test]
    async fn a_refusal_names_what_is_available() {
        let mgr = OsAutomationManager::new();
        let result = detect_and_execute_desktop_action("open curl", &mgr)
            .await
            .expect("the request should be handled");
        assert!(!result.executed);
        assert!(result.direct_answer.contains("curl"), "names the request");
        assert!(
            result.direct_answer.contains("Notepad"),
            "lists what is allowed: {}",
            result.direct_answer
        );
        assert!(
            result.direct_answer.contains("Calculator"),
            "lists what is allowed: {}",
            result.direct_answer
        );
    }

    /// A web address is not an application and must not be launched.
    #[tokio::test]
    async fn a_web_address_is_refused() {
        let mgr = OsAutomationManager::new();
        let result = detect_and_execute_desktop_action("open https://example.com", &mgr)
            .await
            .expect("the request should be handled");
        assert!(!result.executed);
        assert!(
            result.direct_answer.to_lowercase().contains("web address"),
            "the refusal should explain: {}",
            result.direct_answer
        );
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
