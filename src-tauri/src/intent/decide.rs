//! The intent step, end to end.
//!
//! # THE ORDER MATTERS
//!
//! Each layer is cheap, and each one can only stop an action:
//!
//! ```text
//!   1. VETO     conversation shape?         → Chat   (no model, no I/O)
//!   2. GATE     near any known command?      → Chat   (embeddings)
//!   3. RESOLVE  the model fills the slots   → Chat   (model, confidence floor)
//!   4. CAPABILITY  allowlist, slot mapping  → Steps | Answer | Refusal
//! ```
//!
//! The cheapest layer runs first. A sentence shaped like a question is
//! answered by the model as a question and never reaches the embedding
//! sidecar or the intent model at all.
//!
//! # WHY THE MODEL IS REQUIRED
//!
//! If the model is not running, the answer is Chat. Not "try anyway",
//! not "fall back to a keyword match" — Chat. The keyword matcher is
//! exactly what this phase replaces, and putting it back as a fallback
//! would put back every defect it had. A sentence that the model cannot
//! read is a sentence Orion does not act on.

use std::future::Future;
use std::pin::Pin;

use crate::documents::EmbedService;

use super::capability::{resolve, Resolved};
use super::gate;
use super::veto;
use super::{Capability, Intent};

/// A boxed future, so the trait stays object-safe enough to be used
/// wherever it is needed.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The thing that reads a sentence and says what it wants.
///
/// The real implementation is the local model. A test implementation is a
/// fixed answer, which is what makes the pipeline testable without a
/// running inference server.
pub trait IntentModel: Send + Sync {
    /// Read the message and say what the user wants.
    ///
    /// The model may pick any capability, but a model that has nothing
    /// to say returns `None`.
    ///
    /// The gate's ranking is deliberately not passed in. The gate's job
    /// is the decision — is this anywhere near a command — and the
    /// model's job is the meaning. Passing the ranking to the model
    /// made the model's answers worse; the measurement is in
    /// `resolve::messages`.
    fn classify<'a>(&'a self, message: &'a str) -> BoxFuture<'a, Option<Capability>>;
}

/// Work out what the user wants.
///
/// The only way this returns a capability is if every layer agreed. If
/// any layer is unsure, the answer is Chat.
pub async fn decide<M: IntentModel>(model: &M, embed: &EmbedService, message: &str) -> Intent {
    // 1. Veto. Conversation-shaped sentences never get further.
    if veto::is_ordinary_conversation(message) {
        return Intent::Chat;
    }

    // 2. Gate. When the embedding sidecar is up, it says whether the
    // sentence is anywhere near a command. When it is down, it has no
    // opinion, and the model is asked directly — the model is a semantic
    // matcher too, and a better one than the gate.
    let candidates = gate::candidates(embed, message).await;
    if let Some(candidates) = &candidates {
        if !candidates.clears_floor() {
            return Intent::Chat;
        }
    }

    // 3. Resolve. The model fills in the slots.
    //
    // The gate's ranking is not passed on. The gate has already done
    // its job — it decided the sentence is worth asking about — and the
    // ranking in the prompt only made the model's answers worse.
    match model.classify(message).await {
        Some(capability) => Intent::Capability(capability),
        None => Intent::Chat,
    }
}

/// Work out what the user wants, and turn it into something to run.
///
/// This is the whole of the intent step as the chat path uses it:
///
/// * `Chat` — nothing happens on the computer.
/// * `Steps` — a plan for the broker to price and the executor to run.
/// * `Answer` — a reply the chat path can send straight back.
/// * `Refusal` — a reply the chat path can send straight back.
pub async fn plan<M: IntentModel>(model: &M, embed: &EmbedService, message: &str) -> Outcome {
    match decide(model, embed, message).await {
        Intent::Chat => Outcome::Chat,
        // The model names the target; the mapping works out whether that
        // target is an application or a folder. See `capability::correct_target`.
        Intent::Capability(capability) => {
            let capability = crate::intent::capability::correct_target(capability);
            match resolve(&capability) {
                Resolved::Steps(steps) => Outcome::Steps { steps, capability },
                Resolved::Search { query } => Outcome::Search { query, capability },
                Resolved::Answer(answer) => Outcome::Answer { answer, capability },
                Resolved::Refusal(reason) => Outcome::Refusal { reason, capability },
            }
        }
    }
}

/// What the intent step produced.
#[derive(Debug, Clone)]
pub enum Outcome {
    /// Ordinary conversation. The message goes to the model as a normal
    /// turn and nothing happens on the computer.
    Chat,
    /// A plan for the broker.
    Steps {
        steps: Vec<crate::broker::tier::CapabilityStep>,
        capability: Capability,
    },
    /// A web search the chat path answers from.
    Search {
        query: String,
        capability: Capability,
    },
    /// An answer that needs no action.
    Answer {
        answer: String,
        capability: Capability,
    },
    /// A refusal that needs no action.
    Refusal {
        reason: String,
        capability: Capability,
    },
}

impl Outcome {
    /// True when the outcome would change the computer.
    pub fn changes_the_computer(&self) -> bool {
        matches!(self, Self::Steps { .. })
    }

    /// The reply the chat path sends when nothing needs to run.
    pub fn direct_answer(&self) -> Option<&str> {
        match self {
            Self::Answer { answer, .. } => Some(answer),
            Self::Refusal { reason, .. } => Some(reason),
            Self::Chat | Self::Steps { .. } | Self::Search { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::intent::CapabilityKind;
    use std::sync::Mutex;

    /// A model that always gives the same answer.
    struct Fixed(Option<Capability>);

    impl IntentModel for Fixed {
        fn classify<'a>(&'a self, _message: &'a str) -> BoxFuture<'a, Option<Capability>> {
            let answer = self.0.clone();
            Box::pin(async move { answer })
        }
    }

    /// A model that records the messages it was asked about, and answers
    /// with a fixed reply.
    struct Recording {
        seen: Mutex<Vec<String>>,
        answer: Option<Capability>,
    }

    impl IntentModel for Recording {
        fn classify<'a>(&'a self, message: &'a str) -> BoxFuture<'a, Option<Capability>> {
            self.seen.lock().unwrap().push(message.to_string());
            let answer = self.answer.clone();
            Box::pin(async move { answer })
        }
    }

    fn capability(kind: CapabilityKind, target: Option<&str>, text: Option<&str>) -> Capability {
        Capability {
            kind,
            target: target.map(|t| t.to_string()),
            text: text.map(|t| t.to_string()),
            confidence: 0.95,
            reason: "test".into(),
        }
    }

    /// The seven ordinary sentences from the assessment. Not one of them
    /// may reach the model, because reaching the model is the first step
    /// towards acting on one.
    #[test]
    fn ordinary_sentences_never_reach_the_model() {
        let model = Recording {
            seen: Mutex::new(Vec::new()),
            answer: Some(capability(
                CapabilityKind::LaunchApp,
                Some("calculator"),
                None,
            )),
        };

        let sentences = [
            "explain how a calculator works",
            "the calc function in my code is wrong",
            "show me the documents",
            "what is a file manager used for",
            "tell me about the terminal in Linux",
            "can you explain what a file explorer does",
            "summarize the downloads folder contents",
        ];

        let embed = EmbedService::new();
        for sentence in sentences {
            let intent = futures_block_on(decide(&model, &embed, sentence));
            assert_eq!(
                intent,
                Intent::Chat,
                "'{sentence}' must be treated as conversation"
            );
        }

        assert!(
            model.seen.lock().unwrap().is_empty(),
            "the model was asked about an ordinary sentence"
        );
    }

    /// The three real commands from the same list. They must reach the
    /// model, and the model's answer must survive.
    #[test]
    fn real_commands_reach_the_model() {
        let model = Recording {
            seen: Mutex::new(Vec::new()),
            answer: Some(capability(
                CapabilityKind::LaunchApp,
                Some("file manager"),
                None,
            )),
        };

        let embed = EmbedService::new();
        let intent = futures_block_on(decide(&model, &embed, "open the file manager"));
        assert!(matches!(intent, Intent::Capability(_)));

        assert_eq!(model.seen.lock().unwrap().len(), 1);
    }

    /// A model that cannot answer means Chat. Never a guess.
    #[test]
    fn a_model_that_cannot_answer_means_chat() {
        let model = Fixed(None);
        let embed = EmbedService::new();
        let intent = futures_block_on(decide(&model, &embed, "open the file manager"));
        assert_eq!(intent, Intent::Chat);
    }

    /// A web search is answered from the results, not by opening a browser.
    #[test]
    fn a_web_search_is_a_search() {
        let model = Fixed(Some(capability(
            CapabilityKind::SearchWeb,
            None,
            Some("rust programming"),
        )));
        let embed = EmbedService::new();
        let outcome = futures_block_on(plan(&model, &embed, "search the web for rust programming"));
        match outcome {
            Outcome::Search { query, .. } => assert_eq!(query, "rust programming"),
            other => panic!("expected a search, got {other:?}"),
        }
    }

    /// A resolved capability becomes steps, an answer, or a refusal.
    #[test]
    fn a_capability_becomes_steps_or_a_reply() {
        let embed = EmbedService::new();

        let model = Fixed(Some(capability(
            CapabilityKind::LaunchApp,
            Some("notepad"),
            None,
        )));
        let outcome = futures_block_on(plan(&model, &embed, "open notepad"));
        assert!(outcome.changes_the_computer());

        let model = Fixed(Some(capability(
            CapabilityKind::Calculate,
            None,
            Some("10 + 5 * 2"),
        )));
        let outcome = futures_block_on(plan(&model, &embed, "10 + 5 * 2"));
        assert!(!outcome.changes_the_computer());
        assert!(outcome.direct_answer().unwrap().contains("20"));

        let model = Fixed(Some(capability(
            CapabilityKind::LaunchApp,
            Some("curl"),
            None,
        )));
        let outcome = futures_block_on(plan(&model, &embed, "open curl"));
        assert!(!outcome.changes_the_computer());
        assert!(outcome.direct_answer().unwrap().contains("allowlist"));
    }

    /// A refused capability must not reach the executor. The plan is empty
    /// and there is nothing to authorise.
    #[test]
    fn a_refusal_produces_no_steps() {
        let model = Fixed(Some(capability(
            CapabilityKind::LaunchApp,
            Some("curl"),
            None,
        )));
        let embed = EmbedService::new();
        let outcome = futures_block_on(plan(&model, &embed, "open curl"));
        match outcome {
            Outcome::Refusal { .. } => {}
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    /// A minimal blocking executor, so the test does not need a runtime.
    fn futures_block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime")
            .block_on(future)
    }
}
