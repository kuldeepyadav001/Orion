//! Global action opt-in (public-release condition).
//!
//! The release plan requires that "actions off by default with an explicit
//! opt-in warning screen" ship before Orion is published. The capability
//! broker already decides *which tier* an action belongs to and whether the
//! user confirmed it; what it did not have was a way for the user to say
//! "not yet, don't act on my machine at all".
//!
//! This module is that switch. It is deliberately narrow:
//!
//! - It gates **actions** — anything that reaches outside the app to touch
//!   the machine: the browser, the desktop, the shell, the network. Reading
//!   the local library and chatting are not actions and stay available.
//! - It is **off by default**, and the default is stored as an explicit
//!   absence rather than a `false`, so "never configured" and "explicitly
//!   declined" can be told apart.
//! - Accepting it is a **one-way-ish, warned** decision: the UI must show the
//!   warning screen first, and the backend records that it was shown.
//!
//! What this deliberately does *not* do is weaken the broker. The tier
//! system, the confirmation tickets, the path containment and the blocked
//! tier are unchanged and still apply *after* the user opts in. Opting in
//! means "actions are allowed to be attempted", not "actions are allowed".

use serde::{Deserialize, Serialize};

use crate::db::Db;
use crate::error::{OrionError, Result};

/// Settings key holding the user's decision.
///
/// The value is one of:
/// - `accepted` — the user read the warning and allowed actions.
/// - `declined` — the user read the warning and refused.
///
/// An absent key means the warning has never been shown.
pub const SETTING_KEY_ACTION_OPT_IN: &str = "action_opt_in";

/// Settings key holding the acknowledgement that the warning screen was
/// actually displayed. This is separate from the decision on purpose: the
/// backend must be able to tell "the user said yes" from "something set
/// this without the user ever seeing the warning".
pub const SETTING_KEY_ACTION_OPT_IN_ACK: &str = "action_opt_in_ack";

/// The current state of the global action opt-in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionOptIn {
    /// True only when the user has explicitly accepted.
    pub enabled: bool,
    /// True once the warning screen has been shown and answered either way.
    pub acknowledged: bool,
}

impl ActionOptIn {
    /// The state of a database that has never been configured.
    pub fn unacknowledged() -> Self {
        Self {
            enabled: false,
            acknowledged: false,
        }
    }
}

/// Read the current opt-in state.
///
/// Defaults to "off and never asked". A fresh install therefore has no
/// actions enabled, which is the release requirement.
pub fn get(db: &Db) -> Result<ActionOptIn> {
    let decision = db.get_setting(SETTING_KEY_ACTION_OPT_IN)?;
    let acknowledged = db
        .get_setting(SETTING_KEY_ACTION_OPT_IN_ACK)?
        .is_some_and(|v| v == "true" || v == "1");
    Ok(ActionOptIn {
        enabled: decision.as_deref() == Some("accepted"),
        acknowledged,
    })
}

/// Record the user's decision.
///
/// `acknowledged` must be true. The UI sets it only after the warning screen
/// has actually been rendered — a caller that has not shown the warning
/// cannot enable actions, which is what stops this from being flipped by
/// accident from anywhere else in the codebase.
pub fn set(db: &Db, enabled: bool, acknowledged: bool) -> Result<ActionOptIn> {
    if enabled && !acknowledged {
        return Err(OrionError::Security(
            "actions cannot be enabled without the warning screen being acknowledged".into(),
        ));
    }
    db.set_setting(
        SETTING_KEY_ACTION_OPT_IN,
        if enabled { "accepted" } else { "declined" },
    )?;
    db.set_setting(
        SETTING_KEY_ACTION_OPT_IN_ACK,
        if acknowledged { "true" } else { "false" },
    )?;
    tracing::info!(
        enabled,
        acknowledged,
        "global action opt-in decision recorded"
    );
    get(db)
}

/// The error a blocked action produces.
///
/// Kept as one function so every call site refuses in exactly the same
/// words. A user who trips this needs to know what to do about it, and the
/// answer is always the same: the System Panel has the switch.
pub fn refusal(action: &str) -> OrionError {
    OrionError::Security(format!(
        "'{action}' is an action on your machine, and actions are turned off. \
         Open the System Panel to see what Orion can do and turn them on if \
         you want it to act."
    ))
}

/// Enforce the opt-in for an action.
///
/// Call this immediately before performing the action. Read-only work —
/// chatting, searching the local library, reading documents the user
/// already imported — does not go through here.
pub fn require_enabled(db: &Db, action: &str) -> Result<()> {
    if get(db)?.enabled {
        Ok(())
    } else {
        Err(refusal(action))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway database on disk, removed when the test ends.
    struct TempDb {
        db: Db,
        path: std::path::PathBuf,
    }

    impl Drop for TempDb {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn temp_db() -> TempDb {
        let path = std::env::temp_dir().join(format!("orion-actions-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        let db = Db::open(&path.join("test.db")).unwrap();
        TempDb { db, path }
    }

    #[test]
    fn a_fresh_install_has_actions_off_and_unacknowledged() {
        let t = temp_db();
        let db = &t.db;
        let state = get(db).unwrap();
        assert!(!state.enabled, "actions must be off by default");
        assert!(!state.acknowledged, "the warning has not been shown yet");
    }

    #[test]
    fn actions_cannot_be_enabled_without_acknowledging_the_warning() {
        let t = temp_db();
        let db = &t.db;
        let err = set(db, true, false).unwrap_err();
        assert!(matches!(err, OrionError::Security(_)));
        // And the refusal must not have been written.
        assert!(!get(db).unwrap().enabled);
    }

    #[test]
    fn accepting_the_warning_enables_actions() {
        let t = temp_db();
        let db = &t.db;
        let state = set(db, true, true).unwrap();
        assert!(state.enabled);
        assert!(state.acknowledged);
        assert!(require_enabled(db, "desktop_click").is_ok());
    }

    #[test]
    fn declining_the_warning_leaves_actions_off_but_acknowledged() {
        let t = temp_db();
        let db = &t.db;
        let state = set(db, false, true).unwrap();
        assert!(!state.enabled);
        assert!(state.acknowledged, "the user did answer the warning");
        assert!(require_enabled(db, "desktop_click").is_err());
    }

    #[test]
    fn the_refusal_names_the_action_and_the_way_out() {
        let err = refusal("browser_navigate");
        let text = err.to_string();
        assert!(
            text.contains("browser_navigate"),
            "names the action: {text}"
        );
        assert!(text.contains("System Panel"), "says what to do: {text}");
    }

    #[test]
    fn a_declined_decision_can_be_later_accepted() {
        let t = temp_db();
        let db = &t.db;
        set(db, false, true).unwrap();
        let state = set(db, true, true).unwrap();
        assert!(state.enabled);
    }
}
