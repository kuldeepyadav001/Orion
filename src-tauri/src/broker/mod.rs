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
pub use tier::{ActionKind, CapabilityStep, CapabilityTier, DesktopActionStep};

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

/// The outcome of evaluating a *plan* through the broker.
///
/// # WHY A PLAN HAS ITS OWN VERDICT
///
/// The product decision is that every step of a multi-step command is
/// approved separately. A plan priced as one action gets one prompt, and
/// the user approves the whole workflow in one go — which is exactly the
/// thing the decision rules out. A destructive step cannot hide behind a
/// harmless one when each step is put to the user on its own.
///
/// So a plan is evaluated step by step, and the first step is what waits
/// for the user. The rest are issued one at a time as each step is
/// approved and run.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PlanEvaluation {
    /// Every step is authorised and can run as one action.
    Allowed { action: ActionKind },
    /// The first step needs the user's approval.
    RequiresApproval {
        /// The ticket for this step.
        ticket_id: String,
        /// The tier of this step.
        tier: CapabilityTier,
        /// The prompt for this step.
        prompt: String,
        /// Which step this is, counting from zero.
        step_index: usize,
        /// How many steps the plan has.
        step_count: usize,
    },
    /// Permanently blocked or domain security violation.
    Blocked { reason: String },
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
    /// One step of a multi-step plan ran, and the next step needs the
    /// user's approval.
    ///
    /// A plan is not approved in one go. Each step is put to the user on
    /// its own, and this is what says "that one is done, here is the
    /// next".
    StepApproved {
        /// What the step reported.
        result: String,
        /// The ticket for the next step.
        ticket_id: String,
        /// The tier of the next step.
        tier: String,
        /// The prompt for the next step.
        prompt: String,
    },
}

/// The centralized Capability Broker coordinating security rules across Orion.
pub struct CapabilityBroker {
    db: Arc<Mutex<Db>>,
    workspace_root: PathBuf,
    tickets: Mutex<HashMap<String, TicketEntry>>,
    /// The plans being approved one step at a time.
    plans: Mutex<HashMap<String, PlanSession>>,
}

/// A ticket plus the moment it stops being claimable.
struct TicketEntry {
    ticket: ConfirmationTicket,
    expires_at: chrono::DateTime<Utc>,
    /// The plan this ticket is one step of, when it is one.
    plan: Option<PlanRef>,
}

/// Which plan a ticket belongs to, and which step of it.
#[derive(Debug, Clone)]
struct PlanRef {
    plan_id: String,
    /// The step this ticket authorises, counting from zero.
    step_index: usize,
}

/// A plan whose steps are being approved one at a time.
#[derive(Debug, Clone)]
struct PlanSession {
    /// The steps that have not been approved yet.
    remaining: Vec<crate::broker::tier::CapabilityStep>,
    /// The step the next ticket will authorise.
    next_index: usize,
    /// The total number of steps in the plan.
    total: usize,
    /// Set when the user declined, so no further step is ever issued.
    cancelled: bool,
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
            plans: Mutex::new(HashMap::new()),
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
            self.tickets.lock().await.insert(
                ticket_id.clone(),
                TicketEntry {
                    ticket,
                    expires_at,
                    plan: None,
                },
            );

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

    /// Evaluate a plan, one step at a time.
    ///
    /// # WHY THIS EXISTS
    ///
    /// A plan priced as one action gets one prompt. The user approves the
    /// whole workflow in a single yes, and a destructive step can hide
    /// behind a harmless one — the prompt names every step, but the
    /// answer is about the whole thing.
    ///
    /// The product decision is that every step of a multi-step command is
    /// checked *and approved* separately. So a plan is taken apart here:
    /// each step is tiered on its own, the first step is what waits for
    /// the user, and the next step is only issued once the previous one
    /// has been approved and run.
    ///
    /// A single-step plan is not a multi-step plan, so it is priced the
    /// ordinary way — it is one action and gets one verdict.
    pub async fn evaluate_plan(
        &self,
        directive: &Directive,
        steps: Vec<crate::broker::tier::CapabilityStep>,
    ) -> Result<PlanEvaluation> {
        // An empty plan does nothing, and is not an authorisation to do
        // anything.
        if steps.is_empty() {
            return Ok(PlanEvaluation::Blocked {
                reason: "the plan has no steps".to_string(),
            });
        }

        // The domain boundary applies to the whole plan, exactly as it
        // applies to a single action.
        let domain = directive.source.domain();
        if !directive.source.is_trusted() {
            let reason = format!(
                "untrusted domain source ({}) attempted to invoke a multi-step plan",
                directive.source.domain()
            );
            let db = self.db.lock().await;
            log_audit(
                db.conn(),
                domain,
                "multi-step plan",
                "multi-step plan",
                CapabilityTier::T3System,
                AuditDecision::Rejected,
                &reason,
            )?;
            return Ok(PlanEvaluation::Blocked { reason });
        }

        // Every step is tiered on its own, and a blocked step blocks the
        // whole plan. There is no such thing as a plan with one forbidden
        // step in it.
        let mut highest = CapabilityTier::T0Read;
        for step in &steps {
            let action = step.to_action_kind();
            let tier = action.default_tier();
            if tier.is_blocked() {
                let reason = format!(
                    "'{}' is permanently blocked by security policy",
                    action.target_summary()
                );
                let db = self.db.lock().await;
                log_audit(
                    db.conn(),
                    domain,
                    &action.target_summary(),
                    &action.target_summary(),
                    tier,
                    AuditDecision::Denied,
                    &reason,
                )?;
                return Ok(PlanEvaluation::Blocked { reason });
            }
            highest = highest.max(tier);
        }

        // One step is one action. It is priced the ordinary way.
        if steps.len() == 1 {
            let action = ActionKind::Plan { steps };
            return match self.evaluate(directive, action).await? {
                EvaluationResult::Allowed { action } => Ok(PlanEvaluation::Allowed { action }),
                EvaluationResult::RequiresConfirmation {
                    ticket_id,
                    tier,
                    prompt,
                } => Ok(PlanEvaluation::RequiresApproval {
                    ticket_id,
                    tier,
                    prompt,
                    step_index: 0,
                    step_count: 1,
                }),
                EvaluationResult::Blocked { reason } => Ok(PlanEvaluation::Blocked { reason }),
            };
        }

        // A multi-step plan. The steps are held, and the first one waits
        // for the user.
        let plan_id = uuid::Uuid::new_v4().to_string();
        let total = steps.len();
        {
            let mut plans = self.plans.lock().await;
            plans.insert(
                plan_id.clone(),
                PlanSession {
                    remaining: steps.clone(),
                    next_index: 0,
                    total,
                    cancelled: false,
                },
            );
        }

        let (ticket_id, tier, prompt) = self
            .issue_step_ticket(&plan_id, 0, total, &steps[0])
            .await?;

        let db = self.db.lock().await;
        log_audit(
            db.conn(),
            domain,
            "multi-step plan",
            "multi-step plan",
            highest,
            AuditDecision::Confirmed,
            "held pending explicit user confirmation of each step",
        )?;

        Ok(PlanEvaluation::RequiresApproval {
            ticket_id,
            tier,
            prompt,
            step_index: 0,
            step_count: total,
        })
    }

    /// Issue the ticket for one step of a plan.
    ///
    /// The ticket holds the step itself, not the plan, so a claim runs one
    /// step and one step only.
    async fn issue_step_ticket(
        &self,
        plan_id: &str,
        step_index: usize,
        step_count: usize,
        step: &crate::broker::tier::CapabilityStep,
    ) -> Result<(String, CapabilityTier, String)> {
        let action = step.to_action_kind();
        let tier = action.default_tier();
        let ticket_id = uuid::Uuid::new_v4().to_string();
        let now = Utc::now();
        let expires_at = now + Duration::seconds(TICKET_TTL_SECS);

        // The prompt names the step and says where it sits in the plan,
        // so the user knows there are more to come.
        let prompt = format!(
            "Step {} of {}:\n\n{}",
            step_index + 1,
            step_count,
            action.confirmation_prompt()
        );

        let ticket = ConfirmationTicket {
            id: ticket_id.clone(),
            action,
            tier,
            prompt: prompt.clone(),
            created_at: now.to_rfc3339(),
            expires_at: expires_at.to_rfc3339(),
            state: TicketState::Pending,
        };

        self.tickets.lock().await.insert(
            ticket_id.clone(),
            TicketEntry {
                ticket,
                expires_at,
                plan: Some(PlanRef {
                    plan_id: plan_id.to_string(),
                    step_index,
                }),
            },
        );

        Ok((ticket_id, tier, prompt))
    }

    /// The next step of a plan, once the current one has been run.
    ///
    /// Returns `None` when the plan is finished, when the user declined,
    /// or when there is no such plan.
    pub async fn next_plan_step(
        &self,
        ticket_id: &str,
    ) -> Result<Option<(String, CapabilityTier, String)>> {
        let plan_ref = {
            let map = self.tickets.lock().await;
            map.get(ticket_id).and_then(|e| e.plan.clone())
        };
        let Some(plan_ref) = plan_ref else {
            return Ok(None);
        };

        let next_step = {
            let mut plans = self.plans.lock().await;
            let Some(session) = plans.get_mut(&plan_ref.plan_id) else {
                return Ok(None);
            };
            if session.cancelled {
                return Ok(None);
            }
            // The step this ticket authorised is the one that has just
            // run, so the next one is the one after it.
            let index = plan_ref.step_index + 1;
            if index >= session.total {
                session.remaining.clear();
                return Ok(None);
            }
            let step = session.remaining[index].clone();
            session.next_index = index;
            step
        };

        let total = {
            let plans = self.plans.lock().await;
            plans.get(&plan_ref.plan_id).map(|s| s.total).unwrap_or(0)
        };

        let (ticket_id, tier, prompt) = self
            .issue_step_ticket(
                &plan_ref.plan_id,
                plan_ref.step_index + 1,
                total,
                &next_step,
            )
            .await?;

        Ok(Some((ticket_id, tier, prompt)))
    }

    /// Cancel a plan, so no further step is ever issued.
    pub async fn cancel_plan(&self, ticket_id: &str) {
        let plan_ref = {
            let map = self.tickets.lock().await;
            map.get(ticket_id).and_then(|e| e.plan.clone())
        };
        let Some(plan_ref) = plan_ref else {
            return;
        };
        let mut plans = self.plans.lock().await;
        if let Some(session) = plans.get_mut(&plan_ref.plan_id) {
            session.cancelled = true;
            session.remaining.clear();
        }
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
        // The ticket lock is taken and released around each step. Holding
        // it across `cancel_plan` — which asks for it again — would
        // deadlock the whole broker.
        let summary;
        let tier;
        {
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
            summary = entry.ticket.action.target_summary();
            tier = entry.ticket.tier;
        }

        {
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
        }

        // Declining one step of a plan declines the rest of it. Nothing
        // after this point runs.
        self.cancel_plan(ticket_id).await;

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
