//! The second layer: which capability could this sentence be?
//!
//! # HOW IT WORKS
//!
//! The embedding model embeds the user's sentence, the command examples
//! and the conversation examples. The sentence is compared with both
//! corpora, and the closer one says what the sentence is.
//!
//! Three numbers come out of it:
//!
//! * the **best command score** — how close the sentence is to a request,
//! * the **best conversation score** — how close it is to ordinary talk,
//! * the **margin** — the difference between them.
//!
//! # WHY THE MARGIN AND NOT A FLOOR
//!
//! The first version of this asked "is the sentence close enough to a
//! command?" and used an absolute floor. The measurement killed it. With
//! bge-small, *every* sentence scored between 0.65 and 0.86 against the
//! command examples — ordinary sentences included:
//
//! ```text
//!   "explain how a calculator works"   0.763
//!   "open the file manager"            0.840
//! ```
//!
//! There is no threshold between 0.763 and 0.840. The ordinary sentences
//! are simply close to the command examples too, because they talk about
//! the same things.
//!
//! The margin is what separates them. Against a conversation corpus the
//! same sentences come out the other way, and on held-out sentences —
//! none of the assessment sentences appearing word for word, and the
//! conversation corpus written differently from the production one — the
//! separation was clean:
//!
//! ```text
//!   ordinary sentences   margin -0.260 .. -0.012
//!   real commands        margin +0.067 .. +0.133
//! ```
//!
//! `scripts/measure-intent-gate.py` reproduces the measurement.
//!
//! # THE FIRST VERSION OF THE CONVERSATION CORPUS WAS QUESTIONS ONLY
//!
//! That is worth recording, because it is the kind of mistake a
//! measurement catches and a review does not. With a corpus of questions
//! and nothing else, "the weather in Tokyo is nice today" scored
//! *closer to the command examples* than to any conversation example:
//! a margin of +0.120, in the middle of the command range. The sentence
//! was ordinary talk and the gate could not see it, because the corpus
//! had never seen a statement.
//!
//! Adding statements to the corpus — sentences that begin with an
//! article, a pronoun or a preposition — moved it to -0.299. The
//! corpus teaches a *shape*, and a corpus of one shape cannot recognise
//! any other.
//!
//! # AND THE GATE IS NOT THE ONLY LINE
//!
//! Two of the ten ordinary sentences still score above the margin floor
//! against the *production* corpus: "show me the documents" at +0.082
//! and "explain how a calculator works" at +0.063. Both are caught
//! before the gate by the veto, which recognises a request for
//! information by its shape rather than by its vocabulary. That is why
//! the layers run in that order, and why the veto is not optional.
//!
//! # WHEN THE EMBEDDER IS NOT RUNNING
//!
//! There is no embedding sidecar until the app has started one. Until
//! then the gate has nothing to say, and it says so by returning `None`.
//! The caller treats that as "not a command" — never as "go ahead". A
//! missing embedder must never turn into a wrong action.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use tokio::sync::RwLock;

use crate::documents::EmbedService;
use crate::rag::embed::{EmbedKind, Embedder};

use super::exemplars::{corpus_texts, EXEMPLARS};
use super::{CapabilityKind, SIMILARITY_FLOOR};

/// The margin the sentence must beat the conversation examples by.
///
/// Measured on held-out sentences: the worst ordinary sentence scored
/// -0.012 and the best real command +0.067, so the floor sits in the gap.
pub const MARGIN_FLOOR: f32 = 0.02;

/// What the gate decided.
#[derive(Debug, Clone)]
pub struct Candidates {
    /// The capabilities worth considering, best first.
    pub ranked: Vec<(CapabilityKind, f32)>,
    /// How close the sentence was to the nearest command example.
    pub best_command: f32,
    /// How close it was to the nearest conversation example.
    pub best_conversation: f32,
    /// The difference between the two.
    pub margin: f32,
}

impl Candidates {
    /// The capability the sentence is most likely about.
    pub fn best(&self) -> Option<(CapabilityKind, f32)> {
        self.ranked.first().copied()
    }

    /// True when the sentence is a request rather than ordinary talk.
    ///
    /// Two conditions, and both have to hold. The margin says it looks
    /// more like a request than like conversation. The absolute score
    /// says it is not nonsense.
    pub fn clears_floor(&self) -> bool {
        self.margin >= MARGIN_FLOOR && self.best_command >= SIMILARITY_FLOOR
    }
}

/// The embedded corpus.
///
/// The corpus never changes while Orion is running, so embedding it on
/// every message would be several seconds of waste per message. It is
/// embedded once and kept.
struct CorpusVectors {
    /// One vector per command example, in `EXEMPLARS` order.
    commands: Vec<Vec<f32>>,
    /// One vector per conversation example.
    conversations: Vec<Vec<f32>>,
}

/// The cached corpus, and the port it was embedded against.
///
/// The port is part of the key because a restarted sidecar gets a new
/// one, and vectors from a different model would be meaningless.
type CorpusCache = RwLock<Option<(u16, Arc<CorpusVectors>)>>;

static CORPUS_CACHE: OnceLock<CorpusCache> = OnceLock::new();

/// Compare the sentence against the example corpus.
///
/// Returns `None` when the embedding sidecar is not available or could not
/// answer. `None` means "no opinion", never "go ahead".
pub async fn candidates(embed: &EmbedService, message: &str) -> Option<Candidates> {
    // Without a running embedding sidecar there is nothing to compare, and
    // "nothing to compare" must never become "go ahead".
    let embedder = embed.get().await?;
    candidates_with(&embedder, message).await
}

/// Compare the sentence against the example corpus, with an embedder that
/// is already running.
pub async fn candidates_with(embedder: &Embedder, message: &str) -> Option<Candidates> {
    let message = message.trim();
    if message.is_empty() {
        return None;
    }

    let corpus = corpus_vectors(embedder).await?;

    // The sentence is embedded the same way the corpus is — no query
    // prefix on either side. The prefix is meant for a query against an
    // indexed corpus; here both sides are being compared to each other,
    // so the fair comparison is the symmetric one.
    let mut query = embedder
        .embed(&[message.to_string()], EmbedKind::Passage)
        .await
        .ok()?;
    let query = query.pop()?;
    if query.is_empty() {
        return None;
    }

    // The best example for each capability.
    let mut best: HashMap<CapabilityKind, f32> = HashMap::new();
    for (index, example) in EXEMPLARS.iter().enumerate() {
        let score = cosine(&query, &corpus.commands[index]);
        let entry = best.entry(example.kind).or_insert(f32::MIN);
        if score > *entry {
            *entry = score;
        }
    }

    let mut ranked: Vec<(CapabilityKind, f32)> = best.into_iter().collect();
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

    let best_command = corpus
        .commands
        .iter()
        .map(|vector| cosine(&query, vector))
        .fold(f32::MIN, f32::max);
    let best_conversation = corpus
        .conversations
        .iter()
        .map(|vector| cosine(&query, vector))
        .fold(f32::MIN, f32::max);

    Some(Candidates {
        ranked,
        best_command,
        best_conversation,
        margin: best_command - best_conversation,
    })
}

/// The embedded corpus, embedded once and then reused.
async fn corpus_vectors(embedder: &Embedder) -> Option<Arc<CorpusVectors>> {
    let cache = CORPUS_CACHE.get_or_init(|| RwLock::new(None));

    // The port is the embedder's identity for this purpose.
    let port = embedder.port();

    if let Some((cached_port, vectors)) = cache.read().await.as_ref() {
        if *cached_port == port {
            return Some(vectors.clone());
        }
    }

    let texts = corpus_texts();
    let vectors = embedder.embed(&texts, EmbedKind::Passage).await.ok()?;
    if vectors.len() != texts.len() {
        return None;
    }

    let commands = vectors[..EXEMPLARS.len()].to_vec();
    let conversations = vectors[EXEMPLARS.len()..].to_vec();

    let built = Arc::new(CorpusVectors {
        commands,
        conversations,
    });
    *cache.write().await = Some((port, built.clone()));
    Some(built)
}

/// Cosine similarity.
///
/// The vectors are already L2-normalised by the embedding service, so
/// this is a dot product in practice. It is written out rather than
/// assumed, because the normalisation lives in a different module and
/// this must be right even if that changes.
fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    for (x, y) in a.iter().zip(b.iter()) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na <= 0.0 || nb <= 0.0 {
        return 0.0;
    }
    dot / (na.sqrt() * nb.sqrt())
}

/// The embedding kind used for the comparison.
///
/// Both sides use the same one, so the comparison is symmetric.
pub const KIND: EmbedKind = EmbedKind::Passage;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cosine_of_identical_vectors_is_one() {
        let a = vec![1.0, 2.0, 3.0];
        assert!((cosine(&a, &a) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn cosine_of_opposite_vectors_is_minus_one() {
        let a = vec![1.0, 0.0];
        let b = vec![-1.0, 0.0];
        assert!((cosine(&a, &b) + 1.0).abs() < 1e-6);
    }

    #[test]
    fn cosine_of_different_lengths_is_zero() {
        assert_eq!(cosine(&[1.0, 2.0], &[1.0, 2.0, 3.0]), 0.0);
        assert_eq!(cosine(&[], &[]), 0.0);
    }

    /// The floor is between the measured ordinary sentences and the
    /// measured commands.
    #[test]
    fn the_floor_sits_in_the_measured_gap() {
        // The worst ordinary sentence on held-out examples.
        let ordinary = Candidates {
            ranked: vec![(CapabilityKind::OpenFolder, 0.695)],
            best_command: 0.695,
            best_conversation: 0.707,
            margin: -0.012,
        };
        assert!(!ordinary.clears_floor());

        // The weakest real command on held-out examples.
        let command = Candidates {
            ranked: vec![(CapabilityKind::TypeText, 0.750)],
            best_command: 0.750,
            best_conversation: 0.684,
            margin: 0.066,
        };
        assert!(command.clears_floor());
    }

    #[test]
    fn a_sentence_close_to_nothing_is_not_a_command() {
        let candidates = Candidates {
            ranked: vec![(CapabilityKind::LaunchApp, 0.2)],
            best_command: 0.2,
            best_conversation: 0.1,
            margin: 0.1,
        };
        assert!(!candidates.clears_floor());
    }
}
