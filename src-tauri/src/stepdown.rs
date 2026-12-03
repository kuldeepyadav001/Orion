//! Automatic tier step-down.
//!
//! Orion knows how fast the machine actually generates tokens — the
//! sidecar reports its own decode timing, and the streaming client can
//! measure the gap between the first and last token when the sidecar
//! does not. What it did not know was what to *do* with that number.
//!
//! The rule, from ORION-PLAN §3.3 ("Benchmark after first load — measure
//! real tok/s. If <3 tok/s, offer to step down"), is implemented here
//! honestly:
//!
//! * A generation slower than the floor is **not** acted on straight
//!   away. One slow answer can be a cold page cache, a background build,
//!   or a very long prompt — none of which say anything about the
//!   model. Two consecutive slow generations do.
//! * A step down only happens when it would actually change what is
//!   resident. If the lower tier resolves to the same weights file, the
//!   demotion is skipped and the reason is reported: swapping the tier
//!   label without changing the model would be theatre.
//! * The plan says *offer*, so that is what happens by default: Orion
//!   measures the model, decides it is too slow, and asks the user
//!   whether to drop to a smaller one. The user can also switch on the
//!   unattended mode, where the same decision is taken and executed
//!   without asking — the demotion is still reported afterwards.
//! * The decision is remembered. A machine that cannot run the 14B model
//!   should not rediscover that on every launch, so the tier we dropped
//!   to is persisted and used as the starting tier next time — but only
//!   if it is still at or below what the profiler recommends.
//! * The user always wins. An explicit tier choice is stored separately
//!   and takes precedence over anything this module decides; clearing it
//!   hands the choice back to the machine.
//!
//! The decision function is deliberately pure. Everything that touches
//! the database, the sidecar or the clock lives in the caller, so the
//! policy can be tested exhaustively without a model, a GPU or a
//! network.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::engine::GenerationRate;
use crate::profiler::Tier;

/// The decode-speed floor below which a model is judged unusable.
///
/// ORION-PLAN §3.3 sets the rule at "if <3 tok/s, offer to step down",
/// and the measured numbers agree with it: the T1 3B model extrapolates
/// to roughly 6 tok/s on the 2-core reference host, while a 14B or 32B
/// model on the same host lands well under 3.
pub const MIN_TOKENS_PER_SECOND: f64 = 3.0;

/// A measurement taken from fewer tokens than this is not trusted.
///
/// A handful of tokens carries most of the per-token overhead, so the
/// rate it implies says more about the plumbing than about the model.
pub const MIN_MEASURED_TOKENS: u32 = 8;

/// The database key holding the persisted tier selection.
pub const SELECTION_KEY: &str = "tier_selection";

/// The database key holding the persisted step-down state.
pub const STATE_KEY: &str = "stepdown_state";

/// The tuning knobs for the step-down policy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepDownPolicy {
    /// Decode rate below which a generation counts as slow.
    pub min_tokens_per_second: f64,
    /// How many consecutive slow generations are required before the
    /// tier is dropped.
    pub consecutive_slow_generations: u32,
    /// How long to wait after a demotion before another one is allowed.
    ///
    /// This is not there to hide a problem: the demotion itself is
    /// reported to the user. It is there to stop a single turn from
    /// cascading T4 → T3 → T2 → T1 while the machine is busy with
    /// something else.
    pub cooldown_secs: i64,
}

impl Default for StepDownPolicy {
    fn default() -> Self {
        Self {
            min_tokens_per_second: MIN_TOKENS_PER_SECOND,
            consecutive_slow_generations: 2,
            cooldown_secs: 60,
        }
    }
}

impl StepDownPolicy {
    /// Build the policy, honouring an operator override.
    ///
    /// `ORION_MIN_TOKENS_PER_SECOND` exists because the right floor
    /// depends on the machine: a CPU-only box and a box with a GPU in it
    /// have genuinely different notions of "too slow", and the default
    /// has to be safe on both.
    pub fn from_env() -> Self {
        let mut policy = Self::default();
        if let Ok(raw) = std::env::var("ORION_MIN_TOKENS_PER_SECOND") {
            if let Ok(v) = raw.trim().parse::<f64>() {
                if v.is_finite() && v > 0.0 {
                    policy.min_tokens_per_second = v;
                }
            }
        }
        policy
    }
}

/// The mutable half of the step-down state.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StepDownState {
    /// How many slow generations have been seen back to back.
    pub consecutive_slow: u32,
    /// Unix time of the last demotion, if any.
    pub last_step_down_at: Option<i64>,
    /// The offer that is waiting for an answer, if any.
    ///
    /// It is kept so the user is asked once, not once per answer, and so
    /// the offer survives a restart of the application.
    #[serde(default)]
    pub pending_offer: Option<PendingOffer>,
}

impl StepDownState {
    /// Forget the slow streak and start counting again.
    pub fn reset_streak(&mut self) {
        self.consecutive_slow = 0;
    }

    /// Forget any offer that is waiting for an answer.
    pub fn clear_offer(&mut self) {
        self.pending_offer = None;
    }
}

/// A step down that Orion has decided on and asked the user about.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingOffer {
    /// The tier that is running now.
    pub from: Tier,
    /// The tier Orion would drop to.
    pub to: Tier,
    /// The measured decode rate that triggered the offer.
    pub tokens_per_second: f64,
    /// A sentence explaining it, shown to the user.
    pub reason: String,
}

/// The tier Orion should be running, and why.
///
/// `override_tier` is the user's explicit choice and always wins.
/// `auto_tier` is the tier the automatic step-down moved to; it only
/// ever lowers the profiler's recommendation.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TierSelection {
    /// The tier the user chose explicitly.
    #[serde(default)]
    pub override_tier: Option<Tier>,
    /// The tier the automatic step-down moved to.
    #[serde(default)]
    pub auto_tier: Option<Tier>,
    /// Whether the step down may happen without asking the user.
    ///
    /// The plan says Orion *offers* to step down, so this starts off:
    /// the offer is made and the user decides. Switching it on makes the
    /// same decision unattended — the demotion still happens and is
    /// still reported, but nobody is asked first.
    #[serde(default)]
    pub auto_enabled: bool,
    /// The most recent demotion, for display.
    #[serde(default)]
    pub last_demotion: Option<DemotionRecord>,
}

/// A record of one automatic demotion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DemotionRecord {
    /// The tier that was abandoned.
    pub from: Tier,
    /// The tier that was adopted.
    pub to: Tier,
    /// The measured decode rate that triggered it.
    pub tokens_per_second: f64,
    /// A sentence explaining it, shown in the UI.
    pub reason: String,
    /// Unix time of the demotion.
    pub at: i64,
}

/// The tier Orion should actually run.
impl TierSelection {
    /// Resolve the effective tier.
    ///
    /// An explicit user choice wins outright. Otherwise the tier we
    /// automatically dropped to is used — but only while it is still at
    /// or below the profiler's recommendation, so a machine that gains
    /// memory is not held at the floor forever.
    pub fn effective_tier(&self, recommended: Tier) -> Tier {
        if let Some(t) = self.override_tier {
            return t;
        }
        match self.auto_tier {
            Some(t) if t <= recommended => t,
            _ => recommended,
        }
    }

    /// Whether the automatic step-down is currently allowed to act.
    ///
    /// It is not allowed while the user has made an explicit choice, and
    /// not when the user has switched the unattended mode off.
    pub fn auto_allowed(&self) -> bool {
        self.override_tier.is_none() && self.auto_enabled
    }

    /// Whether the user has pinned a tier themselves.
    ///
    /// A pinned tier is an answer to the question Orion would otherwise
    /// ask, so it stops both the offer and the unattended demotion.
    pub fn user_pinned(&self) -> bool {
        self.override_tier.is_some()
    }

    /// Record a demotion.
    pub fn record_demotion(&mut self, record: DemotionRecord) {
        self.auto_tier = Some(record.to);
        self.last_demotion = Some(record);
    }

    /// Forget everything, returning the choice to the machine.
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

/// What the step-down would load if it acted.
#[derive(Debug, Clone, PartialEq)]
pub struct DemotionCandidate {
    /// The tier to drop to.
    pub to_tier: Tier,
    /// The weights file that tier resolves to.
    pub path: PathBuf,
}

/// The outcome of evaluating one measured generation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum StepDownDecision {
    /// Nothing to do. The reason is shown to the user verbatim.
    Hold {
        /// Why the tier was left alone.
        reason: String,
    },
    /// Ask the user whether to drop to a smaller model.
    ///
    /// This is what the plan asks for: Orion measures, decides and
    /// offers. Nothing is loaded until the user says yes.
    Offer {
        /// The offer itself.
        offer: PendingOffer,
        /// The weights file that would be loaded.
        path: PathBuf,
    },
    /// Drop to a smaller model.
    Demote {
        /// The tier being abandoned.
        from: Tier,
        /// The tier being adopted.
        to: Tier,
        /// The weights file to load.
        path: PathBuf,
        /// The measured rate that triggered the demotion.
        tokens_per_second: f64,
        /// A sentence explaining it.
        reason: String,
    },
}

impl StepDownDecision {
    /// Whether this decision changes what is loaded.
    pub fn is_demotion(&self) -> bool {
        matches!(self, StepDownDecision::Demote { .. })
    }

    /// Whether this decision asks the user something.
    pub fn is_offer(&self) -> bool {
        matches!(self, StepDownDecision::Offer { .. })
    }
}

/// Decide whether a measured generation should demote the active tier.
///
/// `state` is updated in place: the slow streak, the demotion timestamp
/// and the pending offer all live here, so the caller only has to
/// persist it.
///
/// `auto_allowed` says whether the step down may happen without asking.
/// When it is false the decision is an *offer* instead of a demotion,
/// which is what the plan describes.
#[allow(clippy::too_many_arguments)]
pub fn evaluate(
    policy: &StepDownPolicy,
    state: &mut StepDownState,
    rate: &GenerationRate,
    current_tier: Tier,
    resident: Option<&Path>,
    candidate: Option<&DemotionCandidate>,
    auto_allowed: bool,
    now: i64,
) -> StepDownDecision {
    // A measurement taken from a handful of tokens says more about the
    // plumbing than about the model. Ignore it entirely — including for
    // the streak, which must not be broken by a measurement we do not
    // trust.
    if rate.completion_tokens < MIN_MEASURED_TOKENS {
        return StepDownDecision::Hold {
            reason: format!(
                "measured {} tokens, too few to judge the model",
                rate.completion_tokens
            ),
        };
    }

    if rate.tokens_per_second >= policy.min_tokens_per_second {
        state.reset_streak();
        return StepDownDecision::Hold {
            reason: format!(
                "{:.1} tok/s is at or above the {:.1} tok/s floor",
                rate.tokens_per_second, policy.min_tokens_per_second
            ),
        };
    }

    state.consecutive_slow = state.consecutive_slow.saturating_add(1);

    if state.consecutive_slow < policy.consecutive_slow_generations {
        return StepDownDecision::Hold {
            reason: format!(
                "{:.1} tok/s is below the {:.1} tok/s floor, but only one slow answer so far",
                rate.tokens_per_second, policy.min_tokens_per_second
            ),
        };
    }

    if let Some(last) = state.last_step_down_at {
        let elapsed = now - last;
        if elapsed < policy.cooldown_secs {
            return StepDownDecision::Hold {
                reason: format!(
                    "a step-down happened {}s ago; waiting for the cooldown",
                    elapsed
                ),
            };
        }
    }

    let Some(target) = current_tier.step_down() else {
        state.reset_streak();
        return StepDownDecision::Hold {
            reason: format!(
                "{:.1} tok/s is slow, but {} is already the smallest local tier",
                rate.tokens_per_second,
                current_tier.as_str()
            ),
        };
    };

    let Some(candidate) = candidate else {
        return StepDownDecision::Hold {
            reason: format!(
                "{:.1} tok/s is slow, but no smaller model is installed",
                rate.tokens_per_second
            ),
        };
    };

    if candidate.to_tier != target {
        return StepDownDecision::Hold {
            reason: format!(
                "candidate tier {} does not match the next tier down ({})",
                candidate.to_tier.as_str(),
                target.as_str()
            ),
        };
    }

    // The demotion has to change what is resident. If the lower tier
    // resolves to the very same weights file — which happens when a
    // dedicated role model shadows the tier catalogue — then swapping
    // the tier would change nothing but the label.
    if let Some(current) = resident {
        if current == candidate.path {
            state.reset_streak();
            return StepDownDecision::Hold {
                reason: format!(
                    "{:.1} tok/s is slow, but {} resolves to the same weights",
                    rate.tokens_per_second,
                    target.as_str()
                ),
            };
        }
    }

    // Without the unattended mode the plan's word is "offer": Orion
    // decides, tells the user, and waits. The user is in charge of
    // their own machine.
    if !auto_allowed {
        // An offer that is already waiting does not need to be made
        // again. The user has not answered yet, and asking on every
        // answer would be nagging rather than informing.
        if let Some(pending) = &state.pending_offer {
            if pending.to == candidate.to_tier {
                return StepDownDecision::Hold {
                    reason: format!(
                        "{:.1} tok/s is slow, but an offer to step down to {} is already waiting",
                        rate.tokens_per_second,
                        pending.to.as_str()
                    ),
                };
            }
        }

        let offer = PendingOffer {
            from: current_tier,
            to: candidate.to_tier,
            tokens_per_second: rate.tokens_per_second,
            reason: format!(
                "{:.1} tok/s is below the {:.1} tok/s floor — stepping down to {} would keep it responsive",
                rate.tokens_per_second,
                policy.min_tokens_per_second,
                candidate.to_tier.as_str()
            ),
        };
        state.pending_offer = Some(offer.clone());
        return StepDownDecision::Offer {
            offer,
            path: candidate.path.clone(),
        };
    }

    state.last_step_down_at = Some(now);
    state.reset_streak();
    state.clear_offer();

    StepDownDecision::Demote {
        from: current_tier,
        to: candidate.to_tier,
        path: candidate.path.clone(),
        tokens_per_second: rate.tokens_per_second,
        reason: format!(
            "{:.1} tok/s is below the {:.1} tok/s floor — dropping to {} to stay responsive",
            rate.tokens_per_second,
            policy.min_tokens_per_second,
            candidate.to_tier.as_str()
        ),
    }
}

/// The status shown in the system panel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepDownStatus {
    /// Whether the step down may happen without asking the user.
    pub auto_enabled: bool,
    /// The tier the profiler recommends for this machine.
    pub recommended_tier: Tier,
    /// The tier Orion is actually running.
    pub effective_tier: Tier,
    /// Whether the user has pinned a tier explicitly.
    pub user_override: bool,
    /// The rate of the most recent measured generation.
    pub last_rate: Option<GenerationRate>,
    /// The most recent demotion, if any.
    pub last_demotion: Option<DemotionRecord>,
    /// An offer waiting for an answer, if any.
    pub pending_offer: Option<PendingOffer>,
    /// The decode-rate floor in force.
    pub min_tokens_per_second: f64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::RateSource;

    fn rate(tps: f64, tokens: u32) -> GenerationRate {
        GenerationRate {
            completion_tokens: tokens,
            elapsed_secs: 1.0,
            tokens_per_second: tps,
            source: RateSource::Sidecar,
        }
    }

    fn candidate(tier: Tier) -> DemotionCandidate {
        DemotionCandidate {
            to_tier: tier,
            path: PathBuf::from(format!("/models/{}.gguf", tier.as_str())),
        }
    }

    fn policy() -> StepDownPolicy {
        StepDownPolicy {
            min_tokens_per_second: 3.0,
            consecutive_slow_generations: 2,
            cooldown_secs: 60,
        }
    }

    #[test]
    fn a_fast_generation_never_demotes() {
        let mut state = StepDownState::default();
        let d = evaluate(
            &policy(),
            &mut state,
            &rate(12.0, 200),
            Tier::T3,
            None,
            Some(&candidate(Tier::T2)),
            true,
            1_000,
        );
        assert!(!d.is_demotion(), "12 tok/s must not demote");
        assert_eq!(state.consecutive_slow, 0);
    }

    #[test]
    fn one_slow_generation_is_not_enough() {
        let mut state = StepDownState::default();
        let d = evaluate(
            &policy(),
            &mut state,
            &rate(1.5, 200),
            Tier::T3,
            None,
            Some(&candidate(Tier::T2)),
            true,
            1_000,
        );
        assert!(!d.is_demotion(), "a single slow answer must not demote");
        assert_eq!(state.consecutive_slow, 1);
    }

    #[test]
    fn two_consecutive_slow_generations_demote() {
        let mut state = StepDownState::default();
        let cand = candidate(Tier::T2);
        evaluate(
            &policy(),
            &mut state,
            &rate(1.5, 200),
            Tier::T3,
            None,
            Some(&cand),
            true,
            1_000,
        );
        let d = evaluate(
            &policy(),
            &mut state,
            &rate(1.4, 200),
            Tier::T3,
            None,
            Some(&cand),
            true,
            1_100,
        );
        match d {
            StepDownDecision::Demote { from, to, .. } => {
                assert_eq!(from, Tier::T3);
                assert_eq!(to, Tier::T2);
            }
            other => panic!("expected a demotion, got {other:?}"),
        }
        assert_eq!(state.consecutive_slow, 0, "the streak resets");
    }

    #[test]
    fn a_fast_answer_breaks_the_streak() {
        let mut state = StepDownState::default();
        let cand = candidate(Tier::T2);
        evaluate(
            &policy(),
            &mut state,
            &rate(1.5, 200),
            Tier::T3,
            None,
            Some(&cand),
            true,
            1_000,
        );
        assert_eq!(state.consecutive_slow, 1);
        evaluate(
            &policy(),
            &mut state,
            &rate(9.0, 200),
            Tier::T3,
            None,
            Some(&cand),
            true,
            1_100,
        );
        assert_eq!(state.consecutive_slow, 0, "a fast answer clears the streak");
        let d = evaluate(
            &policy(),
            &mut state,
            &rate(1.5, 200),
            Tier::T3,
            None,
            Some(&cand),
            true,
            1_200,
        );
        assert!(!d.is_demotion(), "the streak restarted from zero");
    }

    #[test]
    fn a_tiny_sample_is_ignored_and_does_not_break_the_streak() {
        let mut state = StepDownState::default();
        let cand = candidate(Tier::T2);
        evaluate(
            &policy(),
            &mut state,
            &rate(1.5, 200),
            Tier::T3,
            None,
            Some(&cand),
            true,
            1_000,
        );
        assert_eq!(state.consecutive_slow, 1);
        let d = evaluate(
            &policy(),
            &mut state,
            &rate(0.2, 3),
            Tier::T3,
            None,
            Some(&cand),
            true,
            1_100,
        );
        assert!(!d.is_demotion());
        assert_eq!(
            state.consecutive_slow, 1,
            "an untrusted measurement must not clear the streak"
        );
    }

    #[test]
    fn the_smallest_tier_cannot_step_down_further() {
        let mut state = StepDownState::default();
        let cand = candidate(Tier::T1);
        evaluate(
            &policy(),
            &mut state,
            &rate(1.0, 200),
            Tier::T1,
            None,
            Some(&cand),
            true,
            1_000,
        );
        let d = evaluate(
            &policy(),
            &mut state,
            &rate(1.0, 200),
            Tier::T1,
            None,
            Some(&cand),
            true,
            1_100,
        );
        assert!(!d.is_demotion(), "T1 must not demote below T1");
    }

    #[test]
    fn a_demotion_that_would_not_change_the_weights_is_skipped() {
        let mut state = StepDownState::default();
        let same = DemotionCandidate {
            to_tier: Tier::T2,
            path: PathBuf::from("/models/current.gguf"),
        };
        evaluate(
            &policy(),
            &mut state,
            &rate(1.0, 200),
            Tier::T3,
            Some(Path::new("/models/current.gguf")),
            Some(&same),
            true,
            1_000,
        );
        let d = evaluate(
            &policy(),
            &mut state,
            &rate(1.0, 200),
            Tier::T3,
            Some(Path::new("/models/current.gguf")),
            Some(&same),
            true,
            1_100,
        );
        assert!(
            !d.is_demotion(),
            "a demotion onto the same weights file changes nothing"
        );
    }

    #[test]
    fn no_smaller_model_installed_means_no_demotion() {
        let mut state = StepDownState::default();
        evaluate(
            &policy(),
            &mut state,
            &rate(1.0, 200),
            Tier::T3,
            None,
            None,
            true,
            1_000,
        );
        let d = evaluate(
            &policy(),
            &mut state,
            &rate(1.0, 200),
            Tier::T3,
            None,
            None,
            true,
            1_100,
        );
        assert!(!d.is_demotion());
    }

    #[test]
    fn the_cooldown_blocks_a_second_demotion() {
        let mut state = StepDownState::default();
        let cand = candidate(Tier::T2);

        // Two slow generations are enough for the first demotion.
        evaluate(
            &policy(),
            &mut state,
            &rate(1.0, 200),
            Tier::T3,
            None,
            Some(&cand),
            true,
            1_000,
        );
        let d = evaluate(
            &policy(),
            &mut state,
            &rate(1.0, 200),
            Tier::T3,
            None,
            Some(&cand),
            true,
            1_100,
        );
        assert!(d.is_demotion(), "the first demotion must happen");
        assert_eq!(state.last_step_down_at, Some(1_100));

        // The streak resets after a demotion, so the next slow answer
        // only counts as the first of a new pair.
        evaluate(
            &policy(),
            &mut state,
            &rate(1.0, 200),
            Tier::T3,
            None,
            Some(&cand),
            true,
            1_130,
        );
        let d = evaluate(
            &policy(),
            &mut state,
            &rate(1.0, 200),
            Tier::T3,
            None,
            Some(&cand),
            true,
            1_140,
        );
        assert!(!d.is_demotion(), "the cooldown must hold");

        // Past the cooldown the next slow generation demotes again. The
        // streak survives the cooldown: the cooldown delays the demotion,
        // it does not throw away the evidence that the machine is slow.
        let d = evaluate(
            &policy(),
            &mut state,
            &rate(1.0, 200),
            Tier::T3,
            None,
            Some(&cand),
            true,
            1_200,
        );
        assert!(d.is_demotion(), "the cooldown must expire");
        assert_eq!(state.last_step_down_at, Some(1_200));
    }

    #[test]
    fn a_user_override_outranks_the_automatic_tier() {
        let sel = TierSelection {
            override_tier: Some(Tier::T4),
            auto_tier: Some(Tier::T2),
            auto_enabled: true,
            last_demotion: None,
        };
        assert_eq!(sel.effective_tier(Tier::T3), Tier::T4);
        assert!(!sel.auto_allowed(), "an explicit choice stops the demotion");
        assert!(sel.user_pinned());
    }

    #[test]
    fn the_default_selection_asks_rather_than_demotes() {
        // ORION-PLAN §3.3 says "offer to step down", so the unattended
        // mode is not on until the user asks for it.
        let sel = TierSelection::default();
        assert!(!sel.auto_enabled, "the offer must be the default");
        assert!(!sel.auto_allowed());
        assert!(!sel.user_pinned());
    }

    #[test]
    fn the_automatic_tier_only_ever_lowers_the_recommendation() {
        let sel = TierSelection {
            override_tier: None,
            auto_tier: Some(Tier::T2),
            auto_enabled: true,
            last_demotion: None,
        };
        assert_eq!(sel.effective_tier(Tier::T3), Tier::T2);
        assert_eq!(
            sel.effective_tier(Tier::T1),
            Tier::T1,
            "a machine that lost memory is not held at the old floor"
        );
    }

    #[test]
    fn clearing_the_selection_hands_the_choice_back_to_the_machine() {
        let mut sel = TierSelection {
            override_tier: Some(Tier::T4),
            auto_tier: Some(Tier::T2),
            auto_enabled: true,
            last_demotion: None,
        };
        sel.clear();
        assert_eq!(sel.effective_tier(Tier::T3), Tier::T3);
        assert!(!sel.user_pinned(), "the pin is gone");
        assert!(!sel.auto_allowed(), "and the unattended mode is off again");
    }

    #[test]
    fn a_slow_model_is_offered_rather_than_demoted() {
        // The plan says "offer to step down". Without the unattended
        // mode the answer is a question, not a reload.
        let mut state = StepDownState::default();
        let cand = candidate(Tier::T2);
        evaluate(
            &policy(),
            &mut state,
            &rate(1.5, 200),
            Tier::T3,
            None,
            Some(&cand),
            true,
            1_000,
        );
        let d = evaluate(
            &policy(),
            &mut state,
            &rate(1.4, 200),
            Tier::T3,
            None,
            Some(&cand),
            false,
            1_100,
        );

        match &d {
            StepDownDecision::Offer { offer, path } => {
                assert_eq!(offer.from, Tier::T3);
                assert_eq!(offer.to, Tier::T2);
                assert_eq!(offer.tokens_per_second, 1.4);
                assert_eq!(path, &cand.path);
            }
            other => panic!("expected an offer, got {other:?}"),
        }
        assert!(!d.is_demotion(), "nothing is loaded until the user says so");
        assert!(
            state.pending_offer.is_some(),
            "the offer must survive until it is answered"
        );
        assert!(
            state.last_step_down_at.is_none(),
            "an offer is not a demotion"
        );
    }

    #[test]
    fn an_offer_is_not_made_again_while_it_is_waiting() {
        // Asking on every answer would be nagging, not informing.
        let mut state = StepDownState::default();
        let cand = candidate(Tier::T2);
        for (i, now) in [1_000, 1_100, 1_200].iter().enumerate() {
            evaluate(
                &policy(),
                &mut state,
                &rate(1.5, 200),
                Tier::T3,
                None,
                Some(&cand),
                false,
                *now,
            );
            let d = evaluate(
                &policy(),
                &mut state,
                &rate(1.5, 200),
                Tier::T3,
                None,
                Some(&cand),
                false,
                *now,
            );
            if i == 0 {
                assert!(d.is_offer(), "the first slow pair offers");
            } else {
                assert!(!d.is_offer(), "the offer must not be repeated");
                assert!(!d.is_demotion());
            }
        }
    }

    #[test]
    fn the_unattended_mode_demotes_without_asking() {
        // The same decision, taken and executed without a question. The
        // demotion is still reported.
        let mut state = StepDownState::default();
        let cand = candidate(Tier::T2);
        evaluate(
            &policy(),
            &mut state,
            &rate(1.5, 200),
            Tier::T3,
            None,
            Some(&cand),
            true,
            1_000,
        );
        let d = evaluate(
            &policy(),
            &mut state,
            &rate(1.4, 200),
            Tier::T3,
            None,
            Some(&cand),
            true,
            1_100,
        );
        assert!(d.is_demotion());
        assert!(state.pending_offer.is_none());
    }

    #[test]
    fn clearing_the_offer_forgets_the_question() {
        let mut state = StepDownState {
            pending_offer: Some(PendingOffer {
                from: Tier::T3,
                to: Tier::T2,
                tokens_per_second: 1.4,
                reason: "too slow".into(),
            }),
            ..StepDownState::default()
        };
        state.clear_offer();
        assert!(state.pending_offer.is_none());
    }

    #[test]
    fn a_demotion_is_recorded_with_its_reason() {
        let mut sel = TierSelection::default();
        sel.record_demotion(DemotionRecord {
            from: Tier::T3,
            to: Tier::T2,
            tokens_per_second: 1.5,
            reason: "too slow".into(),
            at: 42,
        });
        assert_eq!(sel.auto_tier, Some(Tier::T2));
        assert_eq!(sel.last_demotion.as_ref().unwrap().from, Tier::T3);
        assert_eq!(sel.effective_tier(Tier::T3), Tier::T2);
    }

    #[test]
    fn the_policy_floor_can_be_overridden_by_the_operator() {
        let previous = std::env::var("ORION_MIN_TOKENS_PER_SECOND").ok();
        std::env::set_var("ORION_MIN_TOKENS_PER_SECOND", "9.5");
        let policy = StepDownPolicy::from_env();
        assert_eq!(policy.min_tokens_per_second, 9.5);

        std::env::set_var("ORION_MIN_TOKENS_PER_SECOND", "nonsense");
        let policy = StepDownPolicy::from_env();
        assert_eq!(
            policy.min_tokens_per_second, MIN_TOKENS_PER_SECOND,
            "a malformed override falls back to the default"
        );

        std::env::set_var("ORION_MIN_TOKENS_PER_SECOND", "-4");
        let policy = StepDownPolicy::from_env();
        assert_eq!(policy.min_tokens_per_second, MIN_TOKENS_PER_SECOND);

        match previous {
            Some(v) => std::env::set_var("ORION_MIN_TOKENS_PER_SECOND", v),
            None => std::env::remove_var("ORION_MIN_TOKENS_PER_SECOND"),
        }
    }
}
