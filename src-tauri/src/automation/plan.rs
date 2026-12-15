//! The autonomous desktop router, rewritten to plan rather than to act.
//!
//! # WHY THIS CHANGED
//!
//! Before Phase 1 this function was called `detect_and_execute_desktop_action`
//! and it did exactly that: it matched on keywords and then reached straight
//! into the operating system. The capability broker — the one place that
//! decides whether an action may run — was never consulted, so the
//! "autonomous" path was an open door around every check.
//!
//! Now it only *plans*. The plan is a [`DesktopActionStep`] list, which is
//! a capability. The broker prices it, the user approves it if it is
//! destructive, and the executor runs it. There is no path from a chat
//! message to the operating system that does not pass the broker.
//!
//! The keyword matching itself is Phase 2 work: it is replaced by semantic
//! intent matching. What matters here is that *however* the intent is
//! worked out, the result is a plan that has to be authorised.

use super::{apps, contains_word, evaluate_simple_math};
use crate::broker::tier::DesktopActionStep;

/// What the autonomous router decided to do.
///
/// `steps` is empty when the request was refused: nothing should run, and
/// `success_answer` carries the reason.
#[derive(Debug, Clone)]
pub struct AutonomousDesktopPlan {
    /// The steps to run, in order.
    pub steps: Vec<DesktopActionStep>,
    /// A short label for what was planned.
    pub action_type: String,
    /// What to tell the user when the steps ran.
    pub success_answer: String,
    /// What to tell the user when a step failed.
    pub failure_answer: String,
}

impl AutonomousDesktopPlan {
    /// A plan that runs nothing and only explains a refusal.
    fn refusal(action_type: &str, answer: impl Into<String>) -> Self {
        let answer = answer.into();
        Self {
            steps: Vec::new(),
            action_type: action_type.to_string(),
            success_answer: answer.clone(),
            failure_answer: answer,
        }
    }

    /// True when the plan would change something on the computer.
    fn has_steps(&self) -> bool {
        !self.steps.is_empty()
    }
}

/// How long to wait after launching an app before touching its window.
const SETTLE_MS: u64 = 400;

/// Work out what the user is asking for on the desktop.
///
/// Returns `None` when the message is not a desktop request at all.
pub fn plan_autonomous_desktop_action(message: &str) -> Option<AutonomousDesktopPlan> {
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
        let mut steps = vec![
            DesktopActionStep::Launch { app: "calc".into() },
            DesktopActionStep::Focus {
                target: "Calculator".into(),
            },
            DesktopActionStep::Wait { ms: SETTLE_MS },
        ];

        if let Some((_, formula, res_str)) = math_eval {
            let send_text = format!("{}=", formula.split('=').next().unwrap_or("").trim());
            steps.push(DesktopActionStep::Type { text: send_text });
            return Some(AutonomousDesktopPlan {
                steps,
                action_type: "calculator".into(),
                success_answer: format!(
                    "I have opened **Calculator** on your screen and executed the calculation:\n\n**Calculation:** `{formula}`\n\n**Result:** `{res_str}`"
                ),
                failure_answer:
                    "I tried to open **Calculator** and enter the calculation, but it did not work."
                        .into(),
            });
        }

        return Some(AutonomousDesktopPlan {
            steps,
            action_type: "calculator".into(),
            success_answer:
                "I have opened **Calculator** on your screen ready for your calculations.".into(),
            failure_answer: "I tried to open **Calculator** on your desktop, but it did not open."
                .into(),
        });
    }

    // 3. Notepad & Notes
    if (contains_word(&lower, "notepad") || contains_word(&lower, "notes"))
        && (lower.contains("open")
            || lower.contains("launch")
            || lower.contains("write")
            || lower.contains("paste"))
    {
        let mut steps = vec![
            DesktopActionStep::Launch {
                app: "notepad".into(),
            },
            DesktopActionStep::Focus {
                target: "Notepad".into(),
            },
            DesktopActionStep::Wait { ms: SETTLE_MS },
        ];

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
            steps.push(DesktopActionStep::Type {
                text: text_to_write.to_string(),
            });
            return Some(AutonomousDesktopPlan {
                steps,
                action_type: "notepad".into(),
                success_answer: format!(
                    "I have opened **Notepad** on your screen and typed your notes:\n\n> {text_to_write}"
                ),
                failure_answer:
                    "I tried to open **Notepad** and type your notes, but it did not work.".into(),
            });
        }

        return Some(AutonomousDesktopPlan {
            steps,
            action_type: "notepad".into(),
            success_answer: "I have opened **Notepad** on your screen ready for your notes.".into(),
            failure_answer: "I tried to open **Notepad** on your desktop, but it did not open."
                .into(),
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
        return Some(AutonomousDesktopPlan {
            steps: vec![DesktopActionStep::Launch {
                app: "explorer".into(),
            }],
            action_type: "explorer".into(),
            success_answer: "I have opened **File Explorer** on your desktop.".into(),
            failure_answer:
                "I tried to open **File Explorer** on your desktop, but it did not open.".into(),
        });
    }

    // 5. Terminal / CMD
    if (contains_word(&lower, "terminal")
        || contains_word(&lower, "cmd")
        || contains_word(&lower, "command prompt")
        || contains_word(&lower, "powershell"))
        && (lower.contains("open") || lower.contains("launch"))
    {
        return Some(AutonomousDesktopPlan {
            steps: vec![DesktopActionStep::Launch { app: "cmd".into() }],
            action_type: "terminal".into(),
            success_answer: "I have opened the **Terminal** command prompt on your screen.".into(),
            failure_answer:
                "I tried to open the **Terminal** on your desktop, but it did not open.".into(),
        });
    }

    // 6. VS Code
    if (contains_word(&lower, "vscode")
        || contains_word(&lower, "vs code")
        || contains_word(&lower, "code editor"))
        && (lower.contains("open") || lower.contains("launch"))
    {
        return Some(AutonomousDesktopPlan {
            steps: vec![DesktopActionStep::Launch { app: "code".into() }],
            action_type: "code".into(),
            success_answer: "I have opened **Visual Studio Code** on your desktop.".into(),
            failure_answer:
                "I tried to open **Visual Studio Code** on your desktop, but it did not open."
                    .into(),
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
                return Some(AutonomousDesktopPlan::refusal(
                    "launch",
                    "I can open desktop applications, not web addresses. What would you like me to open?",
                ));
            }

            let Some(entry) = apps::resolve(app_name) else {
                return Some(AutonomousDesktopPlan::refusal(
                    "launch",
                    apps::refusal_message(app_name),
                ));
            };

            let label = entry.label.to_string();
            return Some(AutonomousDesktopPlan {
                steps: vec![DesktopActionStep::Launch {
                    app: app_name.to_string(),
                }],
                action_type: "launch".into(),
                success_answer: format!("I have opened **{label}** on your desktop."),
                failure_answer: format!(
                    "I tried to open **{label}** on your desktop, but it did not open."
                ),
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
        if target.is_empty() {
            return None;
        }
        return Some(AutonomousDesktopPlan {
            steps: vec![DesktopActionStep::Close {
                target: target.clone(),
            }],
            action_type: "close".into(),
            success_answer: format!("I have closed **{target}** on your desktop."),
            failure_answer: format!("I tried to close **{target}** but could not."),
        });
    }

    None
}

/// Whether the plan would change anything on the computer.
///
/// A refusal plan changes nothing, so it is answered with its message and
/// never reaches the broker.
pub fn plan_changes_the_computer(plan: &AutonomousDesktopPlan) -> bool {
    plan.has_steps()
}
