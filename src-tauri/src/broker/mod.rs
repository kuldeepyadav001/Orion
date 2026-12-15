//! The Capability Broker and Security Boundary (M5).
//!
//! Orchestrates domain isolation, capability tier gating, path containment,
//! append-only audit logging, and user confirmation tickets.

pub mod audit;
pub mod domain;
pub mod path;
#[cfg(test)]
pub mod tests;
pub mod tier;

use chrono::{Duration, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Mutex;

use crate::db::Db;
use crate::error::{OrionError, Result};

pub use audit::{
    list_recent_audits, list_recent_undos, log_audit, record_undo_snapshot, rollback_undo_entry,
    AuditDecision, AuditRecord, UndoRecord,
};
pub use domain::{Directive, Domain, DomainSource};
pub use path::{is_blocked_system_path, resolve_beneath};
pub use tier::{ActionKind, CapabilityTier};

/// Lifespan of an interactive confirmation ticket (seconds).
const TICKET_TTL_SECS: i64 = 120;

/// Where a confirmation ticket is in its life.
///
/// The lifecycle is the exactly-once contract:
///
/// ```text
///   evaluate()      Pending --claim()--> Claimed --complete()--> Executed
///                      |                    |
///                      |                    +--fail()----> Claimed
///                      +--reject()--> Rejected
///
///   expiry          Pending --> Expired
/// ```
///
/// `claim()` is the only transition into `Claimed`, and it happens under the
/// ticket lock. A ticket can therefore be claimed exactly once: a second
/// attempt finds it in `Claimed` and is refused. Before Phase 1 a confirmed
/// ticket was removed from the map and its action returned *without being
/// executed*, so the whole flow was a dead end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketState {
    /// Created by `evaluate`, waiting for the user.
    Pending,
    /// Claimed by a confirmation. The action may now be executed, once.
    Claimed,
    /// Executed successfully.
    Executed,
    /// The user refused.
    Rejected,
    /// It was never confirmed in time.
    Expired,
}

/// Pending user confirmation ticket for high-tier (T2/T3) operations.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfirmationTicket {
    pub id: String,
    pub action: ActionKind,
    pub tier: CapabilityTier,
    pub prompt: String,
    pub created_at: String,
    pub expires_at: String,
    /// Where the ticket is in its lifecycle.
    pub state: TicketState,
}

/// The outcome of evaluating an action request through the broker.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum EvaluationResult {
    /// Safe to execute immediately (T0 read or T1 reversible).
    Allowed { action: ActionKind },
    /// Requires user prompt confirmation (T2 destructive or T3 system).
    RequiresConfirmation {
        ticket_id: String,
        tier: CapabilityTier,
        prompt: String,
    },
    /// Permanently blocked or domain security violation.
    Blocked { reason: String },
}

/// What happened when a capability was asked for.
///
/// This is what the frontend receives. Before Phase 1 the desktop commands
/// returned a plain string, so "it ran", "it needs your confirmation" and
/// "it was refused" all looked the same.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ActionOutcome {
    /// The action ran.
    Completed {
        /// What the action reported.
        result: String,
    },
    /// The action is above the automatic-approval threshold and is waiting
    /// for the user. The ticket is claimed exactly once.
    NeedsConfirmation {
        /// The ticket to pass to `broker_confirm_ticket`.
        ticket_id: String,
        /// The tier that required the confirmation.
        tier: String,
        /// The prompt to show the user.
        prompt: String,
    },
}

/// The centralized Capability Broker coordinating security rules across Orion.
pub struct CapabilityBroker {
    db: Arc<Mutex<Db>>,
    workspace_root: PathBuf,
    tickets: Mutex<HashMap<String, TicketEntry>>,
}

/// A ticket plus the moment it stops being claimable.
struct TicketEntry {
    ticket: ConfirmationTicket,
    expires_at: chrono::DateTime<Utc>,
}

impl CapabilityBroker {
    /// Create a new Capability Broker rooted at `workspace_root`.
    pub fn new(db: Arc<Mutex<Db>>, workspace_root: PathBuf) -> Self {
        // Ensure workspace directory exists
        let _ = std::fs::create_dir_all(&workspace_root);

        Self {
            db,
            workspace_root,
            tickets: Mutex::new(HashMap::new()),
        }
    }

    /// Returns the active workspace root directory.
    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    /// Evaluate an action against the source domain and capability policy.
    pub async fn evaluate(
        &self,
        directive: &Directive,
        action: ActionKind,
    ) -> Result<EvaluationResult> {
        let domain = directive.source.domain();
        let target = action.target_summary();
        let tier = action.default_tier();

        // 1. DOMAIN BOUNDARY CHECK (Non-negotiable firewall)
        // Untrusted sources (documents, email bodies, scraped web pages) cannot invoke any tools.
        if !directive.source.is_trusted() {
            let reason = format!(
                "untrusted domain source ({}) attempted to invoke capability tier {}",
                directive.source.domain(),
                tier
            );
            let db = self.db.lock().await;
            log_audit(
                db.conn(),
                domain,
                &action.target_summary(),
                &target,
                tier,
                AuditDecision::Rejected,
                &reason,
            )?;
            return Ok(EvaluationResult::Blocked { reason });
        }

        // 2. HARD-CODED BLOCKED TIERS (Credentials, system configs)
        if tier.is_blocked() {
            let reason = format!("target '{target}' is permanently blocked by security policy");
            let db = self.db.lock().await;
            log_audit(
                db.conn(),
                domain,
                &action.target_summary(),
                &target,
                CapabilityTier::Blocked,
                AuditDecision::Denied,
                &reason,
            )?;
            return Ok(EvaluationResult::Blocked { reason });
        }

        // 3. PATH CONTAINMENT VERIFICATION for path-based actions
        match &action {
            ActionKind::ReadFile { path }
            | ActionKind::ListDirectory { path }
            | ActionKind::WriteDraft { path, .. }
            | ActionKind::OverwriteFile { path, .. }
            | ActionKind::DeleteFile { path } => {
                if let Err(e) = resolve_beneath(&self.workspace_root, path) {
                    let reason = format!("path validation failed: {e}");
                    let db = self.db.lock().await;
                    log_audit(
                        db.conn(),
                        domain,
                        &action.target_summary(),
                        &target,
                        tier,
                        AuditDecision::Denied,
                        &reason,
                    )?;
                    return Ok(EvaluationResult::Blocked { reason });
                }
            }
            ActionKind::RenameFile { from, to } => {
                if let Err(e) = resolve_beneath(&self.workspace_root, from) {
                    let reason = format!("source path validation failed: {e}");
                    let db = self.db.lock().await;
                    log_audit(
                        db.conn(),
                        domain,
                        &action.target_summary(),
                        &target,
                        tier,
                        AuditDecision::Denied,
                        &reason,
                    )?;
                    return Ok(EvaluationResult::Blocked { reason });
                }
                if let Err(e) = resolve_beneath(&self.workspace_root, to) {
                    let reason = format!("destination path validation failed: {e}");
                    let db = self.db.lock().await;
                    log_audit(
                        db.conn(),
                        domain,
                        &action.target_summary(),
                        &target,
                        tier,
                        AuditDecision::Denied,
                        &reason,
                    )?;
                    return Ok(EvaluationResult::Blocked { reason });
                }
            }
            _ => {}
        }

        // 4. USER CONFIRMATION GATING (T2/T3)
        if tier.requires_confirmation() {
            let ticket_id = uuid::Uuid::new_v4().to_string();
            let now = Utc::now();
            let expires_at = now + Duration::seconds(TICKET_TTL_SECS);

            let ticket = ConfirmationTicket {
                id: ticket_id.clone(),
                action: action.clone(),
                tier,
                prompt: action.confirmation_prompt(),
                created_at: now.to_rfc3339(),
                expires_at: expires_at.to_rfc3339(),
                state: TicketState::Pending,
            };

            let prompt = ticket.prompt.clone();
            self.tickets
                .lock()
                .await
                .insert(ticket_id.clone(), TicketEntry { ticket, expires_at });

            let db = self.db.lock().await;
            log_audit(
                db.conn(),
                domain,
                &action.target_summary(),
                &target,
                tier,
                AuditDecision::Confirmed,
                "held pending explicit user confirmation ticket",
            )?;

            return Ok(EvaluationResult::RequiresConfirmation {
                ticket_id,
                tier,
                prompt,
            });
        }

        // 5. T0/T1 AUTO-APPROVAL
        let db = self.db.lock().await;
        log_audit(
            db.conn(),
            domain,
            &action.target_summary(),
            &target,
            tier,
            AuditDecision::Allowed,
            "authorized execution within boundaries",
        )?;

        Ok(EvaluationResult::Allowed { action })
    }

    /// Claim an action ticket issued during a T2/T3 evaluation.
    ///
    /// This is the exactly-once gate. The transition from `Pending` to
    /// `Claimed` happens under the ticket lock, so a ticket can be claimed
    /// exactly once no matter how many confirmations arrive at the same
    /// moment. A second claim is refused.
    ///
    /// Before Phase 1 this method removed the ticket from the map and
    /// returned the action *without executing it*, so the confirmation flow
    /// ended in a description of an action that never happened.
    pub async fn claim_ticket(&self, ticket_id: &str) -> Result<ActionKind> {
        let mut map = self.tickets.lock().await;
        let entry = map.get_mut(ticket_id).ok_or_else(|| {
            OrionError::Security(format!("confirmation ticket '{ticket_id}' not found"))
        })?;

        match entry.ticket.state {
            TicketState::Pending => {}
            TicketState::Claimed => {
                return Err(OrionError::Security(format!(
                    "confirmation ticket '{ticket_id}' has already been confirmed"
                )));
            }
            TicketState::Executed => {
                return Err(OrionError::Security(format!(
                    "confirmation ticket '{ticket_id}' has already been executed"
                )));
            }
            TicketState::Rejected => {
                return Err(OrionError::Security(format!(
                    "confirmation ticket '{ticket_id}' was rejected"
                )));
            }
            TicketState::Expired => {
                return Err(OrionError::Security(format!(
                    "confirmation ticket '{ticket_id}' has expired"
                )));
            }
        }

        if Utc::now() > entry.expires_at {
            entry.ticket.state = TicketState::Expired;
            return Err(OrionError::Security(format!(
                "confirmation ticket '{ticket_id}' has expired"
            )));
        }

        entry.ticket.state = TicketState::Claimed;
        let action = entry.ticket.action.clone();
        let tier = entry.ticket.tier;
        let summary = action.target_summary();

        // The confirmation is recorded before the action runs. If the record
        // cannot be written, the action does not run either - an action that
        // is not in the audit trail is not allowed to happen.
        let db = self.db.lock().await;
        log_audit(
            db.conn(),
            Domain::Trusted,
            &summary,
            &summary,
            tier,
            AuditDecision::Confirmed,
            "user explicitly confirmed ticket execution",
        )?;

        Ok(action)
    }

    /// Record the outcome of a claimed ticket.
    ///
    /// Called after the action has run, so the audit log distinguishes an
    /// action that was *attempted* from one that *succeeded*. Before Phase 1
    /// the desktop commands wrote `outcome = 'ALLOWED'` unconditionally,
    /// before the action ran, so a failure was recorded as a success.
    pub async fn complete_ticket(&self, ticket_id: &str, succeeded: bool, detail: &str) {
        let mut map = self.tickets.lock().await;
        let Some(entry) = map.get_mut(ticket_id) else {
            return;
        };
        entry.ticket.state = if succeeded {
            TicketState::Executed
        } else {
            TicketState::Claimed
        };
        let summary = entry.ticket.action.target_summary();
        let tier = entry.ticket.tier;

        let db = self.db.lock().await;
        // The action has already run, so a failure to record its outcome
        // cannot undo it. It is reported loudly instead of being swallowed.
        if let Err(e) = log_audit(
            db.conn(),
            Domain::Trusted,
            &summary,
            &summary,
            tier,
            if succeeded {
                AuditDecision::Allowed
            } else {
                AuditDecision::Rejected
            },
            detail,
        ) {
            tracing::error!("could not record the outcome of ticket '{ticket_id}': {e}");
        }
    }

    /// Reject and discard a pending confirmation ticket.
    pub async fn reject_ticket(&self, ticket_id: &str) -> Result<()> {
        let mut map = self.tickets.lock().await;
        let Some(entry) = map.get_mut(ticket_id) else {
            return Ok(());
        };
        if entry.ticket.state != TicketState::Pending {
            return Err(OrionError::Security(format!(
                "confirmation ticket '{ticket_id}' can no longer be rejected"
            )));
        }
        entry.ticket.state = TicketState::Rejected;
        let summary = entry.ticket.action.target_summary();
        let tier = entry.ticket.tier;

        let db = self.db.lock().await;
        log_audit(
            db.conn(),
            Domain::Trusted,
            &summary,
            &summary,
            tier,
            AuditDecision::Denied,
            "user explicitly cancelled confirmation ticket",
        )?;
        Ok(())
    }

    /// Record what actually happened when an allowed action ran.
    ///
    /// `evaluate` logs the *decision*. This logs the *result*. Before Phase 1
    /// the desktop commands wrote `outcome = 'ALLOWED'` unconditionally,
    /// before the action ran, so a failure was recorded as a success - and
    /// they wrote it into a table that did not exist, so nothing was recorded
    /// at all.
    pub async fn record_outcome(&self, action: &ActionKind, succeeded: bool, detail: &str) {
        let db = self.db.lock().await;
        let summary = action.target_summary();
        if let Err(e) = log_audit(
            db.conn(),
            Domain::Trusted,
            &summary,
            &summary,
            action.default_tier(),
            if succeeded {
                AuditDecision::Allowed
            } else {
                AuditDecision::Rejected
            },
            detail,
        ) {
            tracing::error!("could not record the outcome of '{summary}': {e}");
        }
    }

    /// The current state of a ticket, if it still exists.
    pub async fn ticket_state(&self, ticket_id: &str) -> Option<TicketState> {
        self.tickets
            .lock()
            .await
            .get(ticket_id)
            .map(|e| e.ticket.state)
    }

    /// Safely execute a T1 workspace write action with automatic undo journal snapshot.
    pub async fn execute_t1_write(
        &self,
        directive: &Directive,
        rel_path: &Path,
        content: &str,
    ) -> Result<PathBuf> {
        let action = ActionKind::WriteDraft {
            path: rel_path.to_path_buf(),
            content: content.to_string(),
        };

        // Gated through broker evaluation
        match self.evaluate(directive, action).await? {
            EvaluationResult::Allowed { .. } => {}
            EvaluationResult::RequiresConfirmation { .. } => {
                return Err(OrionError::Security(
                    "unexpected confirmation required for T1".into(),
                ));
            }
            EvaluationResult::Blocked { reason } => {
                return Err(OrionError::Security(format!("T1 write blocked: {reason}")));
            }
        }

        let full_path = resolve_beneath(&self.workspace_root, rel_path)?;

        // Pre-image snapshot for rollback
        let pre_bytes = if full_path.is_file() {
            Some(std::fs::read(&full_path).map_err(|e| {
                OrionError::Io(std::io::Error::new(
                    e.kind(),
                    format!("cannot read existing file for undo snapshot: {e}"),
                ))
            })?)
        } else {
            None
        };

        let db = self.db.lock().await;
        let _ = record_undo_snapshot(db.conn(), "write_draft", &full_path, pre_bytes.as_deref())?;

        // Write content
        if let Some(parent) = full_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(&full_path, content.as_bytes()).map_err(|e| {
            OrionError::Io(std::io::Error::new(
                e.kind(),
                format!("failed writing draft to '{}': {e}", full_path.display()),
            ))
        })?;

        tracing::info!(path = %full_path.display(), "T1 draft written with undo snapshot");
        Ok(full_path)
    }

    /// Roll back an action from the undo journal.
    pub async fn rollback(&self, journal_id: &str) -> Result<PathBuf> {
        let db = self.db.lock().await;
        rollback_undo_entry(db.conn(), journal_id)
    }

    /// Query the recent audit log records.
    pub async fn audit_log(&self, limit: usize) -> Result<Vec<AuditRecord>> {
        let db = self.db.lock().await;
        list_recent_audits(db.conn(), limit)
    }

    /// Query the recent undo journal records.
    pub async fn undo_history(&self, limit: usize) -> Result<Vec<UndoRecord>> {
        let db = self.db.lock().await;
        list_recent_undos(db.conn(), limit)
    }
}
