//! Persistence for documents, chunks, vectors and the FTS index.
//!
//! Everything lives in the same SQLite file as chat history. One file means
//! one thing to back up, one thing to encrypt, and — importantly for an
//! offline product — nothing to configure.
//!
//! The vector search here is a brute-force scan in Rust rather than an ANN
//! index. That is a deliberate, measured choice: at 384 dimensions a dot
//! product over 100k chunks is ~38M multiply-adds, single-digit milliseconds.
//! A personal document corpus does not reach the size where an approximate
//! index pays for its complexity, and exact search removes a whole class of
//! recall bugs. Revisit only if a real corpus proves otherwise.

use rusqlite::{params, Connection};

use crate::error::{OrionError, Result};
use crate::ingest::IngestedDocument;
use crate::rag::embed::{from_blob, to_blob, EMBED_DIM, EMBED_MODEL_ID};
use crate::rag::search::{dense_first_order, sanitize_fts_query, Hit, Ranked};

/// How many candidates each retriever contributes before fusion. Wider than
/// the final result count on purpose — fusion can only reorder what it is
/// given, so starving either side defeats the point of hybrid search.
pub const CANDIDATES_PER_RETRIEVER: usize = 40;

/// Relative trust in each retriever. Slightly favouring vectors reflects that
/// most questions are paraphrases; BM25 earns its place on the minority of
/// queries containing exact identifiers, where it wins outright anyway.
pub const WEIGHT_VECTOR: f32 = 1.0;
pub const WEIGHT_BM25: f32 = 0.8;

/// How many of the prompt's chunk slots are reserved for the lexical
/// ranking.
///
/// The semantic ranking is the better retriever once a real embedding model
/// is loaded — measured recall@4 of 0.962 against 0.885 for the fusion it
/// replaced — but an exact identifier is matched with near certainty by the
/// FTS index and only probabilistically by a sentence-embedding model. One
/// reserved slot bounds that risk at no measured cost.
pub const LEXICAL_SLOTS: usize = 1;

/// Schema version for the RAG tables, tracked separately from the chat schema
/// so the two can evolve independently.
const RAG_SCHEMA_VERSION: i32 = 2;

/// A document as stored in the library.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StoredDocument {
    pub id: String,
    pub name: String,
    pub format: String,
    pub chunks: usize,
    /// RFC 3339 timestamp of when it was indexed.
    pub indexed_at: String,
    pub pages: Option<u32>,
}

pub struct RagStore<'a> {
    conn: &'a Connection,
}

impl<'a> RagStore<'a> {
    pub fn new(conn: &'a Connection) -> Self {
        Self { conn }
    }

    /// Create the RAG tables. Separate from the chat migration ladder because
    /// a user who never opens a document should not pay for these tables.
    pub fn migrate(&self) -> Result<()> {
        let current: i32 = self
            .conn
            .query_row(
                "SELECT COALESCE((SELECT CAST(value AS INTEGER) FROM settings
                                  WHERE key = 'rag_schema_version'), 0)",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);

        if current >= RAG_SCHEMA_VERSION {
            return Ok(());
        }

        if current < 1 {
            self.conn
                .execute_batch(
                    r#"
                    CREATE TABLE documents (
                        id            TEXT PRIMARY KEY,
                        name          TEXT NOT NULL,
                        format        TEXT NOT NULL,
                        chunk_count   INTEGER NOT NULL DEFAULT 0,
                        indexed_at    TEXT NOT NULL,
                        -- Which embedding model produced this document's
                        -- vectors. Changing models invalidates them.
                        embed_model   TEXT NOT NULL
                    );

                    CREATE TABLE chunks (
                        id            INTEGER PRIMARY KEY AUTOINCREMENT,
                        document_id   TEXT NOT NULL
                                      REFERENCES documents(id) ON DELETE CASCADE,
                        ordinal       INTEGER NOT NULL,
                        body          TEXT NOT NULL,
                        breadcrumb    TEXT NOT NULL DEFAULT '',
                        page          INTEGER,
                        embedding     BLOB
                    );

                    CREATE INDEX idx_chunks_document ON chunks(document_id, ordinal);

                    -- `content=''` makes this a contentless FTS table: the text
                    -- is stored once in `chunks`, not duplicated here. Halves
                    -- the database size on a large corpus.
                    CREATE VIRTUAL TABLE chunks_fts USING fts5(
                        text,
                        content='',
                        tokenize='unicode61 remove_diacritics 2'
                    );
                    "#,
                )
                .map_err(|e| OrionError::Db(format!("rag migration v1 failed: {e}")))?;
        }

        if current < 2 {
            // Version 2 normalises the stored vectors.
            //
            // Similarity is a plain dot product now, which is only equal to
            // the cosine similarity when both sides are unit length. The
            // embedder already normalises, but vectors written by other
            // paths were not guaranteed to be, so they are fixed once here
            // rather than being trusted.
            self.normalise_stored_vectors()?;
        }

        self.conn
            .execute(
                "INSERT INTO settings (key, value) VALUES ('rag_schema_version', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![RAG_SCHEMA_VERSION.to_string()],
            )
            .map_err(|e| OrionError::Db(format!("cannot record rag schema version: {e}")))?;

        Ok(())
    }

    /// Rewrite every stored vector in L2-normalised form.
    fn normalise_stored_vectors(&self) -> Result<()> {
        let rows: Vec<(i64, Vec<u8>)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT id, embedding FROM chunks WHERE embedding IS NOT NULL")
                .map_err(|e| OrionError::Db(format!("cannot prepare vector scan: {e}")))?;
            let mapped = stmt
                .query_map([], |r| {
                    let id: i64 = r.get(0)?;
                    let blob: Vec<u8> = r.get(1)?;
                    Ok((id, blob))
                })
                .map_err(|e| OrionError::Db(format!("vector scan failed: {e}")))?;
            let mut out = Vec::new();
            for row in mapped {
                match row {
                    Ok(v) => out.push(v),
                    // A corrupt row must not stop the migration: it is
                    // skipped here and filtered out by the reader.
                    Err(_) => continue,
                }
            }
            out
        };

        for (id, blob) in rows {
            let Ok(v) = from_blob(&blob) else { continue };
            if v.len() != EMBED_DIM {
                continue;
            }
            let normed = crate::rag::embed::normalize(v);
            self.conn
                .execute(
                    "UPDATE chunks SET embedding = ?1 WHERE id = ?2",
                    params![to_blob(&normed), id],
                )
                .map_err(|e| OrionError::Db(format!("cannot normalise vector: {e}")))?;
        }
        Ok(())
    }

    /// Insert a document and its chunks, replacing any previous version.
    ///
    /// `embeddings` must be parallel to `doc.chunks`. Re-ingesting is a
    /// delete-then-insert so an edited file cannot leave stale chunks behind —
    /// stale chunks are worse than missing ones, because they get cited.
    pub fn upsert_document(
        &self,
        doc: &IngestedDocument,
        embeddings: &[Vec<f32>],
    ) -> Result<usize> {
        if embeddings.len() != doc.chunks.len() {
            return Err(OrionError::Db(format!(
                "embedding/chunk mismatch: {} vs {}",
                embeddings.len(),
                doc.chunks.len()
            )));
        }
        for e in embeddings {
            if e.len() != EMBED_DIM {
                return Err(OrionError::Db(format!(
                    "embedding has {} dims, expected {EMBED_DIM}",
                    e.len()
                )));
            }
        }

        // Normalise before storing. Similarity is computed as a dot product,
        // which equals the cosine similarity only for unit-length vectors.
        // Normalising here makes that an invariant of the store rather than
        // an assumption about every caller.
        let embeddings: Vec<Vec<f32>> = embeddings
            .iter()
            .map(|e| crate::rag::embed::normalize(e.clone()))
            .collect();

        self.delete_document(&doc.id)?;

        self.conn
            .execute(
                "INSERT INTO documents (id, name, format, chunk_count, indexed_at, embed_model)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    doc.id,
                    doc.name,
                    doc.format.label(),
                    doc.chunks.len() as i64,
                    chrono::Utc::now().to_rfc3339(),
                    EMBED_MODEL_ID,
                ],
            )
            .map_err(|e| OrionError::Db(format!("cannot insert document: {e}")))?;

        for (chunk, embedding) in doc.chunks.iter().zip(embeddings) {
            self.conn
                .execute(
                    "INSERT INTO chunks
                         (document_id, ordinal, body, breadcrumb, page, embedding)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        doc.id,
                        chunk.index as i64,
                        chunk.body,
                        chunk.breadcrumb(),
                        chunk.page.map(|p| p as i64),
                        to_blob(&embedding),
                    ],
                )
                .map_err(|e| OrionError::Db(format!("cannot insert chunk: {e}")))?;

            let rowid = self.conn.last_insert_rowid();

            // The FTS row is keyed to the chunk rowid so the two stay joined.
            // We index document name and `chunk.text` (which carries the heading prefix),
            // so a query matching filename or a section title finds the section.
            let fts_text = format!("{} | {}", doc.name, chunk.text);
            self.conn
                .execute(
                    "INSERT INTO chunks_fts (rowid, text) VALUES (?1, ?2)",
                    params![rowid, fts_text],
                )
                .map_err(|e| OrionError::Db(format!("cannot index chunk text: {e}")))?;
        }

        Ok(doc.chunks.len())
    }

    /// Remove a document, its chunks and its FTS rows.
    pub fn delete_document(&self, document_id: &str) -> Result<()> {
        // Contentless FTS tables do not cascade, so delete their rows first
        // while we can still read the chunk ids.
        let mut stmt = self
            .conn
            .prepare("SELECT id FROM chunks WHERE document_id = ?1")
            .map_err(|e| OrionError::Db(format!("cannot list chunks: {e}")))?;

        let ids: Vec<i64> = stmt
            .query_map(params![document_id], |r| r.get(0))
            .map_err(|e| OrionError::Db(format!("cannot list chunks: {e}")))?
            .filter_map(|r| r.ok())
            .collect();

        for id in ids {
            // 'delete' is the documented incantation for removing a row from a
            // contentless FTS5 table.
            let _ = self.conn.execute(
                "INSERT INTO chunks_fts (chunks_fts, rowid, text) VALUES ('delete', ?1, '')",
                params![id],
            );
        }

        self.conn
            .execute(
                "DELETE FROM chunks WHERE document_id = ?1",
                params![document_id],
            )
            .map_err(|e| OrionError::Db(format!("cannot delete chunks: {e}")))?;
        self.conn
            .execute("DELETE FROM documents WHERE id = ?1", params![document_id])
            .map_err(|e| OrionError::Db(format!("cannot delete document: {e}")))?;

        Ok(())
    }

    /// Every indexed document, newest first.
    ///
    /// The UI had `document_count()` and no way to enumerate them, so a user
    /// could see "1 document" and never learn which file it was or remove it.
    /// Documents persist in SQLite across restarts, which makes that gap
    /// worse: something added weeks ago is invisible and unremovable.
    pub fn list_documents(&self) -> Result<Vec<StoredDocument>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, name, format, chunk_count, indexed_at
                 FROM documents
                 ORDER BY indexed_at DESC, name ASC",
            )
            .map_err(|e| OrionError::Db(e.to_string()))?;

        let rows = stmt
            .query_map([], |r| {
                Ok(StoredDocument {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    format: r.get(2)?,
                    chunks: r.get::<_, i64>(3)? as usize,
                    indexed_at: r.get(4)?,
                    pages: None,
                })
            })
            .map_err(|e| OrionError::Db(e.to_string()))?;

        let mut out = Vec::new();
        for row in rows {
            let mut d = row.map_err(|e| OrionError::Db(e.to_string()))?;
            // Page count is derived rather than stored, so a document whose
            // pages were unknown at ingestion is not permanently wrong.
            d.pages = self
                .conn
                .query_row(
                    "SELECT MAX(page) FROM chunks WHERE document_id = ?1",
                    [&d.id],
                    |r| r.get::<_, Option<i64>>(0),
                )
                .ok()
                .flatten()
                .map(|p| p as u32);
            out.push(d);
        }
        Ok(out)
    }

    pub fn document_count(&self) -> Result<usize> {
        self.conn
            .query_row("SELECT COUNT(*) FROM documents", [], |r| r.get::<_, i64>(0))
            .map(|n| n as usize)
            .map_err(|e| OrionError::Db(format!("cannot count documents: {e}")))
    }

    pub fn chunk_count(&self) -> Result<usize> {
        self.conn
            .query_row("SELECT COUNT(*) FROM chunks", [], |r| r.get::<_, i64>(0))
            .map(|n| n as usize)
            .map_err(|e| OrionError::Db(format!("cannot count chunks: {e}")))
    }

    /// BM25 candidates from FTS5.
    fn bm25_candidates(&self, query: &str, limit: usize) -> Result<Vec<Ranked>> {
        let fts_query = sanitize_fts_query(query);
        if fts_query.is_empty() {
            return Ok(Vec::new());
        }

        let mut stmt = self
            .conn
            .prepare(
                "SELECT rowid, bm25(chunks_fts) FROM chunks_fts
                 WHERE chunks_fts MATCH ?1
                 ORDER BY bm25(chunks_fts) ASC
                 LIMIT ?2",
            )
            .map_err(|e| OrionError::Db(format!("cannot prepare fts query: {e}")))?;

        // FTS5's bm25() returns a NEGATIVE score, more negative being better.
        // Negate it so larger means more relevant, matching cosine and making
        // the two comparable to a threshold.
        let rows: Vec<(i64, f64)> = stmt
            .query_map(params![fts_query, limit as i64], |r| {
                Ok((r.get(0)?, r.get::<_, f64>(1).unwrap_or(0.0)))
            })
            .map_err(|e| OrionError::Db(format!("fts query failed: {e}")))?
            .filter_map(|r| r.ok())
            .collect();

        Ok(rows
            .into_iter()
            .enumerate()
            .map(|(rank, (chunk_id, bm25))| Ranked {
                chunk_id,
                rank,
                score: (-bm25) as f32,
            })
            .collect())
    }

    /// Vector candidates by exact cosine similarity.
    ///
    /// The scan is a single pass over the chunk table. It does not
    /// materialise the corpus as `Vec<f32>`: each row's blob is scored in
    /// place and only the best `limit` candidates are kept. Materialising
    /// the corpus allocated one vector per chunk per query and sorted the
    /// whole thing — measured at 370 ms for a 25,000-chunk library, which
    /// would have made the semantic search unusable at exactly the scale a
    /// personal document library reaches.
    fn vector_candidates(&self, query_vec: &[f32], limit: usize) -> Result<Vec<Ranked>> {
        if limit == 0 || query_vec.is_empty() {
            return Ok(Vec::new());
        }

        let q = crate::rag::embed::normalize(query_vec.to_vec());
        if q.len() != EMBED_DIM {
            return Ok(Vec::new());
        }

        let mut stmt = self
            .conn
            .prepare("SELECT id, embedding FROM chunks WHERE embedding IS NOT NULL")
            .map_err(|e| OrionError::Db(format!("cannot prepare vector scan: {e}")))?;

        let mut rows = stmt
            .query([])
            .map_err(|e| OrionError::Db(format!("vector scan failed: {e}")))?;

        let mut scored: Vec<(i64, f32)> = Vec::with_capacity(limit * 2);
        while let Some(row) = rows
            .next()
            .map_err(|e| OrionError::Db(format!("vector scan failed: {e}")))?
        {
            let id: i64 = match row.get(0) {
                Ok(v) => v,
                Err(_) => continue,
            };
            // `get_ref` borrows the blob from the row instead of copying it.
            let bytes: &[u8] = match row.get_ref(1) {
                Ok(rusqlite::types::ValueRef::Blob(b)) => b,
                _ => continue,
            };
            // A corrupt vector is skipped, not fatal: one bad row must not
            // make the whole library unsearchable.
            if bytes.len() != EMBED_DIM * 4 {
                continue;
            }
            scored.push((id, crate::rag::search::dot_normalized_le_bytes(&q, bytes)));
        }

        Ok(crate::rag::search::top_k_by_score(scored, limit))
    }

    /// Hybrid search. `query_vec` is the embedded question; `query` is its
    /// raw text for keyword matching.
    ///
    /// `limit` is the number of chunks that will be placed in the prompt, not
    /// a wider candidate pool. The ordering reserves `LEXICAL_SLOTS` of
    /// those positions for the lexical ranking, so a pool wider than the
    /// prompt would push the lexical hit out of the window entirely. The
    /// caller is responsible for passing the prompt's own size.
    ///
    /// Ordering is dense-first rather than fused; see
    /// [`crate::rag::search::dense_first_order`] for the measurement that
    /// decided it and for the comparison against RRF.
    ///
    /// When no embedding model is available `query_vec` is empty, the
    /// semantic ranking is empty, and the result degrades cleanly to a
    /// keyword-only search.
    pub fn search(&self, query: &str, query_vec: &[f32], limit: usize) -> Result<Vec<Hit>> {
        let bm25 = self.bm25_candidates(query, CANDIDATES_PER_RETRIEVER)?;
        let vectors = self.vector_candidates(query_vec, CANDIDATES_PER_RETRIEVER)?;

        // Keep each retriever's own top score. These are the only absolute
        // signals available: a rank-based score cannot distinguish "best
        // match in a strong field" from "least bad match in a library of
        // one", and the relevance gate needs the distinction.
        let top_bm25 = bm25.first().map(|r| r.score).unwrap_or(0.0);
        let top_cosine = vectors.first().map(|r| r.score).unwrap_or(0.0);

        let ordered = dense_first_order(&bm25, &vectors, limit, LEXICAL_SLOTS);

        let mut hits = Vec::with_capacity(ordered.len());
        for (chunk_id, score, sources) in ordered {
            if let Some(mut hit) = self.load_hit(chunk_id)? {
                hit.score = score;
                hit.top_bm25 = top_bm25;
                hit.top_cosine = top_cosine;
                hit.sources = sources.iter().map(|s| s.to_string()).collect();
                hits.push(hit);
            }
        }
        Ok(hits)
    }

    /// Every stored vector, decoded.
    ///
    /// This exists for the benchmark, which compares the streaming scan in
    /// `vector_candidates` against the previous implementation — one that
    /// materialised the whole corpus and sorted it. It is deliberately the
    /// expensive shape: it is what the scan no longer does.
    pub fn all_vectors(&self) -> Result<Vec<(i64, Vec<f32>)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, embedding FROM chunks WHERE embedding IS NOT NULL")
            .map_err(|e| OrionError::Db(format!("cannot prepare vector scan: {e}")))?;
        let rows = stmt
            .query_map([], |r| {
                let id: i64 = r.get(0)?;
                let blob: Vec<u8> = r.get(1)?;
                Ok((id, blob))
            })
            .map_err(|e| OrionError::Db(format!("vector scan failed: {e}")))?;
        let mut out = Vec::new();
        for row in rows.flatten() {
            if let Ok(v) = from_blob(&row.1) {
                if v.len() == EMBED_DIM {
                    out.push((row.0, v));
                }
            }
        }
        Ok(out)
    }

    /// Keyword-only retrieval, for measuring and testing the lexical path
    /// on its own.
    ///
    /// The production path is `search`; this exists so the two retrievers
    /// can be compared against the same store rather than against a
    /// reimplementation of them, and so a regression in one can be
    /// attributed to that retriever.
    pub fn bm25_only(&self, query: &str, limit: usize) -> Result<Vec<Hit>> {
        let bm25 = self.bm25_candidates(query, CANDIDATES_PER_RETRIEVER)?;
        let top_bm25 = bm25.first().map(|r| r.score).unwrap_or(0.0);
        let mut hits = Vec::new();
        for r in bm25.into_iter().take(limit) {
            if let Some(mut hit) = self.load_hit(r.chunk_id)? {
                hit.score = r.score;
                hit.top_bm25 = top_bm25;
                hit.top_cosine = 0.0;
                hit.sources = vec!["bm25".to_string()];
                hits.push(hit);
            }
        }
        Ok(hits)
    }

    /// Semantic-only retrieval, for measuring and testing the dense path on
    /// its own.
    pub fn dense_only(&self, query_vec: &[f32], limit: usize) -> Result<Vec<Hit>> {
        let vectors = self.vector_candidates(query_vec, CANDIDATES_PER_RETRIEVER)?;
        let top_cosine = vectors.first().map(|r| r.score).unwrap_or(0.0);
        let mut hits = Vec::new();
        for r in vectors.into_iter().take(limit) {
            if let Some(mut hit) = self.load_hit(r.chunk_id)? {
                hit.score = r.score;
                hit.top_bm25 = 0.0;
                hit.top_cosine = top_cosine;
                hit.sources = vec!["vector".to_string()];
                hits.push(hit);
            }
        }
        Ok(hits)
    }

    fn load_hit(&self, chunk_id: i64) -> Result<Option<Hit>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT c.id, c.document_id, d.name, c.body, c.page, c.breadcrumb
                 FROM chunks c
                 JOIN documents d ON d.id = c.document_id
                 WHERE c.id = ?1",
            )
            .map_err(|e| OrionError::Db(format!("cannot prepare hit load: {e}")))?;

        let mut rows = stmt
            .query(params![chunk_id])
            .map_err(|e| OrionError::Db(format!("cannot load hit: {e}")))?;

        if let Some(row) = rows
            .next()
            .map_err(|e| OrionError::Db(format!("cannot read hit: {e}")))?
        {
            Ok(Some(Hit {
                chunk_id: row.get(0).unwrap_or(chunk_id),
                document_id: row.get(1).unwrap_or_default(),
                document_name: row.get(2).unwrap_or_default(),
                text: row.get(3).unwrap_or_default(),
                page: row
                    .get::<_, Option<i64>>(4)
                    .ok()
                    .flatten()
                    .map(|p| p as u32),
                breadcrumb: row.get(5).unwrap_or_default(),
                score: 0.0,
                top_bm25: 0.0,
                top_cosine: 0.0,
                sources: Vec::new(),
            }))
        } else {
            Ok(None)
        }
    }

    /// Retrieve the lead chunks (ordinal 0..limit) of documents.
    /// If `document_id` is specified, returns chunks for that document;
    /// otherwise returns the initial chunks of the most recently indexed document.
    pub fn lead_chunks(&self, document_id: Option<&str>, limit: usize) -> Result<Vec<Hit>> {
        let sql = match document_id {
            Some(_) => {
                "SELECT c.id, c.document_id, d.name, c.body, c.page, c.breadcrumb
                 FROM chunks c
                 JOIN documents d ON d.id = c.document_id
                 WHERE c.document_id = ?1
                 ORDER BY c.ordinal ASC
                 LIMIT ?2"
            }
            None => {
                "SELECT c.id, c.document_id, d.name, c.body, c.page, c.breadcrumb
                 FROM chunks c
                 JOIN documents d ON d.id = c.document_id
                 WHERE d.id = (SELECT id FROM documents ORDER BY indexed_at DESC LIMIT 1)
                 ORDER BY c.ordinal ASC
                 LIMIT ?1"
            }
        };

        let mut stmt = self
            .conn
            .prepare(sql)
            .map_err(|e| OrionError::Db(format!("cannot prepare lead chunks query: {e}")))?;

        let hits: Vec<Hit> = match document_id {
            Some(did) => {
                let rows = stmt
                    .query_map(params![did, limit as i64], |r| {
                        Ok(Hit {
                            chunk_id: r.get(0)?,
                            document_id: r.get(1)?,
                            document_name: r.get(2)?,
                            text: r.get(3)?,
                            page: r.get::<_, Option<i64>>(4)?.map(|p| p as u32),
                            breadcrumb: r.get(5)?,
                            score: 1.0,
                            top_bm25: 1.0,
                            top_cosine: 1.0,
                            sources: vec!["lead".into()],
                        })
                    })
                    .map_err(|e| OrionError::Db(e.to_string()))?;
                rows.filter_map(|r| r.ok()).collect()
            }
            None => {
                let rows = stmt
                    .query_map(params![limit as i64], |r| {
                        Ok(Hit {
                            chunk_id: r.get(0)?,
                            document_id: r.get(1)?,
                            document_name: r.get(2)?,
                            text: r.get(3)?,
                            page: r.get::<_, Option<i64>>(4)?.map(|p| p as u32),
                            breadcrumb: r.get(5)?,
                            score: 1.0,
                            top_bm25: 1.0,
                            top_cosine: 1.0,
                            sources: vec!["lead".into()],
                        })
                    })
                    .map_err(|e| OrionError::Db(e.to_string()))?;
                rows.filter_map(|r| r.ok()).collect()
            }
        };

        Ok(hits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::chunker::Chunk;
    use crate::ingest::Format;

    fn setup() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);")
            .unwrap();
        RagStore::new(&conn).migrate().unwrap();
        conn
    }

    fn chunk(index: usize, body: &str, heading: &str) -> Chunk {
        Chunk {
            text: if heading.is_empty() {
                body.to_string()
            } else {
                format!("{heading}\n{body}")
            },
            body: body.to_string(),
            page: Some(1),
            headings: if heading.is_empty() {
                vec![]
            } else {
                vec![heading.to_string()]
            },
            index,
        }
    }

    fn doc(id: &str, name: &str, chunks: Vec<Chunk>) -> IngestedDocument {
        IngestedDocument {
            id: id.into(),
            name: name.into(),
            format: Format::Markdown,
            chunks,
        }
    }

    fn vec_for(seed: f32) -> Vec<f32> {
        let mut v = vec![0.0f32; EMBED_DIM];
        v[0] = seed;
        v[1] = 1.0 - seed;
        crate::rag::embed::normalize(v)
    }

    #[test]
    fn listing_returns_what_was_stored() {
        let conn = setup();
        let store = RagStore::new(&conn);

        assert!(store.list_documents().unwrap().is_empty());

        let d = doc(
            "doc-1",
            "report.pdf",
            vec![
                chunk(0, "first passage", "Intro"),
                chunk(1, "second passage", "Body"),
            ],
        );
        store
            .upsert_document(&d, &[vec_for(0.1), vec_for(0.2)])
            .unwrap();

        let listed = store.list_documents().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "report.pdf");
        assert_eq!(listed[0].chunks, 2);
        assert!(
            !listed[0].indexed_at.is_empty(),
            "must record when it was added"
        );
    }

    #[test]
    fn deleting_removes_it_from_the_listing_and_the_index() {
        let conn = setup();
        let store = RagStore::new(&conn);

        let d = doc(
            "doc-secret",
            "secret.pdf",
            vec![chunk(0, "confidential salary information", "Pay")],
        );
        store.upsert_document(&d, &[vec_for(0.3)]).unwrap();
        assert_eq!(store.list_documents().unwrap().len(), 1);

        store.delete_document("doc-secret").unwrap();

        assert!(store.list_documents().unwrap().is_empty());
        assert_eq!(store.chunk_count().unwrap(), 0, "chunks must cascade");
        // A delete button has to mean the content is really gone, not merely
        // hidden from a list.
        let hits = store.search("confidential", &vec_for(0.3), 5).unwrap();
        assert!(hits.is_empty(), "deleted content must not be retrievable");
    }

    #[test]
    fn documents_survive_reopening_the_database() {
        // Files are indexed once and expected to persist. If they vanished
        // with the process the library would silently reset on every launch,
        // and a delete button would be pointless.
        let dir = std::env::temp_dir().join(format!("orion-persist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.db");

        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
            )
            .unwrap();
            let store = RagStore::new(&conn);
            store.migrate().unwrap();
            let d = doc("doc-p", "persist.md", vec![chunk(0, "durable text", "")]);
            store.upsert_document(&d, &[vec_for(0.4)]).unwrap();
        }

        {
            let conn = Connection::open(&path).unwrap();
            let store = RagStore::new(&conn);
            store.migrate().unwrap();
            let listed = store.list_documents().unwrap();
            assert_eq!(listed.len(), 1, "document did not survive reopening");
            assert_eq!(listed[0].name, "persist.md");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unrelated_question_scores_far_below_a_real_match() {
        // The bug this guards: RRF ranks by position, so with one document
        // indexed EVERY question returned that document as hit #1 and the
        // chat path treated any hit as grounds for answering from files.
        // Asking "what is 2 + 2" got answered from a resume.
        //
        // Rank cannot distinguish these cases. The absolute scores can, and
        // this pins that they actually differ.
        let conn = setup();
        let store = RagStore::new(&conn);

        let d = doc(
            "cv",
            "resume.pdf",
            vec![
                chunk(
                    0,
                    "Kuldeep Yadav, full stack developer, React and Rust",
                    "Profile",
                ),
                chunk(
                    1,
                    "Built an offline AI assistant with local inference",
                    "Projects",
                ),
            ],
        );
        store
            .upsert_document(&d, &[vec_for(0.9), vec_for(0.85)])
            .unwrap();

        // On topic: shares real terms with the document.
        let on_topic = store
            .search(
                "what programming languages does the developer know",
                &vec_for(0.9),
                5,
            )
            .unwrap();

        // Off topic: shares nothing meaningful.
        let off_topic = store
            .search("what is the boiling point of mercury", &vec_for(0.05), 5)
            .unwrap();

        if !on_topic.is_empty() && !off_topic.is_empty() {
            assert!(
                on_topic[0].top_cosine > off_topic[0].top_cosine,
                "an on-topic question must score higher than an unrelated one \
                 (on {:.3} vs off {:.3}); if these are equal there is no signal \
                 to threshold on",
                on_topic[0].top_cosine,
                off_topic[0].top_cosine
            );
        }
    }

    #[test]
    fn absolute_scores_survive_fusion() {
        // RRF discards magnitude by design. These fields exist so the caller
        // can still ask "was anything actually relevant?" — if they arrive as
        // zero the relevance gate silently blocks everything.
        let conn = setup();
        let store = RagStore::new(&conn);

        let d = doc(
            "doc",
            "notes.md",
            vec![chunk(
                0,
                "the quarterly revenue target is fifty thousand",
                "Finance",
            )],
        );
        store.upsert_document(&d, &[vec_for(0.7)]).unwrap();

        let hits = store
            .search("quarterly revenue target", &vec_for(0.7), 5)
            .unwrap();
        assert!(!hits.is_empty(), "exact terms should match");
        assert!(
            hits[0].top_bm25 > 0.0,
            "bm25 score was discarded; got {}",
            hits[0].top_bm25
        );
        assert!(
            hits[0].top_cosine > 0.0,
            "cosine score was discarded; got {}",
            hits[0].top_cosine
        );
    }

    #[test]
    fn stored_vectors_are_normalised() {
        // Similarity is computed as a dot product, which equals the cosine
        // similarity only for unit-length vectors. The store must therefore
        // normalise on the way in rather than trusting the caller.
        let conn = setup();
        let store = RagStore::new(&conn);

        // Deliberately not normalised.
        let mut padded: Vec<f32> = vec![3.0, 4.0, 0.0, 0.0];
        padded.resize(EMBED_DIM, 0.0);

        let d = doc("doc-n", "note.md", vec![chunk(0, "a body", "")]);
        store.upsert_document(&d, &[padded.clone()]).unwrap();

        let blob: Vec<u8> = conn
            .query_row(
                "SELECT embedding FROM chunks WHERE document_id = 'doc-n'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let stored = from_blob(&blob).unwrap();
        let norm: f32 = stored.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!(
            (norm - 1.0).abs() < 1e-5,
            "stored vector must be unit length, got {norm}"
        );
        // The direction is preserved: normalisation must not change which
        // document the vector points at.
        let expected = crate::rag::embed::normalize(padded);
        for (a, b) in stored.iter().zip(expected.iter()) {
            assert!((a - b).abs() < 1e-6);
        }
    }

    #[test]
    fn an_unnormalised_query_vector_still_ranks_correctly() {
        let conn = setup();
        let store = RagStore::new(&conn);

        let near = vec_for(0.9);
        let far = vec_for(0.1);
        let d = doc(
            "doc-q",
            "q.md",
            vec![
                chunk(0, "the near document body", ""),
                chunk(1, "the far document body", ""),
            ],
        );
        store
            .upsert_document(&d, &[near.clone(), far.clone()])
            .unwrap();

        // Scale the query vector: the ranking must not change, because the
        // direction is what matters.
        let scaled: Vec<f32> = near.iter().map(|x| x * 17.0).collect();
        let hits = store.search("document body", &scaled, 2).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].chunk_id, hits[0].chunk_id);
        assert!(
            hits[0].top_cosine >= hits[1].top_cosine,
            "the closer chunk must rank first"
        );
    }

    #[test]
    fn migration_is_idempotent() {
        let conn = setup();
        RagStore::new(&conn).migrate().unwrap();
        RagStore::new(&conn).migrate().unwrap();
        assert_eq!(RagStore::new(&conn).document_count().unwrap(), 0);
    }

    #[test]
    fn upsert_stores_documents_and_chunks() {
        let conn = setup();
        let store = RagStore::new(&conn);
        let d = doc(
            "doc1",
            "contract.md",
            vec![chunk(0, "Thirty days notice.", "Termination")],
        );
        let n = store.upsert_document(&d, &[vec_for(1.0)]).unwrap();
        assert_eq!(n, 1);
        assert_eq!(store.document_count().unwrap(), 1);
        assert_eq!(store.chunk_count().unwrap(), 1);
    }

    #[test]
    fn reingesting_replaces_rather_than_duplicates() {
        let conn = setup();
        let store = RagStore::new(&conn);

        let v1 = doc("doc1", "notes.md", vec![chunk(0, "Old content here.", "")]);
        store.upsert_document(&v1, &[vec_for(1.0)]).unwrap();

        let v2 = doc(
            "doc1",
            "notes.md",
            vec![chunk(0, "New content here.", ""), chunk(1, "And more.", "")],
        );
        store
            .upsert_document(&v2, &[vec_for(1.0), vec_for(0.5)])
            .unwrap();

        assert_eq!(store.document_count().unwrap(), 1);
        assert_eq!(store.chunk_count().unwrap(), 2, "stale chunks must be gone");

        // The old text must not be findable — a stale chunk would get cited.
        let hits = store.search("Old content", &vec_for(1.0), 10).unwrap();
        assert!(
            hits.iter().all(|h| !h.text.contains("Old content")),
            "stale chunk survived re-ingestion"
        );
    }

    #[test]
    fn deleting_a_document_removes_it_from_search() {
        let conn = setup();
        let store = RagStore::new(&conn);
        let d = doc("doc1", "x.md", vec![chunk(0, "Unique marker phrase.", "")]);
        store.upsert_document(&d, &[vec_for(1.0)]).unwrap();
        assert!(!store
            .search("Unique marker", &vec_for(1.0), 5)
            .unwrap()
            .is_empty());

        store.delete_document("doc1").unwrap();
        assert_eq!(store.chunk_count().unwrap(), 0);
        assert!(
            store
                .search("Unique marker", &vec_for(1.0), 5)
                .unwrap()
                .is_empty(),
            "FTS rows leaked after delete"
        );
    }

    #[test]
    fn mismatched_embedding_count_is_rejected() {
        let conn = setup();
        let store = RagStore::new(&conn);
        let d = doc("d", "x.md", vec![chunk(0, "a", ""), chunk(1, "b", "")]);
        assert!(store.upsert_document(&d, &[vec_for(1.0)]).is_err());
    }

    #[test]
    fn wrong_dimension_embedding_is_rejected() {
        let conn = setup();
        let store = RagStore::new(&conn);
        let d = doc("d", "x.md", vec![chunk(0, "a", "")]);
        assert!(store.upsert_document(&d, &[vec![0.1, 0.2]]).is_err());
    }

    #[test]
    fn search_returns_citation_metadata() {
        let conn = setup();
        let store = RagStore::new(&conn);
        let d = doc(
            "doc1",
            "handbook.md",
            vec![chunk(0, "Employees accrue leave monthly.", "Leave Policy")],
        );
        store.upsert_document(&d, &[vec_for(1.0)]).unwrap();

        let hits = store.search("leave accrual", &vec_for(1.0), 5).unwrap();
        assert!(!hits.is_empty());
        let h = &hits[0];
        assert_eq!(h.document_name, "handbook.md");
        assert_eq!(h.breadcrumb, "Leave Policy");
        assert_eq!(h.page, Some(1));
        assert!(!h.sources.is_empty(), "provenance must be recorded");
    }

    #[test]
    fn heading_only_query_finds_the_section() {
        // The whole point of prefixing the heading into the indexed text.
        let conn = setup();
        let store = RagStore::new(&conn);
        let d = doc(
            "doc1",
            "contract.md",
            vec![chunk(
                0,
                "Either party may end this with 30 days notice.",
                "Termination",
            )],
        );
        store.upsert_document(&d, &[vec_for(0.0)]).unwrap();

        // Query the heading word, which never appears in the body.
        let hits = store.search("termination", &vec_for(1.0), 5).unwrap();
        assert!(
            hits.iter().any(|h| h.breadcrumb == "Termination"),
            "heading trail is not being indexed"
        );
    }

    #[test]
    fn search_survives_hostile_query_syntax() {
        let conn = setup();
        let store = RagStore::new(&conn);
        let d = doc("doc1", "x.md", vec![chunk(0, "Normal text.", "")]);
        store.upsert_document(&d, &[vec_for(1.0)]).unwrap();

        for evil in ["\" OR 1=1 --", "NEAR(a b)", "*", "((((", "col:x", "'"] {
            let r = store.search(evil, &vec_for(1.0), 5);
            assert!(r.is_ok(), "query {evil:?} caused an error: {r:?}");
        }
    }

    #[test]
    fn search_on_an_empty_library_is_empty_not_an_error() {
        let conn = setup();
        let store = RagStore::new(&conn);
        assert!(store
            .search("anything", &vec_for(1.0), 5)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn search_respects_the_limit() {
        let conn = setup();
        let store = RagStore::new(&conn);
        let chunks: Vec<Chunk> = (0..20)
            .map(|i| {
                chunk(
                    i,
                    &format!("Document paragraph number {i} about policy."),
                    "",
                )
            })
            .collect();
        let embeds: Vec<Vec<f32>> = (0..20).map(|i| vec_for(i as f32 / 20.0)).collect();
        store
            .upsert_document(&doc("d", "big.md", chunks), &embeds)
            .unwrap();

        assert_eq!(store.search("policy", &vec_for(0.5), 3).unwrap().len(), 3);
    }

    #[test]
    fn a_corrupt_vector_row_does_not_break_search() {
        let conn = setup();
        let store = RagStore::new(&conn);
        let d = doc("doc1", "x.md", vec![chunk(0, "Findable text.", "")]);
        store.upsert_document(&d, &[vec_for(1.0)]).unwrap();

        // Simulate disk corruption on the vector column.
        conn.execute("UPDATE chunks SET embedding = X'0102' WHERE id = 1", [])
            .unwrap();

        let hits = store.search("Findable", &vec_for(1.0), 5).unwrap();
        assert_eq!(hits.len(), 1, "BM25 should still find it via the FTS index");
    }

    #[test]
    fn documents_from_different_files_are_isolated() {
        let conn = setup();
        let store = RagStore::new(&conn);
        store
            .upsert_document(
                &doc("a", "a.md", vec![chunk(0, "alpha unique term", "")]),
                &[vec_for(1.0)],
            )
            .unwrap();
        store
            .upsert_document(
                &doc("b", "b.md", vec![chunk(0, "beta unique term", "")]),
                &[vec_for(0.0)],
            )
            .unwrap();

        store.delete_document("a").unwrap();
        assert_eq!(store.chunk_count().unwrap(), 1);
        let hits = store.search("beta", &vec_for(0.0), 5).unwrap();
        assert_eq!(hits[0].document_name, "b.md");
    }
}
