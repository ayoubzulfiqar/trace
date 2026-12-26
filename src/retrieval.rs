//! Phase 1: Hybrid retrieval (SQLite FTS5 BM25 + graph + optional local
//! semantic embeddings + optional learned usefulness).
//!
//! All capabilities are opt-in via `[retrieval]` in `.trace/config.toml` and
//! remain strictly local-first (no remote API calls, no telemetry leaving disk).
//!
//! Local embeddings note: rather than bundling a multi-hundred-MB neural
//! runtime (`candle` / `fastembed-rs` / `onnxruntime`) that fails in offline
//! builds, the default local backend (`local-subword-v1`) builds deterministic
//! L2-normalized 256-dim dense vectors over symbol names, docstrings, leading
//! comments, identifiers, and character n-grams, cached under `.trace/models/`
//! and stored in SQLite's `symbol_embeddings` table. It works 100% offline.

use crate::humanize::now_ms;
use crate::store::TraceStore;
use crate::structural::StructuralGraph;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Dimensionality of the built-in offline embedding backend.
pub const EMBEDDING_DIM: usize = 256;

/// Identifier of the active local embedding model.
pub const LOCAL_EMBEDDING_MODEL: &str = "local-subword-v1";

/// Identifier and cache path for the opt-in neural embedding model.
pub const NEURAL_EMBEDDING_MODEL: &str = "bge-small-en-v1.5";
pub const NEURAL_MODEL_REL_DIR: &str = ".trace/models/bge-small-en-v1.5";

/// Validate the configured `[retrieval] embeddings_backend`.
///
/// Default builds omit the ONNX runtime, so selecting `"neural"` returns an
/// explicit error instructing the user to rebuild with `--features neural-embeddings`.
pub fn validate_embedding_backend(root: &Path) -> Result<&'static str, String> {
    let cfg = crate::config::TraceConfig::load(root).unwrap_or_default();
    if cfg.retrieval.embeddings_backend.eq_ignore_ascii_case("neural") {
        #[cfg(not(feature = "neural-embeddings"))]
        {
            return Err(
                "neural embeddings requested ([retrieval] embeddings_backend = \"neural\"), \
                 but this binary was built without `--features neural-embeddings`. \
                 Rebuild with `cargo build --release --features neural-embeddings` \
                 or set `embeddings_backend = \"subword\"`."
                    .to_string(),
            );
        }
        #[cfg(feature = "neural-embeddings")]
        {
            return Ok(NEURAL_EMBEDDING_MODEL);
        }
    }
    Ok(LOCAL_EMBEDDING_MODEL)
}

/// Check whether a verified local neural model artifact exists under `.trace/models/`.
///
/// The default build keeps zero ONNX/candle dependencies so offline builds stay
/// fast and portable. Even when `embeddings_backend = "neural"` is configured,
/// query paths never call remote APIs and fall back cleanly to `local-subword-v1`.
pub fn active_embedding_model(root: &Path) -> &'static str {
    let cfg = crate::config::TraceConfig::load(root).unwrap_or_default();
    if cfg.retrieval.embeddings_backend.eq_ignore_ascii_case("neural") {
        let model_dir = root.join(NEURAL_MODEL_REL_DIR);
        let weights = model_dir.join("model.onnx");
        let sha_file = model_dir.join("sha256.txt");
        if weights.is_file() && sha_file.is_file() && !EMBEDDING_FALLBACK_LOGGED.swap(true, Ordering::Relaxed) {
            eprintln!(
                "trace: neural model found at {} but this build omits the ONNX runtime; falling back to {}",
                model_dir.display(),
                LOCAL_EMBEDDING_MODEL
            );
        }
    }
    LOCAL_EMBEDDING_MODEL
}

/// Maximum usefulness boost applied so learned ranking never overrides graph evidence.
pub const MAX_LEARNED_BOOST: f64 = 0.05;

/// Reciprocal Rank Fusion constant.
pub const RRF_K: f64 = 60.0;

static EMBEDDING_FALLBACK_LOGGED: AtomicBool = AtomicBool::new(false);

/// Per-entry retrieval signal breakdown attached additively when `[retrieval] hybrid = true`.
///
/// Compact single-letter keys keep payload overhead small:
/// `b` = BM25, `g` = graph, `s` = semantic, `l` = learned usefulness (2-decimal rounded).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct RetrievalSignals {
    pub b: f64,
    pub g: f64,
    pub s: f64,
    pub l: f64,
}

/// Extract leading doc/comment text right above a 1-based line in `source`.
pub fn leading_doc_text(source: &str, line: usize) -> String {
    if line == 0 {
        return String::new();
    }
    let lines: Vec<&str> = source.lines().collect();
    let idx = line.saturating_sub(1).min(lines.len());
    let mut collected = Vec::new();
    let mut i = idx;
    while i > 0 {
        i -= 1;
        let trimmed = lines[i].trim();
        let is_comment = trimmed.starts_with("///")
            || trimmed.starts_with("//!")
            || trimmed.starts_with("//")
            || trimmed.starts_with('#')
            || trimmed.starts_with('*')
            || trimmed.starts_with("/*")
            || trimmed.starts_with("\"\"\"")
            || trimmed.starts_with("'''");
        if is_comment {
            let cleaned = trimmed
                .trim_start_matches(['/', '!', '#', '*', ' '])
                .trim_end_matches("*/")
                .trim_matches(['"', '\''])
                .trim();
            if !cleaned.is_empty() {
                collected.push(cleaned);
            }
            if collected.len() >= 8 {
                break;
            }
        } else if trimmed.is_empty() && collected.is_empty() {
            continue;
        } else {
            break;
        }
    }
    collected.reverse();
    collected.join(" ")
}

/// Split camelCase / snake_case / path text into lowercase stemmed-ish tokens.
pub fn tokenize(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = text.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c.is_ascii_alphanumeric() {
            if c.is_ascii_uppercase()
                && !cur.is_empty()
                && i > 0
                && chars[i - 1].is_ascii_lowercase()
            {
                out.push(cur.to_ascii_lowercase());
                cur.clear();
            }
            cur.push(c);
        } else if !cur.is_empty() {
            out.push(cur.to_ascii_lowercase());
            cur.clear();
        }
    }
    if !cur.is_empty() {
        out.push(cur.to_ascii_lowercase());
    }
    out.into_iter().filter(|t| t.len() >= 2).collect()
}

/// Light suffix stemming for better lexical/semantic overlap offline.
fn stem(tok: &str) -> String {
    for suffix in ["ation", "tion", "ment", "ness", "ing", "ers", "ies", "ed", "es", "s"] {
        if tok.len() > suffix.len() + 2 {
            if let Some(base) = tok.strip_suffix(suffix) {
                return base.to_string();
            }
        }
    }
    tok.to_string()
}

/// Very small offline concept expansion dictionary so plain-English queries
/// (e.g. "authentication", "refund", "billing") match related code concepts
/// even without exact symbol-name overlap.
fn concept_groups(tok: &str) -> &'static [&'static str] {
    match tok {
        "auth" | "authn" | "authenticate" | "authentication" | "login" | "signin" | "session"
        | "credential" | "jwt" | "bearer" | "token" | "verify" | "claim" | "claims" | "expiry" => {
            &["auth", "token", "claim", "verify", "bearer", "expiry", "session", "perm"]
        }
        "authz" | "permission" | "permissions" | "rbac" | "role" | "access" => {
            &["rbac", "permission", "role", "access", "auth"]
        }
        "pay" | "payment" | "billing" | "charge" | "invoice" | "money" | "currency" | "tax"
        | "price" | "pricing" | "discount" | "refund" | "ledger" => {
            &["charge", "billing", "invoice", "tax", "price", "discount", "refund", "ledger"]
        }
        "order" | "checkout" | "cart" | "purchase" | "cancel" => {
            &["order", "checkout", "create", "cancel", "save", "find"]
        }
        "email" | "mail" | "notify" | "notification" | "message" | "alert" | "dispatch" => {
            &["email", "notify", "template", "dispatch", "enqueue", "send", "render"]
        }
        "error" | "err" | "fail" | "failure" | "retry" | "retryable" | "exception" => {
            &["error", "retry", "retryable", "format", "status"]
        }
        "page" | "paging" | "paginate" | "pagination" | "cursor" | "limit" => {
            &["page", "cursor", "limit", "normalize", "encode"]
        }
        "config" | "configuration" | "settings" | "timeout" | "region" | "env" => {
            &["config", "timeout", "region", "load", "default"]
        }
        _ => &[],
    }
}

/// Hash a feature into `(bucket, sign)` (signed random projection / feature hashing).
fn feature_bucket(feat: &str) -> (usize, f32) {
    let h = crate::scan::content_hash(feat.as_bytes());
    let idx = (h as usize) % EMBEDDING_DIM;
    let sign = if (h >> 63) == 0 { 1.0 } else { -1.0 };
    (idx, sign)
}

/// Common programming verbs and nouns damped (0.3x) in BM25 and subword similarity.
pub const CODE_STOPWORDS: &[&str] = &[
    "build", "check", "config", "create", "data", "delete", "filter", "find", "format", "get",
    "handle", "helper", "info", "init", "item", "json", "list", "load", "make", "map", "option",
    "parse", "process", "read", "reduce", "run", "save", "search", "set", "sort", "update",
    "util", "utils", "validate", "value", "write",
];

/// Return whether `tok` is a built-in code stopword or in user `extra_stopwords`.
pub fn is_code_stopword(tok: &str, extra_stopwords: &[String]) -> bool {
    let lower = tok.to_ascii_lowercase();
    CODE_STOPWORDS.binary_search(&lower.as_str()).is_ok()
        || extra_stopwords
            .iter()
            .any(|s| s.eq_ignore_ascii_case(&lower))
}

/// Compute a deterministic L2-normalized local dense embedding vector.
pub fn embed_text(text: &str) -> Vec<f32> {
    embed_text_with_stopwords(text, &[])
}

/// Compute a deterministic L2-normalized embedding vector, damping stopword dimensions by 0.3x.
pub fn embed_text_with_stopwords(text: &str, extra_stopwords: &[String]) -> Vec<f32> {
    let mut vec = vec![0.0f32; EMBEDDING_DIM];
    for tok in tokenize(text) {
        let damp = if is_code_stopword(&tok, extra_stopwords) {
            0.3f32
        } else {
            1.0f32
        };
        let s = stem(&tok);
        let (i, sg) = feature_bucket(&format!("t:{tok}"));
        vec[i] += sg * 2.0 * damp;
        let (si, ssg) = feature_bucket(&format!("s:{s}"));
        vec[si] += ssg * 1.5 * damp;

        // Character 3-grams for morphological similarity.
        let bytes = tok.as_bytes();
        if bytes.len() >= 3 {
            for win in bytes.windows(3) {
                if let Ok(g) = std::str::from_utf8(win) {
                    let (gi, gsg) = feature_bucket(&format!("g:{g}"));
                    vec[gi] += gsg * 0.4 * damp;
                }
            }
        }

        // Concept bridge features (local, deterministic, zero network).
        for related in concept_groups(&tok).iter().chain(concept_groups(&s)) {
            let (ci, csg) = feature_bucket(&format!("c:{related}"));
            vec[ci] += csg * 1.25 * damp;
        }
    }
    let norm = vec.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        for x in &mut vec {
            *x /= norm;
        }
    }
    vec
}

/// Cosine similarity between two L2-normalized vectors, clamped to `[0.0, 1.0]`.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    (dot as f64).clamp(0.0, 1.0)
}

fn encode_f32_le(v: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(v.len() * 4);
    for x in v {
        bytes.extend_from_slice(&x.to_le_bytes());
    }
    bytes
}

fn decode_f32_le(bytes: &[u8]) -> Vec<f32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect()
}

/// Incrementally sync FTS5 `bm25` rows for changed and removed files.
pub fn sync_bm25_delta(
    store: &mut TraceStore,
    root: &Path,
    upserts: &[(String, crate::structural::IndexedFile)],
    removed: &[String],
) -> Result<usize, String> {
    let tx = store.conn.transaction().map_err(|e| e.to_string())?;
    let mut count = 0usize;
    for rel in removed {
        tx.execute("DELETE FROM bm25 WHERE rel_path = ?1", params![rel])
            .map_err(|e| e.to_string())?;
    }
    for (rel, indexed) in upserts {
        tx.execute("DELETE FROM bm25 WHERE rel_path = ?1", params![rel])
            .map_err(|e| e.to_string())?;
        let source = std::fs::read_to_string(root.join(rel)).unwrap_or_default();
        let mut stmt = tx
            .prepare_cached(
                "INSERT INTO bm25 (rel_path, symbol_name, qualified_name, doc_text)
                 VALUES (?1, ?2, ?3, ?4)",
            )
            .map_err(|e| e.to_string())?;
        for sym in &indexed.facts.symbols {
            let doc = leading_doc_text(&source, sym.line);
            let q = sym.qualified_name();
            let full_doc = format!("{} {} {}", rel.replace('/', " "), sym.signature, doc);
            stmt.execute(params![rel, &sym.name, q, full_doc])
                .map_err(|e| e.to_string())?;
            count += 1;
        }
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(count)
}

/// Rebuild the entire `bm25` FTS5 table from `graph`.
pub fn reindex_bm25(root: &Path, graph: &StructuralGraph) -> Result<usize, String> {
    let mut store = TraceStore::open(&root.join(".trace/trace.db")).map_err(|e| e.to_string())?;
    let tx = store.conn.transaction().map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM bm25", []).map_err(|e| e.to_string())?;
    let mut count = 0usize;
    {
        let mut stmt = tx
            .prepare_cached(
                "INSERT INTO bm25 (rel_path, symbol_name, qualified_name, doc_text)
                 VALUES (?1, ?2, ?3, ?4)",
            )
            .map_err(|e| e.to_string())?;
        for (rel, indexed) in graph.files() {
            let source = std::fs::read_to_string(root.join(rel)).unwrap_or_default();
            for sym in &indexed.facts.symbols {
                let doc = leading_doc_text(&source, sym.line);
                let q = sym.qualified_name();
                let full_doc = format!("{} {} {}", rel.replace('/', " "), sym.signature, doc);
                stmt.execute(params![rel, &sym.name, q, full_doc])
                    .map_err(|e| e.to_string())?;
                count += 1;
            }
        }
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(count)
}

/// Build an FTS5 MATCH expression safely from arbitrary user query text.
fn fts_query(raw: &str) -> Option<String> {
    let mut seen = HashSet::new();
    let mut terms = Vec::new();
    for tok in tokenize(raw) {
        if seen.insert(tok.clone()) {
            terms.push(format!("\"{tok}\"*"));
        }
        if terms.len() >= 16 {
            break;
        }
    }
    (!terms.is_empty()).then(|| terms.join(" OR "))
}

/// Query BM25 FTS5 returning `(rel_path, qualified_name) -> normalized score (0..1]`.
pub fn query_bm25(root: &Path, query: &str, limit: usize) -> HashMap<(String, String), f64> {
    query_bm25_with_options(root, query, limit, &[], true)
}

/// Query BM25 FTS5 with stopword IDF damping (0.3x) and non-source file damping (0.5x).
pub fn query_bm25_with_options(
    root: &Path,
    query: &str,
    limit: usize,
    extra_stopwords: &[String],
    include_non_source: bool,
) -> HashMap<(String, String), f64> {
    let Some(match_expr) = fts_query(query) else {
        return HashMap::new();
    };
    let q_tokens = tokenize(query);
    let distinctive: Vec<String> = q_tokens
        .iter()
        .filter(|t| !is_code_stopword(t, extra_stopwords))
        .cloned()
        .collect();
    let db_path = root.join(".trace/trace.db");
    if !db_path.is_file() {
        return HashMap::new();
    }
    let Ok(store) = TraceStore::open(&db_path) else {
        return HashMap::new();
    };
    let Ok(mut stmt) = store.conn.prepare(
        "SELECT rel_path, qualified_name, bm25(bm25) AS score
         FROM bm25
         WHERE bm25 MATCH ?1
         ORDER BY score
         LIMIT ?2",
    ) else {
        return HashMap::new();
    };
    let rows = match stmt.query_map(params![match_expr, limit as i64], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, f64>(2)?,
        ))
    }) {
        Ok(r) => r,
        Err(_) => return HashMap::new(),
    };
    let mut raw_hits: Vec<(String, String, f64)> = rows.filter_map(Result::ok).collect();
    if raw_hits.is_empty() {
        return HashMap::new();
    }
    // Weight non-source files (0.5x) and stopword-only matches (0.3x).
    for (rel, qname, score) in &mut raw_hits {
        let mut w = 1.0f64;
        if !crate::structural::classify_source_class(rel).is_source() {
            w *= 0.5;
        }
        if !distinctive.is_empty() {
            let hay = format!("{} {}", rel.to_ascii_lowercase(), qname.to_ascii_lowercase());
            if !distinctive.iter().any(|d| hay.contains(d.as_str())) {
                w *= 0.3;
            }
        } else if !q_tokens.is_empty() {
            w *= 0.3;
        }
        // FTS5 bm25() is negative (more negative = better); scale magnitude by weight.
        *score *= w;
    }
    raw_hits.sort_by(|a, b| a.2.partial_cmp(&b.2).unwrap_or(std::cmp::Ordering::Equal));
    let mut out = HashMap::new();
    for (rank, (rel, qname, _)) in raw_hits.into_iter().enumerate() {
        let is_src = crate::structural::classify_source_class(&rel).is_source();
        if !include_non_source && !is_src {
            continue;
        }
        let mut rrf = (RRF_K / (RRF_K + rank as f64 + 1.0)).clamp(0.0, 1.0);
        if !is_src {
            rrf *= 0.5;
        }
        if !distinctive.is_empty() {
            let hay = format!("{} {}", rel.to_ascii_lowercase(), qname.to_ascii_lowercase());
            if !distinctive.iter().any(|d| hay.contains(d.as_str())) {
                rrf *= 0.3;
            }
        }
        out.entry((rel, qname)).or_insert(rrf);
    }
    out
}

/// Precompute local embeddings for every symbol in `graph`, caching model
/// metadata under `.trace/models/` and vectors inside `symbol_embeddings`.
pub fn build_embeddings(root: &Path, graph: &StructuralGraph) -> Result<(usize, String), String> {
    let models_dir = root.join(".trace/models");
    std::fs::create_dir_all(&models_dir)
        .map_err(|e| format!("failed to create {}: {e}", models_dir.display()))?;
    let meta_path = models_dir.join(format!("{LOCAL_EMBEDDING_MODEL}.json"));
    let meta = serde_json::json!({
        "model": LOCAL_EMBEDDING_MODEL,
        "dim": EMBEDDING_DIM,
        "offline": true,
        "updated_ms": now_ms(),
    });
    std::fs::write(&meta_path, serde_json::to_string_pretty(&meta).unwrap())
        .map_err(|e| format!("failed to write {}: {e}", meta_path.display()))?;

    let mut store = TraceStore::open(&root.join(".trace/trace.db")).map_err(|e| e.to_string())?;
    let tx = store.conn.transaction().map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM symbol_embeddings", [])
        .map_err(|e| e.to_string())?;
    let mut count = 0usize;
    {
        let mut stmt = tx
            .prepare_cached(
                "INSERT OR REPLACE INTO symbol_embeddings
                 (rel_path, symbol_name, qualified_name, line, model, dim, vector)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )
            .map_err(|e| e.to_string())?;
        for (rel, indexed) in graph.files() {
            let source = std::fs::read_to_string(root.join(rel)).unwrap_or_default();
            for sym in &indexed.facts.symbols {
                let doc = leading_doc_text(&source, sym.line);
                let q = sym.qualified_name();
                let payload = format!("{} {} {} {}", sym.name, q, sym.signature, doc);
                let vec = embed_text(&payload);
                let blob = encode_f32_le(&vec);
                stmt.execute(params![
                    rel,
                    &sym.name,
                    q,
                    sym.line as i64,
                    LOCAL_EMBEDDING_MODEL,
                    EMBEDDING_DIM as i64,
                    blob,
                ])
                .map_err(|e| e.to_string())?;
                count += 1;
            }
        }
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok((count, meta_path.display().to_string()))
}

/// Query local embeddings by cosine similarity against `task_description`.
/// Returns `(rel_path, qualified_name, line) -> similarity`.
pub fn query_embeddings(root: &Path, task_description: &str, limit: usize) -> Vec<(String, String, usize, f64)> {
    query_embeddings_with_options(root, task_description, limit, &[], true)
}

/// Query local embeddings with stopword damping (0.3x) and optional non-source exclusion.
pub fn query_embeddings_with_options(
    root: &Path,
    task_description: &str,
    limit: usize,
    extra_stopwords: &[String],
    include_non_source: bool,
) -> Vec<(String, String, usize, f64)> {
    let db_path = root.join(".trace/trace.db");
    if !db_path.is_file() {
        return Vec::new();
    }
    let Ok(store) = TraceStore::open(&db_path) else {
        return Vec::new();
    };
    let Ok(mut stmt) = store.conn.prepare(
        "SELECT rel_path, qualified_name, line, vector FROM symbol_embeddings WHERE model = ?1",
    ) else {
        return Vec::new();
    };
    let qvec = embed_text_with_stopwords(task_description, extra_stopwords);
    let rows = match stmt.query_map(params![LOCAL_EMBEDDING_MODEL], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)? as usize,
            r.get::<_, Vec<u8>>(3)?,
        ))
    }) {
        Ok(r) => r,
        Err(_) => {
            if !EMBEDDING_FALLBACK_LOGGED.swap(true, Ordering::Relaxed) {
                eprintln!("trace: embeddings table unavailable; skipping semantic retrieval signal");
            }
            return Vec::new();
        }
    };
    let mut hits: Vec<(String, String, usize, f64)> = rows
        .filter_map(Result::ok)
        .filter_map(|(rel, qname, line, blob)| {
            let is_src = crate::structural::classify_source_class(&rel).is_source();
            if !include_non_source && !is_src {
                return None;
            }
            let v = decode_f32_le(&blob);
            let mut sim = cosine_similarity(&qvec, &v);
            if !is_src {
                sim *= 0.5;
            }
            (sim > 0.05).then_some((rel, qname, line, (sim * 1000.0).round() / 1000.0))
        })
        .collect();
    if hits.is_empty() && !EMBEDDING_FALLBACK_LOGGED.swap(true, Ordering::Relaxed) {
        eprintln!(
            "trace: no local embeddings found; run `trace embeddings build` to enable semantic scores"
        );
    }
    hits.sort_by(|a, b| b.3.partial_cmp(&a.3).unwrap_or(std::cmp::Ordering::Equal));
    hits.truncate(limit);
    hits
}

/// Record that symbols were returned by `get_task_context`.
pub fn record_returned_symbols(root: &Path, symbols: &[String]) {
    let db_path = root.join(".trace/trace.db");
    let Ok(store) = TraceStore::open(&db_path) else {
        return;
    };
    let ts = now_ms();
    for sym in symbols {
        let _ = store.conn.execute(
            "INSERT INTO symbol_usefulness (symbol_key, returned_count, queried_count, last_used_ms)
             VALUES (?1, 1, 0, ?2)
             ON CONFLICT(symbol_key) DO UPDATE SET
               returned_count = returned_count + 1,
               last_used_ms = ?2",
            params![sym, ts],
        );
    }
}

/// Record that the agent followed up by querying `symbol` in the same session.
pub fn record_queried_symbol(root: &Path, symbol: &str) {
    let db_path = root.join(".trace/trace.db");
    let Ok(store) = TraceStore::open(&db_path) else {
        return;
    };
    let ts = now_ms();
    let _ = store.conn.execute(
        "INSERT INTO symbol_usefulness (symbol_key, returned_count, queried_count, last_used_ms)
         VALUES (?1, 0, 1, ?2)
         ON CONFLICT(symbol_key) DO UPDATE SET
           queried_count = queried_count + 1,
           last_used_ms = ?2",
        params![symbol, ts],
    );
}

/// Load bounded usefulness boosts (`0.0..=MAX_LEARNED_BOOST`).
pub fn load_usefulness_boosts(root: &Path) -> HashMap<String, f64> {
    let db_path = root.join(".trace/trace.db");
    if !db_path.is_file() {
        return HashMap::new();
    }
    let Ok(store) = TraceStore::open(&db_path) else {
        return HashMap::new();
    };
    let Ok(mut stmt) = store
        .conn
        .prepare("SELECT symbol_key, returned_count, queried_count FROM symbol_usefulness")
    else {
        return HashMap::new();
    };
    let Ok(rows) = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)? as f64,
            r.get::<_, i64>(2)? as f64,
        ))
    }) else {
        return HashMap::new();
    };
    rows.filter_map(Result::ok)
        .filter(|(_, _, q)| *q > 0.0)
        .map(|(k, ret, q)| {
            let ratio = (q / ret.max(1.0)).clamp(0.0, 1.0);
            let boost = (ratio * MAX_LEARNED_BOOST * 1000.0).round() / 1000.0;
            (k, boost.min(MAX_LEARNED_BOOST))
        })
        .collect()
}

/// Reset all learned usefulness counters.
pub fn reset_usefulness(root: &Path) -> Result<usize, String> {
    let store = TraceStore::open(&root.join(".trace/trace.db")).map_err(|e| e.to_string())?;
    store
        .conn
        .execute("DELETE FROM symbol_usefulness", [])
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::scan_repo;
    use tempfile::TempDir;

    #[test]
    fn bm25_fts5_indexes_and_matches_docstrings_incrementally() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/auth.rs"),
            "/// Validates user credentials and bearer session tokens.\npub fn verify_jwt() -> bool { true }\n",
        )
        .unwrap();

        let (graph, _) = scan_repo(dir.path());
        let n = reindex_bm25(dir.path(), &graph).unwrap();
        assert_eq!(n, 1);

        let hits = query_bm25(dir.path(), "credentials session", 10);
        assert!(
            hits.contains_key(&("src/auth.rs".to_string(), "verify_jwt".to_string())),
            "hits: {hits:?}"
        );

        // Reindexing again replaces rows (no duplicates).
        let _ = reindex_bm25(dir.path(), &graph).unwrap();
        let store = TraceStore::open(&dir.path().join(".trace/trace.db")).unwrap();
        let count: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM bm25", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn local_embeddings_return_semantic_score_for_non_matching_wording() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/tokens.rs"),
            "/// Validate bearer token expiration for user login.\npub fn verify_token() -> bool { true }\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/pdf.rs"),
            "/// Export printable invoice graphics.\npub fn render_pdf() {}\n",
        )
        .unwrap();

        let (graph, _) = scan_repo(dir.path());
        let (count, meta) = build_embeddings(dir.path(), &graph).unwrap();
        assert_eq!(count, 2);
        assert!(Path::new(&meta).is_file());

        // Query wording shares no exact symbol name with `verify_token`.
        let hits = query_embeddings(dir.path(), "authentication credentials check", 5);
        assert!(!hits.is_empty(), "expected semantic hits");
        assert_eq!(hits[0].1, "verify_token", "hits: {hits:?}");
        assert!(hits[0].3 > 0.0);
    }

    #[test]
    fn usefulness_boost_is_capped_and_resettable() {
        let dir = TempDir::new().unwrap();
        let sym = vec!["verify_token".to_string()];
        record_returned_symbols(dir.path(), &sym);
        for _ in 0..20 {
            record_queried_symbol(dir.path(), "verify_token");
        }
        let boosts = load_usefulness_boosts(dir.path());
        let b = *boosts.get("verify_token").unwrap();
        assert!(b > 0.0 && b <= MAX_LEARNED_BOOST, "boost={b}");

        let deleted = reset_usefulness(dir.path()).unwrap();
        assert_eq!(deleted, 1);
        assert!(load_usefulness_boosts(dir.path()).is_empty());
    }
}
