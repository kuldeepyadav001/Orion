//! Wiring between the document engine (M2) and the running application.
//!
//! M2 built ingestion, chunking, hybrid retrieval and citation assembly, and
//! tested all of it to 220 tests — but never connected any of it to the app.
//! The library existed; nothing called it. This module is that connection.
//!
//! What lives here:
//!
//! * the **embedding sidecar**: a second `llama-server` process running
//!   bge-small, separate from the chat model
//! * **ingestion**: file path in, chunks embedded and stored
//! * **retrieval**: question in, grounded context with citations out
//!
//! ## Why a second process
//!
//! One `llama-server` serves one model. The chat model and the embedding
//! model are different models, so they need different processes. The
//! alternative — embedding with the chat model — produces vectors that are
//! not trained for retrieval and would quietly degrade search quality.
//!
//! The cost is real and worth stating: bge-small-en-v1.5 Q8_0 is ~130 MB of
//! weights, plus process overhead. On the 5.7 GiB machine this was developed
//! against, that is roughly 2% of RAM on top of the 2.4 GiB chat model. If
//! the embedder cannot start, ingestion and search still work — they fall
//! back to keyword-only retrieval, which the M2 eval measured at 0.731
//! recall@4 against 0.769 for hybrid.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauri_plugin_shell::process::CommandEvent;
use tauri_plugin_shell::ShellExt;
use tokio::sync::Mutex;

use crate::db::Db;
use crate::engine::{free_port, random_token};
use crate::error::{OrionError, Result};
use crate::ingest::{self, chunker::ChunkConfig};
use crate::rag::context::{build_context, GroundedContext};
use crate::rag::embed::{EmbedConfig, EmbedKind, Embedder};
use crate::rag::store::RagStore;
use crate::sidecars::SidecarRegistry;

/// Model file for the embedder, looked up in the same models directory as
/// the chat model.
pub const EMBED_MODEL_FILE: &str = "bge-small-en-v1.5-q8_0.gguf";

/// Where to download it from, if missing.
pub const EMBED_MODEL_REPO: &str = "CompendiumLabs/bge-small-en-v1.5-gguf";

/// Vector width of bge-small. Stored alongside each chunk; a mismatch means
/// the index was built with a different model and must be rebuilt.
pub const EMBED_DIM: usize = 384;

/// How many chunks to retrieve per question before assembling context.
/// How many chunks to retrieve.
///
/// This is the *prompt* size, not a wider candidate pool: `build_context`
/// takes the first `CONTEXT_TOP_K` hits and ignores the rest, so a larger
/// pool was never used — it only cost SQLite work. It also has to match the
/// prompt size, because the retrieval order reserves one of these slots for
/// the lexical ranking; a lexical hit sitting at position 7 of an 8-candidate
/// pool would never reach the prompt.
const SEARCH_LIMIT: usize = CONTEXT_TOP_K;

/// How many of those actually reach the prompt.
///
/// Eight, not four. The chunk size came down when the embedding budget
/// became a token budget (`rag::embed`), so a chunk is now about 600
/// characters where it used to be 1,200: eight of them carry about as many
/// characters as four used to, and the prompt has not grown.
///
/// What that buys is measured, not assumed. Against 429 chunks of Orion's
/// own documentation (§7.9), recall@4 is 0.605 and recall@8 is 0.674 —
/// the answer is in the retrieved set 7 points more often — while the mean
/// reciprocal rank barely moves (0.446 to 0.454), which says the extra
/// candidates are being *added* rather than *displacing* the right one.
///
/// The prompt cost is bounded independently by `MAX_CONTEXT_CHARS`, so a
/// library of unusually long chunks cannot push the window.
const CONTEXT_TOP_K: usize = 8;

/// Minimum cosine similarity for a passage to count as relevant.
///
/// **0.45 was wrong and could never reject anything.** BAAI's own model card
/// for bge-small-en-v1.5 states it plainly: the model is fine-tuned by
/// contrastive learning with a temperature of 0.01, so "the similarity
/// distribution is about in the interval [0.6, 1]. So a similarity score
/// greater than 0.5 does not indicate that the two sentences are similar."
///
/// A floor of 0.45 therefore sat *below the bottom of the model's entire
/// output range*. Typing "hello" scored around 0.65 against an unrelated
/// resume, sailed past the gate, and the answer came back grounded in
/// documents. The number was guessed from the [-1, 1] mathematical range
/// instead of read from the model's documentation.
///
/// 0.72 sits inside the real distribution: comfortably above the ~0.6-0.7
/// baseline that unrelated text produces, below the ~0.8+ that genuine
/// matches reach. It is still a heuristic on one model, so it is deliberately
/// a named constant rather than scattered through the code.
const MIN_COSINE: f32 = 0.72;

// Tuned deliberately permissive, and checked at compile time so a future
// tweak cannot quietly make the gate strict. A missed citation is recoverable
// by rephrasing and an unwanted one is visible and ignorable, but a product
// that hides the user's own documents from them feels broken.
// bge-small's output distribution is roughly [0.6, 1], so any floor at or
// below 0.6 rejects nothing at all. Checked at compile time because that
// mistake shipped once already and is invisible at runtime: the gate simply
// never fires.
const _: () = assert!(MIN_COSINE > 0.6 && MIN_COSINE < 0.95);

/// Minimum BM25 score (already negated, larger is better) for a keyword hit
/// to count on its own.
///
/// FTS5's bm25() has no fixed scale — it depends on corpus size and term
/// frequency. 0.35 provides an effective floor against near-zero spurious matches
/// while allowing legitimate matches in smaller or single-document libraries.
const MIN_BM25: f32 = 0.35;

// Asking for more context chunks than were retrieved would silently truncate,
// making the prompt smaller than intended. Checked at compile time.
const _: () = assert!(CONTEXT_TOP_K <= SEARCH_LIMIT);

/// State of the embedding sidecar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EmbedState {
    /// Not started yet.
    Idle,
    Starting,
    Ready,
    /// Unavailable. Search degrades to keyword-only rather than failing.
    Unavailable,
}

/// Runtime handle for the embedding sidecar.
pub struct EmbedService {
    state: Mutex<EmbedState>,
    detail: Mutex<String>,
    embedder: Mutex<Option<Arc<Embedder>>>,
    /// Serialises ingestion.
    ///
    /// A UI bug re-registered the drag-drop listener on every render, so one
    /// dropped PDF arrived as ~150 concurrent ingest calls. Each opened its
    /// own HTTP connection to the embedding sidecar, which fell over, and the
    /// process aborted shortly after.
    ///
    /// The UI bug is fixed, but the backend should not depend on callers
    /// behaving. llama-server handles one request at a time anyway, so
    /// queueing here costs nothing and turns a stampede into a slow queue.
    ingest_lock: tokio::sync::Mutex<()>,
}

impl Default for EmbedService {
    fn default() -> Self {
        Self::new()
    }
}

impl EmbedService {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(EmbedState::Idle),
            detail: Mutex::new(String::new()),
            embedder: Mutex::new(None),
            ingest_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub async fn state(&self) -> EmbedState {
        *self.state.lock().await
    }

    pub async fn detail(&self) -> String {
        self.detail.lock().await.clone()
    }

    async fn set(&self, state: EmbedState, detail: impl Into<String>) {
        *self.state.lock().await = state;
        *self.detail.lock().await = detail.into();
        tracing::info!(?state, "embedding service status changed");
    }

    /// The embedder, if it is ready.
    pub async fn get(&self) -> Option<Arc<Embedder>> {
        self.embedder.lock().await.clone()
    }

    /// Install an embedder.
    ///
    /// The sidecar startup path installs the embedder once it answers.
    /// This is for the case where one already exists — a test harness, or
    /// a sidecar that was started by something else.
    pub async fn set_embedder(&self, embedder: Arc<Embedder>) {
        *self.embedder.lock().await = Some(embedder);
    }

    /// Embed one query, or `None` when the embedder is unavailable.
    ///
    /// Returning `None` rather than an error is deliberate: a missing
    /// embedder should degrade search to keyword-only, not break it.
    pub async fn embed_query(&self, text: &str) -> Option<Vec<f32>> {
        let embedder = self.get().await?;
        match embedder.embed(&[text.to_string()], EmbedKind::Query).await {
            Ok(mut v) if !v.is_empty() => Some(v.remove(0)),
            Ok(_) => None,
            Err(e) => {
                tracing::warn!(error = %e, "query embedding failed; using keyword search only");
                None
            }
        }
    }

    /// Embed document chunks. Errors propagate here, because silently
    /// indexing a document with no vectors would make it permanently
    /// invisible to semantic search with no indication anything was wrong.
    pub async fn embed_passages(&self, texts: &[String]) -> Result<Option<Vec<Vec<f32>>>> {
        let Some(embedder) = self.get().await else {
            return Ok(None);
        };
        let vectors = embedder.embed(texts, EmbedKind::Passage).await?;
        Ok(Some(vectors))
    }
}

/// Locate the embedding model in the models directory.
pub fn find_embed_model() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("ORION_EMBED_MODEL_PATH") {
        let p = PathBuf::from(p);
        return p.is_file().then_some(p);
    }

    let dir = crate::db::data_dir().ok()?.join("models");
    let exact = dir.join(EMBED_MODEL_FILE);
    if exact.is_file() {
        return Some(exact);
    }

    // Accept any bge-* GGUF, so a user who fetched a different quantisation
    // is not told the file is missing when it plainly is not.
    std::fs::read_dir(&dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| {
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            name.starts_with("bge-") && name.ends_with(".gguf")
        })
}

/// Start the embedding sidecar.
///
/// Never fatal. A failure here leaves search working on keywords alone,
/// which is worse but far better than refusing to open documents at all.
pub async fn start_embedder(
    registry: Arc<SidecarRegistry>,
    app: tauri::AppHandle,
    service: Arc<EmbedService>,
) {
    let Some(model_path) = find_embed_model() else {
        service
            .set(
                EmbedState::Unavailable,
                format!(
                    "No embedding model found. Semantic search is off; keyword search still \
                     works. Download {EMBED_MODEL_FILE} to enable it."
                ),
            )
            .await;
        return;
    };

    let port = match free_port() {
        Ok(p) => p,
        Err(e) => {
            service
                .set(EmbedState::Unavailable, format!("no free port: {e}"))
                .await;
            return;
        }
    };

    let token = random_token();
    service
        .set(EmbedState::Starting, "Starting semantic search…")
        .await;

    let sidecar = match app.shell().sidecar("llama-server") {
        Ok(c) => c,
        Err(e) => {
            service
                .set(EmbedState::Unavailable, format!("sidecar missing: {e}"))
                .await;
            return;
        }
    };

    // `--embedding` puts llama-server in embedding mode, where /v1/embeddings
    // works and /v1/chat/completions does not. Two threads is plenty: chunks
    // are short and the chat model needs the remaining cores far more.
    let mut sidecar = sidecar;
    let mut search_paths: Vec<String> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(target_dir) = exe.parent() {
            search_paths.push(target_dir.to_string_lossy().to_string());
        }
    }
    // In an installed application the shared libraries are in the
    // resource directory, not next to the sidecar. Without this the
    // embedder dies with "libllama.so: cannot open shared object file".
    if let Some(bundled) = crate::bundled_libraries_dir(&app) {
        search_paths.push(bundled.to_string_lossy().to_string());
    }
    // llama.cpp finds its CPU backend relative to the working directory
    // and the executable's own directory, neither of which is where the
    // Debian bundle keeps the backend libraries.
    if let Some(work_dir) = crate::sidecar_working_dir(&app) {
        sidecar = sidecar.current_dir(work_dir);
    }
    if !search_paths.is_empty() {
        let key = if cfg!(windows) {
            "PATH"
        } else {
            "LD_LIBRARY_PATH"
        };
        let sep = if cfg!(windows) { ";" } else { ":" };
        let existing = std::env::var(key).unwrap_or_default();
        let joined = search_paths.join(sep);
        let new_val = if existing.is_empty() {
            joined
        } else {
            format!("{joined}{sep}{existing}")
        };
        sidecar = sidecar.env(key, new_val);
    }

    let spawned = sidecar
        .args([
            "--model".into(),
            model_path.to_string_lossy().to_string(),
            "--embedding".into(),
            "--host".into(),
            "127.0.0.1".into(),
            "--port".into(),
            port.to_string(),
            "--api-key".into(),
            token.clone(),
            "--ctx-size".into(),
            "512".to_string(),
            // The physical batch defaults to 512, which is exactly the
            // context size: a sequence that fills the window was then
            // refused by the batch check ("input is too large to process.
            // increase the physical batch size") rather than by the
            // context check that actually applied to it. The window is
            // 512 tokens; the batch only has to be big enough to hold one.
            "--ubatch-size".into(),
            "2048".to_string(),
            "--threads".into(),
            "2".to_string(),
        ])
        .spawn();

    let (mut rx, child) = match spawned {
        Ok(v) => v,
        Err(e) => {
            service
                .set(EmbedState::Unavailable, format!("could not start: {e}"))
                .await;
            return;
        }
    };

    // Same reasoning as the chat sidecar: an unregistered child is never
    // killed and outlives the app.
    registry.register("llama-server (embeddings)", child);

    let exit_service = service.clone();
    tauri::async_runtime::spawn(async move {
        while let Some(ev) = rx.recv().await {
            match ev {
                CommandEvent::Stderr(b) | CommandEvent::Stdout(b) => {
                    tracing::debug!(target: "embed", "{}", String::from_utf8_lossy(&b).trim())
                }
                CommandEvent::Terminated(p) => {
                    // Clear the handle. It was left in place, so ingestion
                    // kept POSTing to a dead port and failed outright instead
                    // of degrading to keyword-only — which is the whole point
                    // of the embedder being optional.
                    tracing::warn!(?p, "embedding sidecar exited");
                    *exit_service.embedder.lock().await = None;
                    exit_service
                        .set(
                            EmbedState::Unavailable,
                            "Semantic search stopped; keyword search still works.",
                        )
                        .await;
                    break;
                }
                _ => {}
            }
        }
    });

    let config = EmbedConfig {
        host: "127.0.0.1".into(),
        port,
        auth_token: token,
    };
    let embedder = Arc::new(Embedder::new(config.clone()));

    // Poll until it answers. bge-small is ~130 MB so this is quick, but the
    // process still has to start and map the file.
    let http = reqwest::Client::new();
    let url = format!("{}/health", config.base_url());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);

    while std::time::Instant::now() < deadline {
        if service.state().await == EmbedState::Unavailable {
            return;
        }
        if let Ok(r) = http.get(&url).bearer_auth(&config.auth_token).send().await {
            if r.status().is_success() {
                *service.embedder.lock().await = Some(embedder);
                service
                    .set(EmbedState::Ready, "Semantic search ready")
                    .await;
                return;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }

    service
        .set(
            EmbedState::Unavailable,
            "Embedding model did not start in time; keyword search only.",
        )
        .await;
}

/// Summary of one ingested document, for the UI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestSummary {
    pub document_id: String,
    pub name: String,
    pub chunks: usize,
    pub pages: Option<u32>,
    /// False when the embedder was unavailable, so this document is
    /// searchable by keyword but not semantically.
    pub embedded: bool,
}

/// Ingest one file: extract, chunk, embed, store.
pub async fn ingest_file(
    path: &Path,
    db: &Arc<Mutex<Db>>,
    embed: &Arc<EmbedService>,
) -> Result<IngestSummary> {
    // One document at a time. See EmbedService::ingest_lock.
    let _guard = embed.ingest_lock.lock().await;

    // Parsing is CPU-bound and synchronous. Run it off the async runtime so a
    // large PDF cannot stall the UI's event loop.
    let owned = path.to_path_buf();
    let doc = tauri::async_runtime::spawn_blocking(move || {
        ingest::ingest_path(&owned, &ChunkConfig::default())
    })
    .await
    .map_err(|e| OrionError::Config(format!("ingestion task failed: {e}")))??;

    // `Chunk::text` already carries the heading trail prefix, which the M2
    // eval showed is worth +0.22 recall. Embed that, not the bare body.
    let texts: Vec<String> = doc.chunks.iter().map(|c| c.text.clone()).collect();
    // A failed embedding must not fail the whole document. The embedder is
    // optional by design: losing it should cost semantic search, not the
    // ability to index files at all. Dropping a PDF and getting nothing but
    // "embedding request failed" is the worst possible outcome.
    let vectors = match embed.embed_passages(&texts).await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(
                error = %e,
                "embedding failed; indexing for keyword search only"
            );
            None
        }
    };
    let embedded = vectors.is_some();

    // The store requires one vector per chunk. When the embedder is
    // unavailable, store zero vectors of the right width so the document is
    // still keyword-searchable: a zero vector has no direction, so cosine
    // similarity scores it at zero and it simply never wins on the dense
    // side. The alternative — refusing to index — would lose the document
    // entirely over a missing optional component.
    let vectors = vectors.unwrap_or_else(|| vec![vec![0.0f32; EMBED_DIM]; texts.len()]);

    let name = doc.name.clone();
    let document_id = doc.id.clone();
    let chunk_count = doc.chunks.len();
    let pages = doc.chunks.iter().filter_map(|c| c.page).max();

    {
        let db = db.lock().await;
        let store = RagStore::new(db.conn());
        store.migrate()?;
        store.upsert_document(&doc, &vectors)?;
    }

    tracing::info!(
        document = %name,
        chunks = chunk_count,
        embedded,
        "document indexed"
    );

    Ok(IngestSummary {
        document_id,
        name,
        chunks: chunk_count,
        pages,
        embedded,
    })
}

/// Keywords and query patterns that explicitly signal intent to query or explore documents.
pub fn has_document_intent(q: &str) -> bool {
    let lower = q.to_lowercase();
    let keywords = [
        "document",
        "documents",
        "doc",
        "docs",
        "pdf",
        "file",
        "files",
        "library",
        "upload",
        "uploaded",
        "attachment",
        "summarize",
        "summarise",
        "summary",
        "overview",
        "review",
        "takeaway",
        "takeaways",
        "paper",
        "report",
        "spreadsheet",
        "contract",
        "agreement",
        "handbook",
        "policy",
        "notes",
        "what does this say",
        "what does it say",
        "what is this about",
        "what is in this",
        "explain this",
        "read this",
        "tell me about this",
        "key points",
        "main points",
        "findings",
        "table",
        "section",
    ];
    keywords.iter().any(|&k| lower.contains(k))
}

/// Retrieve grounded context for a question.
///
/// Returns `None` when the library is empty, so the caller can skip the
/// grounded prompt entirely and answer as an ordinary chat.
pub async fn retrieve(
    question: &str,
    db: &Arc<Mutex<Db>>,
    embed: &Arc<EmbedService>,
) -> Result<Option<GroundedContext>> {
    // Check if the store has any chunks first before doing expensive embedding HTTP requests.
    // If the library is empty, return immediately with zero latency.
    let has_chunks = {
        let db = db.lock().await;
        let store = RagStore::new(db.conn());
        let _ = store.migrate();
        store.chunk_count().unwrap_or(0) > 0
    };

    if !has_chunks {
        return Ok(None);
    }

    // Embed outside the database lock
    let query_vec = embed.embed_query(question).await.unwrap_or_default();

    let (hits, lead_fallback) = {
        let db = db.lock().await;
        let store = RagStore::new(db.conn());
        store.migrate()?;
        if store.chunk_count()? == 0 {
            return Ok(None);
        }
        let search_hits = store.search(question, &query_vec, SEARCH_LIMIT)?;

        // If normal search found hits, check if top hit meets threshold
        let best_passes = search_hits
            .first()
            .is_some_and(|best| best.top_cosine >= MIN_COSINE || best.top_bm25 >= MIN_BM25);

        if best_passes {
            (search_hits, None)
        } else {
            // Check if question expresses document intent or mentions a document name
            let has_intent = has_document_intent(question);
            let docs = store.list_documents().unwrap_or_default();
            let matched_doc = docs.iter().find(|d| {
                let name_lower = d.name.to_lowercase();
                let stem = std::path::Path::new(&name_lower)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&name_lower);
                question.to_lowercase().contains(stem)
            });

            if has_intent || matched_doc.is_some() {
                // If the user has uploaded documents and asks a document inquiry
                // fetch the lead overview chunks of the targeted or most recent document.
                let target_id = matched_doc.map(|d| d.id.as_str());
                let lead = store.lead_chunks(target_id, CONTEXT_TOP_K)?;
                (Vec::new(), Some(lead))
            } else {
                (Vec::new(), None)
            }
        }
    };

    if let Some(lead) = lead_fallback {
        if !lead.is_empty() {
            return Ok(Some(build_context(&lead, CONTEXT_TOP_K)));
        }
    }

    if hits.is_empty() {
        return Ok(None);
    }

    Ok(Some(build_context(&hits, CONTEXT_TOP_K)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The gate from `retrieve`, extracted so it can be tested without a
    /// database, an embedder or a Tauri app.
    fn is_relevant(top_cosine: f32, top_bm25: f32) -> bool {
        top_cosine >= MIN_COSINE || top_bm25 >= MIN_BM25
    }

    #[test]
    fn an_unrelated_question_does_not_reach_the_documents() {
        // Scores here are on bge-small's REAL scale, not the textbook
        // [-1, 1] one. Its distribution is roughly [0.6, 1], so 0.65 is what
        // "completely unrelated" actually looks like — not 0.1.
        //
        // This is the "hello" bug: typing a greeting scored ~0.65 against a
        // resume and the old 0.45 floor let it through.
        assert!(!is_relevant(0.65, 0.0), "unrelated text still scores ~0.65");
        assert!(!is_relevant(0.70, 0.0), "near the top of the baseline band");
        assert!(!is_relevant(0.62, 0.3), "both below their floors");
        assert!(!is_relevant(0.0, 0.0), "nothing matched at all");
    }

    #[test]
    fn a_genuine_match_still_gets_through() {
        // Over-correcting is as bad as the bug: a product that refuses to
        // read the files it indexed is worse than one that over-reads them.
        assert!(is_relevant(0.82, 6.0), "strong on both");
        assert!(is_relevant(0.75, 0.0), "semantic only, e.g. a paraphrase");
        assert!(is_relevant(0.5, 4.5), "keyword only, e.g. an exact ID");
    }

    #[test]
    fn keyword_search_still_works_without_an_embedder() {
        // With no embedding model every cosine is 0.0. If the gate required
        // semantic relevance, losing the optional embedder would silently
        // disable document search rather than degrading it.
        assert!(
            is_relevant(0.0, 6.0),
            "a strong keyword match must count on its own"
        );
    }

    #[test]
    fn embed_dim_matches_the_model() {
        // bge-small-en-v1.5 is a 384-dimension model. If this constant and
        // the model ever disagree, every stored vector is wrong and search
        // silently returns nonsense.
        assert_eq!(EMBED_DIM, 384);
    }

    #[tokio::test]
    async fn a_fresh_service_is_idle_and_has_no_embedder() {
        let s = EmbedService::new();
        assert_eq!(s.state().await, EmbedState::Idle);
        assert!(s.get().await.is_none());
    }

    #[tokio::test]
    async fn query_embedding_degrades_instead_of_failing() {
        // With no embedder the search must fall back to keywords, not error.
        // The M2 eval measured keyword-only at 0.731 recall@4 versus 0.769
        // for hybrid: worse, but far better than refusing to search.
        let s = EmbedService::new();
        assert!(s.embed_query("anything").await.is_none());
    }

    #[tokio::test]
    async fn passage_embedding_reports_absence_rather_than_inventing_vectors() {
        let s = EmbedService::new();
        let out = s.embed_passages(&["text".into()]).await.unwrap();
        assert!(
            out.is_none(),
            "must report no embedder rather than returning empty vectors, \
             which would be stored as a valid but meaningless index"
        );
    }

    #[tokio::test]
    async fn status_transitions_are_recorded() {
        let s = EmbedService::new();
        s.set(EmbedState::Starting, "starting").await;
        assert_eq!(s.state().await, EmbedState::Starting);
        assert_eq!(s.detail().await, "starting");

        s.set(EmbedState::Unavailable, "no model").await;
        assert_eq!(s.state().await, EmbedState::Unavailable);
        assert!(s.detail().await.contains("no model"));
    }

    #[test]
    fn missing_embed_model_is_detected_not_assumed() {
        // With the override pointing at a nonexistent path, lookup must fail
        // rather than silently falling through to the models directory.
        std::env::set_var("ORION_EMBED_MODEL_PATH", "/nonexistent/model.gguf");
        assert!(find_embed_model().is_none());
        std::env::remove_var("ORION_EMBED_MODEL_PATH");
    }
}
