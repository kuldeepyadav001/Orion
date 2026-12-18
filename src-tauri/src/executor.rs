//! The one place an approved capability becomes an action on the machine.
//!
//! # WHY THIS EXISTS
//!
//! Before Phase 1 there was no single executor. The `desktop_*` Tauri
//! commands called `OsAutomationManager` directly, the autonomous desktop
//! hook called it directly, and the capability broker — which decides what
//! is allowed — sat in a different tree with no callers at all. The result
//! was that "did the broker allow this?" and "what actually ran?" were two
//! unrelated questions.
//!
//! Now the flow is one line:
//!
//! ```text
//!   evaluate() ──▶ Allowed ──▶ execute() ──▶ the machine
//!              └─▶ RequiresConfirmation ──▶ claim() ──▶ execute()
//!              └─▶ Blocked ──▶ nothing happens
//! ```
//!
//! Every path to the operating system, and every path to the network,
//! goes through [`execute`]. Nothing else in the tree is allowed to act.

use crate::automation::{apps, folders, OsAutomationManager};
use crate::broker::tier::ActionKind;
use crate::browser::BrowserManager;
use crate::error::{OrionError, Result};

/// Run an approved capability.
///
/// The caller must have obtained the action from `CapabilityBroker::evaluate`
/// and, for anything above T1, from `claim_ticket`. This function does not
/// check authorisation — it is the execution half of a decision somebody
/// else made.
pub async fn execute(
    manager: &OsAutomationManager,
    browser: &BrowserManager,
    action: &ActionKind,
) -> Result<String> {
    match action {
        // A plan is a sequence of capabilities. It has already been
        // authorised as a whole: its tier is the highest tier among its
        // steps, and its confirmation prompt names every one of them, so a
        // destructive step cannot hide behind a harmless one.
        ActionKind::Plan { steps } => {
            let mut results = Vec::new();
            for step in steps {
                let step_action = step.to_action_kind();
                let result = execute_single(manager, browser, &step_action).await?;
                results.push(result);
            }
            Ok(format!(
                "Ran {} step(s): {}",
                results.len(),
                results.join("; ")
            ))
        }
        other => execute_single(manager, browser, other).await,
    }
}

/// Run a single, non-plan capability.
///
/// A plan inside a plan is not possible — `DesktopActionStep::to_action_kind`
/// never produces one — so this never needs to recurse.
async fn execute_single(
    manager: &OsAutomationManager,
    browser: &BrowserManager,
    action: &ActionKind,
) -> Result<String> {
    match action {
        ActionKind::DesktopSnapshot => {
            let snap = manager.snapshot().await?;
            Ok(format!(
                "Read the desktop: {} window(s), active '{}'.",
                snap.visible_windows.len(),
                snap.active_window
            ))
        }

        ActionKind::DesktopLaunchApp { app_name } => {
            // The allowlist is enforced here as well as in the launcher, so
            // that no route into the executor can bypass it.
            if apps::resolve(app_name).is_none() {
                return Err(OrionError::Security(apps::refusal_message(app_name)));
            }
            manager.launch_app(app_name).await
        }

        ActionKind::DesktopFocusWindow { target } => manager.focus_window(target).await,

        ActionKind::DesktopCloseWindow { target } => manager.close_window(target).await,

        ActionKind::DesktopOpenFolder { path } => {
            // The path came from the well-known folder list, never from the
            // user's words, but it is checked again here so that no route
            // into the executor can open an arbitrary directory.
            //
            // "Is a directory" is not enough. The directory has to be *one
            // of the known folders*, re-resolved from the operating system
            // here. Anything else — including a path that merely happens
            // to exist — is refused.
            let path = std::path::PathBuf::from(path);
            if !folders::is_known_folder_path(&path) {
                return Err(OrionError::Security(format!(
                    "'{}' is not a folder Orion can open.",
                    path.display()
                )));
            }
            manager.open_folder(&path).await
        }

        ActionKind::DesktopClick {
            element_ref,
            x,
            y,
            button,
            ..
        } => manager.click(element_ref, *x, *y, button.as_deref()).await,

        ActionKind::DesktopType { text } => manager.type_text(text).await,

        ActionKind::DesktopHotkey { keys } => manager.send_hotkey(keys).await,

        ActionKind::DesktopWait { ms } => {
            tokio::time::sleep(std::time::Duration::from_millis(*ms)).await;
            Ok(format!("Waited {ms}ms"))
        }

        ActionKind::BrowserNavigate { url } => {
            let snap = browser.navigate(url).await?;
            Ok(format!(
                "Opened '{url}' ({} bytes read)",
                snap.semantic_tree_text.len()
            ))
        }

        ActionKind::BrowserSnapshot => {
            let snap = browser.snapshot().await?;
            Ok(format!("Read the browser page '{}'", snap.title))
        }

        ActionKind::BrowserClick { element_ref, .. } => browser.click(element_ref).await,

        ActionKind::BrowserType {
            element_ref, text, ..
        } => browser.type_text(element_ref, text).await,

        ActionKind::BrowserClose => {
            browser.close().await?;
            Ok("Closed the browser session".to_string())
        }

        ActionKind::Plan { .. } => Err(OrionError::Security(
            "a nested plan is not a capability".to_string(),
        )),

        other => Err(OrionError::Security(format!(
            "'{}' is not a capability this executor can run.",
            other.target_summary()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::tier::{CapabilityStep, DesktopActionStep};

    fn managers() -> (OsAutomationManager, BrowserManager) {
        (OsAutomationManager::new(), BrowserManager::new())
    }

    /// The allowlist is enforced by the executor itself, not only by the
    /// launcher. A route into the executor that skipped the launcher would
    /// otherwise be an open door.
    #[tokio::test]
    async fn the_executor_refuses_an_application_off_the_allowlist() {
        let (manager, browser) = managers();
        let action = ActionKind::DesktopLaunchApp {
            app_name: "touch /tmp/orion-should-not-exist".into(),
        };
        let err = execute(&manager, &browser, &action)
            .await
            .expect_err("an arbitrary program must be refused");
        assert!(
            err.to_string().to_lowercase().contains("allowlist")
                || err.to_string().to_lowercase().contains("not"),
            "the refusal should explain itself: {err}"
        );
    }

    /// A plan runs its steps in order, through the same executor, so the
    /// allowlist applies inside a workflow too.
    #[tokio::test]
    async fn a_plan_runs_its_steps_in_order() {
        let (manager, browser) = managers();
        let action = ActionKind::Plan {
            steps: vec![
                CapabilityStep::Desktop(DesktopActionStep::Wait { ms: 1 }),
                CapabilityStep::Desktop(DesktopActionStep::Wait { ms: 1 }),
            ],
        };
        let result = execute(&manager, &browser, &action).await.unwrap();
        assert!(result.contains("2 step(s)"), "the result was: {result}");
    }

    /// A plan whose step is refused stops the plan. The steps before it ran;
    /// the refused step did not.
    #[tokio::test]
    async fn a_plan_stops_at_a_refused_step() {
        let (manager, browser) = managers();
        let action = ActionKind::Plan {
            steps: vec![
                CapabilityStep::Desktop(DesktopActionStep::Wait { ms: 1 }),
                CapabilityStep::Desktop(DesktopActionStep::Launch {
                    app: "definitely-not-an-app".into(),
                }),
            ],
        };
        let result = execute(&manager, &browser, &action).await;
        assert!(result.is_err(), "the plan should have failed");
    }

    /// The executor refuses a folder that is not one of the known ones,
    /// even when the directory exists. The check is against the list, not
    /// against the file system.
    #[tokio::test]
    async fn the_executor_refuses_a_folder_outside_the_known_list() {
        let (manager, browser) = managers();
        let elsewhere = std::env::temp_dir().join("orion-not-a-known-folder");
        std::fs::create_dir_all(&elsewhere).expect("a temp directory");

        let action = ActionKind::DesktopOpenFolder {
            path: elsewhere.to_string_lossy().to_string(),
        };
        let err = execute(&manager, &browser, &action)
            .await
            .expect_err("an arbitrary directory must be refused");
        assert!(
            err.to_string().contains("not a folder Orion can open"),
            "the refusal should explain itself: {err}"
        );

        let _ = std::fs::remove_dir_all(&elsewhere);
    }

    /// A capability that is not something the executor can run is refused
    /// rather than silently ignored.
    #[tokio::test]
    async fn a_capability_the_executor_cannot_run_is_refused() {
        let (manager, browser) = managers();
        let action = ActionKind::AccessCredentials {
            target: "ssh keys".into(),
        };
        let result = execute(&manager, &browser, &action).await;
        assert!(result.is_err(), "credentials must never run");
    }
}
