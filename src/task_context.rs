//! `get_task_context` orchestration: one deterministic MCP call that replaces
//! a chain of sequential discovery calls.
//!
//! Steps (no LLM calls, fully offline):
//! 1. Lexically extract candidate file paths, qualified symbols, and
//!    identifiers from `task_description`.
//! 2. Query the [`StructuralGraph`] for definitions, callers, callees,
//!    imports/importers, and impacted modules.
//! 3. Rank entries with a composite score combining lexical match strength,
//!    graph centrality (in/out degree), git recency (when available), and
//!    proximity to `.architectural-rules.json`/`.yaml` rules.
//! 4. Return a compact payload honoring `max_tokens`.

use crate::invariant::RulesConfig;
use crate::model::normalize_rel;
use crate::structural::{path_has_prefix, split_qualified, StructuralGraph, Symbol, SymbolQuery};
use globset::GlobBuilder;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::process::Command;

/// Default token budget when callers omit `max_tokens`.
pub const DEFAULT_MAX_TOKENS: usize = 2000;

/// Minimum allowed token budget.
pub const MIN_MAX_TOKENS: usize = 64;

/// Maximum allowed token budget.
pub const MAX_MAX_TOKENS: usize = 32_000;

/// Slack threshold allowing a borderline entry that overshoots `max_tokens` by
/// less than 50 tokens to swap out the least-relevant already-included entry.
pub const BUDGET_SLACK_TOKENS: usize = 50;

/// Fill `payload.entries` from `ranked_entries` within `budget`.
/// When adding the next entry exceeds `budget` by less than `BUDGET_SLACK_TOKENS`,
/// evict the least-relevant already-included entry (if doing so restores fit)
/// so the borderline entry is preserved.
pub fn fill_budget_with_slack(
    payload: &mut TaskContext,
    ranked_entries: Vec<ContextEntry>,
    budget: usize,
) {
    let toks = |p: &TaskContext| {
        serde_json::to_string(p)
            .map(|s| estimate_tokens(&s))
            .unwrap_or(0)
    };
    for entry in ranked_entries {
        let entry_score = entry.relevance_score;
        payload.entries.push(entry);
        let cur = toks(payload);
        if cur > budget {
            let overshoot = cur - budget;
            if overshoot < BUDGET_SLACK_TOKENS && payload.entries.len() > 1 {
                let last = payload.entries.len() - 1;
                if let Some((drop_idx, drop_score)) = payload.entries[..last]
                    .iter()
                    .enumerate()
                    .min_by(|(ia, a), (ib, b)| {
                        a.relevance_score
                            .partial_cmp(&b.relevance_score)
                            .unwrap_or(std::cmp::Ordering::Equal)
                            .then_with(|| ib.cmp(ia))
                    })
                    .map(|(i, e)| (i, e.relevance_score))
                {
                    if drop_score < entry_score {
                        let removed = payload.entries.remove(drop_idx);
                        if toks(payload) <= budget {
                            payload.truncated = true;
                            continue;
                        }
                        payload.entries.insert(drop_idx, removed);
                    }
                }
            }
            payload.entries.pop();
            payload.truncated = true;
            break;
        }
    }
}

/// One ranked entry returned by `get_task_context`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ContextEntry {
    pub file: String,
    pub symbol: String,
    pub line_range: [usize; 2],
    pub kind: String,
    pub rationale: String,
    pub relevance_score: f64,
    /// Confidence tier for entries derived from graph edges (`tree_sitter`,
    /// `scip_resolved`, or `manifest_only`). Omitted for pure definitions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution_tier: Option<String>,
    /// Optional hybrid retrieval signal breakdown (present only when `[retrieval] hybrid = true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retrieval_signals: Option<crate::retrieval::RetrievalSignals>,
    /// Linked ADRs referencing this symbol or file (omitted when none exist).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub adrs: Vec<crate::adr::AdrSummary>,
}

/// Compact response payload for `get_task_context`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TaskContext {
    pub summary: String,
    pub entries: Vec<ContextEntry>,
    pub suggested_next_tools: Vec<String>,
    pub truncated: bool,
    /// Optional change risk summary derived from the top-ranked symbol
    /// (present only when `[risk] enabled = true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk_summary: Option<crate::risk::RiskSummary>,
}

/// Candidates extracted lexically from a task description.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ExtractedCandidates {
    pub file_paths: Vec<String>,
    pub qualified_symbols: Vec<String>,
    pub identifiers: Vec<String>,
}

const STOPWORDS: &[&str] = &[
    "a", "add", "all", "also", "an", "and", "any", "are", "as", "at", "be", "been", "before",
    "between", "both", "but", "by", "call", "called", "caller", "callers", "can", "change",
    "changes", "check", "class", "code", "create", "current", "data", "do", "does", "done", "each",
    "edit", "ensure", "error", "every", "existing", "file", "files", "fix", "for", "from",
    "function", "get", "give", "handle", "has", "have", "how", "if", "implement", "in", "into",
    "is", "it", "its", "keep", "like", "line", "list", "make", "method", "modify", "module",
    "more", "move", "must", "name", "need", "needs", "new", "not", "now", "of", "on", "one",
    "only", "or", "other", "our", "out", "over", "part", "pass", "path", "read", "refactor",
    "remove", "rename", "replace", "repo", "return", "run", "same", "save", "see", "set", "should",
    "show", "so", "some", "start", "support", "system", "task", "test", "tests", "than", "that",
    "the", "their", "them", "then", "there", "these", "this", "those", "through", "to", "tool",
    "type", "up", "update", "use", "used", "using", "value", "values", "via", "want", "was", "we",
    "when", "where", "which", "while", "who", "will", "with", "without", "work", "would", "write",
];

fn is_stopword(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    STOPWORDS.binary_search(&lower.as_str()).is_ok()
}

fn looks_like_file_path(token: &str) -> bool {
    if token.contains('/') && token.chars().any(|c| c.is_ascii_alphanumeric()) {
        return true;
    }
    if let Some((stem, ext)) = token.rsplit_once('.') {
        if !stem.is_empty()
            && !ext.is_empty()
            && ext.len() <= 8
            && crate::tree_sitter_detector::Lang::from_ext(ext).is_some()
        {
            return true;
        }
    }
    false
}

fn looks_code_like(token: &str) -> bool {
    if token.contains('_') {
        return true;
    }
    let has_upper = token.chars().any(|c| c.is_ascii_uppercase());
    let has_lower = token.chars().any(|c| c.is_ascii_lowercase());
    // camelCase or PascalCase identifier (avoid matching single capitalized sentence starters).
    if has_upper && has_lower {
        let rest_has_upper = token.chars().skip(1).any(|c| c.is_ascii_uppercase());
        if rest_has_upper {
            return true;
        }
    }
    false
}

/// Lightweight lexical extractor for task descriptions (no LLM call).
pub fn extract_candidates(task_description: &str) -> ExtractedCandidates {
    let mut file_paths = Vec::new();
    let mut qualified_symbols = Vec::new();
    let mut identifiers = Vec::new();

    let mut seen_files = HashSet::new();
    let mut seen_qual = HashSet::new();
    let mut seen_id = HashSet::new();

    // Split on whitespace and obvious delimiters, preserving `/`, `.`, `:`, `_`, `-`.
    for raw in task_description.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}' | '`' | '\'' | '"' | '?' | '!'
            )
    }) {
        let token = raw.trim_matches(|c: char| matches!(c, '.' | ':' | '-' | '*'));
        if token.len() < 2 {
            continue;
        }
        // Strip trailing line references like `src/foo.rs:42`.
        let cleaned = match token.rsplit_once(':') {
            Some((left, right))
                if !right.is_empty()
                    && right.chars().all(|c| c.is_ascii_digit())
                    && !left.ends_with(':') =>
            {
                left
            }
            _ => token,
        };

        if looks_like_file_path(cleaned) && !cleaned.contains("::") {
            let norm = normalize_rel(cleaned);
            if !norm.is_empty() && seen_files.insert(norm.clone()) {
                file_paths.push(norm);
            }
            continue;
        }

        if cleaned.contains("::")
            || (cleaned.contains('.')
                && cleaned.split('.').count() == 2
                && cleaned
                    .split('.')
                    .all(|p| !p.is_empty() && p.chars().all(|c| c.is_alphanumeric() || c == '_')))
        {
            let q = cleaned.to_string();
            if seen_qual.insert(q.clone()) {
                qualified_symbols.push(q);
            }
            let (_, simple) = split_qualified(cleaned);
            if simple.len() >= 2 && !is_stopword(simple) && seen_id.insert(simple.to_string()) {
                identifiers.push(simple.to_string());
            }
            continue;
        }

        let valid_ident = cleaned
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if !valid_ident {
            continue;
        }

        if cleaned.len() >= 3
            && (!is_stopword(cleaned) || looks_code_like(cleaned))
            && seen_id.insert(cleaned.to_string())
        {
            identifiers.push(cleaned.to_string());
        }
    }

    ExtractedCandidates {
        file_paths,
        qualified_symbols,
        identifiers,
    }
}

/// Approximate token count (conservative 4 chars/token heuristic).
pub fn estimate_tokens(text: &str) -> usize {
    text.chars().count().div_ceil(4)
}

/// Collect git commit recency timestamps (unix epoch seconds) per file when
/// inside a git repository. Fails gracefully with an empty map.
fn git_recency_map(root: &Path) -> HashMap<String, i64> {
    let output = Command::new("git")
        .args(["log", "-n", "200", "--name-only", "--format=__TS__%ct"])
        .current_dir(root)
        .output();
    let Ok(output) = output else {
        return HashMap::new();
    };
    if !output.status.success() {
        return HashMap::new();
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut map: HashMap<String, i64> = HashMap::new();
    let mut current_ts: i64 = 0;
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(ts) = trimmed.strip_prefix("__TS__") {
            current_ts = ts.parse::<i64>().unwrap_or(0);
        } else if current_ts > 0 {
            let norm = normalize_rel(trimmed);
            map.entry(norm).or_insert(current_ts);
        }
    }
    map
}

struct RuleSignals {
    forbidden_symbols: HashSet<String>,
    target_globs: Vec<globset::GlobMatcher>,
}

fn load_rule_signals(root: &Path) -> RuleSignals {
    let mut forbidden_symbols = HashSet::new();
    let mut target_globs = Vec::new();
    if let Ok(loaded) = RulesConfig::load(root) {
        for rule in &loaded.config.rules {
            for sym in &rule.forbidden_symbols {
                let (_, simple) = split_qualified(sym);
                forbidden_symbols.insert(simple.to_ascii_lowercase());
                forbidden_symbols.insert(sym.to_ascii_lowercase());
            }
            for pat in &rule.target_path {
                let expanded = if pat.contains('*') || pat.contains('?') || pat.contains('[') {
                    pat.clone()
                } else {
                    format!("{}/**", pat.trim_end_matches('/'))
                };
                if let Ok(glob) = GlobBuilder::new(&expanded).literal_separator(false).build() {
                    target_globs.push(glob.compile_matcher());
                }
            }
        }
    }
    RuleSignals {
        forbidden_symbols,
        target_globs,
    }
}

/// Source category used for per-file contribution capping and strict ranking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceBucket {
    ScipCaller,
    Caller,
    Callee,
    Importer,
    FieldReference,
    ExactMatch,
    PartialMatch,
    SameFileDef,
    Fallback,
}

impl SourceBucket {
    /// Rank priority (lower = higher priority).
    fn priority(self) -> u8 {
        match self {
            SourceBucket::ScipCaller => 0,
            SourceBucket::Caller => 1,
            SourceBucket::Callee => 2,
            SourceBucket::Importer => 3,
            SourceBucket::FieldReference => 4,
            SourceBucket::ExactMatch => 5,
            SourceBucket::PartialMatch => 6,
            SourceBucket::SameFileDef => 7,
            SourceBucket::Fallback => 8,
        }
    }

    fn base_score(self) -> f64 {
        match self {
            SourceBucket::ScipCaller => 1.00,
            SourceBucket::Caller => 0.84,
            SourceBucket::Callee => 0.68,
            SourceBucket::Importer => 0.54,
            SourceBucket::FieldReference => 0.48,
            SourceBucket::ExactMatch => 0.42,
            SourceBucket::PartialMatch => 0.28,
            SourceBucket::SameFileDef => 0.12,
            SourceBucket::Fallback => 0.10,
        }
    }
}

/// Maximum entries contributed by one source bucket within a single file
/// when the budget is tight.
const MAX_PER_FILE_BUCKET: usize = 3;

/// Maximum entries contributed by one source bucket within a single file
/// when the ranked list comfortably fits within `max_tokens`.
const MAX_PER_FILE_BUCKET_HEADROOM: usize = 6;

struct CandidateRecord {
    file: String,
    symbol: String,
    line_start: usize,
    line_end: usize,
    kind: String,
    reasons: Vec<String>,
    bucket: SourceBucket,
    match_score: f64,
    degree: usize,
    resolution_tier: Option<String>,
}

fn tier_priority(tier: &str) -> u8 {
    match tier {
        "scip_resolved" => 0,
        "tree_sitter" => 1,
        "manifest_only" => 2,
        _ => 3,
    }
}

fn record_key(file: &str, symbol: &str, line: usize) -> (String, String, usize) {
    (file.to_string(), symbol.to_string(), line)
}

/// Build ranked, token-bounded task context from the structural graph.
pub fn build_task_context(
    root: &Path,
    graph: &StructuralGraph,
    task_description: &str,
    scope: Option<&str>,
    max_tokens: Option<usize>,
) -> TaskContext {
    let budget = max_tokens
        .unwrap_or(DEFAULT_MAX_TOKENS)
        .clamp(MIN_MAX_TOKENS, MAX_MAX_TOKENS);
    let norm_scope = scope
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_rel);
    let in_scope = |file: &str| {
        norm_scope
            .as_deref()
            .is_none_or(|p| path_has_prefix(file, p))
    };

    let candidates = extract_candidates(task_description);
    let trace_cfg = crate::config::TraceConfig::load(root).unwrap_or_default();
    let extra_stopwords = &trace_cfg.retrieval.extra_stopwords;
    let task_lower = task_description.to_ascii_lowercase();
    let mentions_non_source = crate::retrieval::tokenize(&task_lower).iter().any(|t| {
        matches!(
            t.as_str(),
            "test" | "tests" | "testing" | "bench" | "benchmark" | "benchmarks" | "example"
                | "examples" | "docs" | "doc" | "documentation"
        )
    });
    let names_non_source_file = candidates
        .file_paths
        .iter()
        .any(|fp| !crate::structural::classify_source_class(fp).is_source());
    let allow_non_source =
        trace_cfg.retrieval.include_non_source || mentions_non_source || names_non_source_file;
    let distinctive_tokens: Vec<String> = crate::retrieval::tokenize(task_description)
        .into_iter()
        .filter(|t| {
            t.len() >= 2
                && !is_stopword(t)
                && !crate::retrieval::is_code_stopword(t, extra_stopwords)
        })
        .collect();
    let hybrid_on = trace_cfg.retrieval.hybrid;
    let embeddings_on = hybrid_on && trace_cfg.retrieval.embeddings;
    let learned_on = hybrid_on && trace_cfg.retrieval.learned_ranking;
    let bm25_hits = if hybrid_on {
        crate::retrieval::query_bm25_with_options(
            root,
            task_description,
            24,
            extra_stopwords,
            allow_non_source,
        )
    } else {
        HashMap::new()
    };
    let semantic_hits = if embeddings_on {
        crate::retrieval::query_embeddings_with_options(
            root,
            task_description,
            16,
            extra_stopwords,
            allow_non_source,
        )
    } else {
        Vec::new()
    };
    let semantic_map: HashMap<(String, String), f64> = semantic_hits
        .iter()
        .map(|(f, q, _, s)| ((f.clone(), q.clone()), *s))
        .collect();
    let usefulness_boosts = if learned_on {
        crate::retrieval::load_usefulness_boosts(root)
    } else {
        HashMap::new()
    };
    let recency = git_recency_map(root);
    let newest_ts = recency.values().copied().max().unwrap_or(0);
    let oldest_ts = recency.values().copied().min().unwrap_or(newest_ts);
    let rule_signals = load_rule_signals(root);

    // Precompute per-file in/out degree approximations for centrality scoring.
    let mut file_in_degree: HashMap<String, usize> = HashMap::new();
    let mut symbol_in_degree: HashMap<String, usize> = HashMap::new();
    let mut symbol_out_degree: HashMap<String, usize> = HashMap::new();
    for edge in graph.call_edges() {
        *symbol_in_degree.entry(edge.callee.clone()).or_default() += 1;
        *symbol_out_degree.entry(edge.caller.clone()).or_default() += 1;
        *file_in_degree.entry(edge.from_file.to_string()).or_default() += 1;
    }

    let mut records: BTreeMap<(String, String, usize), CandidateRecord> = BTreeMap::new();
    let mut matched_files: HashSet<String> = HashSet::new();
    let mut matched_symbols: HashSet<String> = HashSet::new();
    let mut upsert = |file: &str,
                      symbol: &str,
                      line_start: usize,
                      line_end: usize,
                      kind: &str,
                      reason: String,
                      bucket: SourceBucket,
                      degree: usize,
                      resolution_tier: Option<&str>| {
        if !in_scope(file) {
            return;
        }
        // Bug B: exclude non-source files (test/bench/example/docs) unless opted in.
        if !allow_non_source
            && !file.contains(':')
            && !crate::structural::classify_source_class(file).is_source()
        {
            return;
        }
        // Bug A: never emit synthetic grammar nodes (`<module>`, `<anonymous>`, etc.)
        // as symbol entries. Collapse them into a single low-priority file entry.
        let (eff_symbol, eff_kind, eff_start, eff_end, eff_bucket) =
            if crate::structural::detect_synthetic_kind(symbol).is_some() {
                (file, "file", 1, 1, SourceBucket::Fallback)
            } else {
                (symbol, kind, line_start, line_end, bucket)
            };
        let score = eff_bucket.base_score();
        let key = record_key(file, eff_symbol, eff_start);
        match records.get_mut(&key) {
            Some(existing) => {
                if eff_bucket.priority() < existing.bucket.priority() {
                    existing.bucket = eff_bucket;
                    existing.match_score = score;
                    existing.kind = eff_kind.to_string();
                } else if score > existing.match_score {
                    existing.match_score = score;
                }
                existing.degree = existing.degree.max(degree);
                if let Some(new_tier) = resolution_tier {
                    let replace = match existing.resolution_tier.as_deref() {
                        None => true,
                        Some(old_tier) => tier_priority(new_tier) < tier_priority(old_tier),
                    };
                    if replace {
                        existing.resolution_tier = Some(new_tier.to_string());
                    }
                }
                if !existing.reasons.contains(&reason) {
                    existing.reasons.push(reason);
                }
            }
            None => {
                records.insert(
                    key,
                    CandidateRecord {
                        file: file.to_string(),
                        symbol: eff_symbol.to_string(),
                        line_start: eff_start,
                        line_end: eff_end.max(eff_start),
                        kind: eff_kind.to_string(),
                        reasons: vec![reason],
                        bucket: eff_bucket,
                        match_score: score,
                        degree,
                        resolution_tier: resolution_tier.map(str::to_string),
                    },
                );
            }
        }
    };

    // 1. Direct file path matches (low-priority same_file_definition prior only;
    //    never pollutes seed_symbols or outranks graph evidence).
    for fp in &candidates.file_paths {
        for path in graph.file_paths() {
            if path == fp || path.ends_with(&format!("/{fp}")) || path_has_prefix(path, fp) {
                matched_files.insert(path.to_string());
                if let Some(indexed) = graph.file(path) {
                    let deg = *file_in_degree.get(path).unwrap_or(&0);
                    let real_syms: Vec<&Symbol> = indexed
                        .facts
                        .symbols
                        .iter()
                        .filter(|s| !s.is_synthetic())
                        .collect();
                    if real_syms.is_empty() {
                        upsert(
                            path,
                            path,
                            1,
                            1,
                            "file",
                            format!("file matched `{fp}`"),
                            SourceBucket::Fallback,
                            deg,
                            None,
                        );
                    }
                    for sym in real_syms {
                        let q = sym.qualified_name();
                        let sdeg = *symbol_in_degree.get(&sym.name).unwrap_or(&0)
                            + *symbol_out_degree.get(&q).unwrap_or(&0);
                        upsert(
                            path,
                            &q,
                            sym.line,
                            sym.end_line,
                            sym.kind.as_str(),
                            format!("same_file_definition in `{fp}`"),
                            SourceBucket::SameFileDef,
                            sdeg,
                            None,
                        );
                    }
                }
            }
        }
    }

    // 2. Qualified symbol matches (exact lexical match; seeds graph expansion).
    for qsym in &candidates.qualified_symbols {
        for sym in graph.definitions(qsym) {
            let q = sym.qualified_name();
            let sdeg = *symbol_in_degree.get(&sym.name).unwrap_or(&0)
                + *symbol_out_degree.get(&q).unwrap_or(&0);
            upsert(
                &sym.file,
                &q,
                sym.line,
                sym.end_line,
                sym.kind.as_str(),
                format!("exact qualified match for `{qsym}`"),
                SourceBucket::ExactMatch,
                sdeg,
                None,
            );
            matched_symbols.insert(q);
            matched_files.insert(sym.file.to_string());
        }
    }

    // 3. Identifier matches via ranked symbol search.
    let mut seed_symbols: Vec<String> = matched_symbols.iter().cloned().collect();
    for ident in &candidates.identifiers {
        let hits = graph.find_symbols(&SymbolQuery {
            text: ident,
            kind: None,
            exported_only: false,
            path_prefix: norm_scope.as_deref(),
            limit: 6,
            include_synthetic: false,
        });
        for (sym, raw_score) in hits {
            if !allow_non_source && !crate::structural::classify_source_class(&sym.file).is_source()
            {
                continue;
            }
            if sym.is_synthetic() {
                continue;
            }
            // Only accept reasonably strong matches (avoid noisy 1-letter subsequence hits).
            let exact = sym.name.eq_ignore_ascii_case(ident);
            let is_substr = sym
                .name
                .to_ascii_lowercase()
                .contains(&ident.to_ascii_lowercase());
            if !exact && !is_substr && raw_score < 60 {
                continue;
            }
            let q = sym.qualified_name();
            let bucket = if exact {
                SourceBucket::ExactMatch
            } else {
                SourceBucket::PartialMatch
            };
            let sdeg = *symbol_in_degree.get(&sym.name).unwrap_or(&0)
                + *symbol_out_degree.get(&q).unwrap_or(&0);
            let reason = if exact {
                format!("exact match for `{ident}`")
            } else {
                format!("symbol matching `{ident}`")
            };
            upsert(
                &sym.file,
                &q,
                sym.line,
                sym.end_line,
                sym.kind.as_str(),
                reason,
                bucket,
                sdeg,
                None,
            );
            if exact || is_substr {
                seed_symbols.push(q.clone());
                matched_symbols.insert(q);
                matched_files.insert(sym.file.to_string());
            }
        }
    }

    // Also include files matching identifier substrings only when no symbols matched.
    if matched_files.is_empty() {
        for ident in &candidates.identifiers {
            let needle = ident.to_ascii_lowercase();
            for path in graph.file_paths() {
                if !in_scope(path) {
                    continue;
                }
                if path.to_ascii_lowercase().contains(&needle) {
                    matched_files.insert(path.to_string());
                    if let Some(indexed) = graph.file(path) {
                        for sym in &indexed.facts.symbols {
                            let q = sym.qualified_name();
                            let sdeg = *symbol_in_degree.get(&sym.name).unwrap_or(&0)
                                + *symbol_out_degree.get(&q).unwrap_or(&0);
                            upsert(
                                path,
                                &q,
                                sym.line,
                                sym.end_line,
                                sym.kind.as_str(),
                                format!("same_file_definition in `{path}`"),
                                SourceBucket::SameFileDef,
                                sdeg,
                                None,
                            );
                            seed_symbols.push(q);
                        }
                    }
                }
            }
        }
    }

    // 4. Expand callers, callees, and importers of seed symbols/files.
    //    Graph evidence strictly outranks exact name matches and same-file priors.
    seed_symbols.sort();
    seed_symbols.dedup();
    seed_symbols.truncate(16);

    for sym_name in &seed_symbols {
        for (edge, _) in graph.find_callers(sym_name).into_iter().take(20) {
            let sdeg = *symbol_in_degree.get(&edge.caller).unwrap_or(&0)
                + *symbol_out_degree.get(&edge.caller).unwrap_or(&0);
            let bucket = if edge.resolution_tier == crate::structural::ResolutionTier::ScipResolved
            {
                SourceBucket::ScipCaller
            } else {
                SourceBucket::Caller
            };
            upsert(
                &edge.from_file,
                &edge.caller,
                edge.line,
                edge.line,
                "caller",
                format!("calls `{sym_name}`"),
                bucket,
                sdeg,
                Some(edge.resolution_tier.as_str()),
            );
        }
        for edge in graph.find_callees(sym_name, None).into_iter().take(16) {
            let sdeg = *symbol_in_degree.get(&edge.callee).unwrap_or(&0);
            upsert(
                &edge.from_file,
                &edge.callee,
                edge.line,
                edge.line,
                "callee",
                format!("called by `{sym_name}`"),
                SourceBucket::Callee,
                sdeg,
                Some(edge.resolution_tier.as_str()),
            );
        }
        for fref in graph.find_field_refs(sym_name).into_iter().take(16) {
            let sdeg = *symbol_in_degree.get(&fref.owner).unwrap_or(&0)
                + *symbol_out_degree.get(&fref.owner).unwrap_or(&0);
            let reason = match &fref.field {
                Some(fld) => format!("field_reference `{}.{fld}`", fref.target),
                None => format!("references type `{}`", fref.target),
            };
            upsert(
                &fref.from_file,
                &fref.owner,
                fref.line,
                fref.line,
                "field_reference",
                reason,
                SourceBucket::FieldReference,
                sdeg,
                Some(fref.resolution_tier.as_str()),
            );
        }
    }

    let seed_files: Vec<String> = matched_files.iter().take(10).cloned().collect();
    for file in &seed_files {
        for hit in graph.find_importers(file).into_iter().take(12) {
            let deg = *file_in_degree.get(&*hit.import.from_file).unwrap_or(&0);
            upsert(
                &hit.import.from_file,
                "<module>",
                hit.import.line,
                hit.import.line,
                "importer",
                format!("imports `{file}`"),
                SourceBucket::Importer,
                deg,
                Some("tree_sitter"),
            );
        }
    }

    // 4b. When [topology] enabled = true and topology.sqlite exists, include
    //     cross-repo callers and impact for candidate symbols.
    let mut has_cross_repo = false;
    if crate::config::TraceConfig::load(root).is_ok_and(|c| c.topology.enabled)
        && root.join(crate::topology::TOPOLOGY_DB_REL).is_file()
    {
        if let Ok(topo) = crate::topology::TopologyStore::open_for_root(root) {
            let mut topo_syms: Vec<String> = seed_symbols
                .iter()
                .chain(candidates.qualified_symbols.iter())
                .chain(candidates.identifiers.iter())
                .cloned()
                .collect();
            topo_syms.sort();
            topo_syms.dedup();
            topo_syms.truncate(12);

            for sym_name in &topo_syms {
                if let Ok(impact) = topo.get_cross_repo_impact(sym_name) {
                    for def in impact.definitions.iter().take(4) {
                        let key_file = format!("{}:{}", def.project, def.file);
                        upsert(
                            &key_file,
                            &def.qualified_name,
                            def.line,
                            def.line,
                            "cross_repo_definition",
                            format!("defined in project `{}`", def.project),
                            SourceBucket::Importer,
                            1,
                            Some("tree_sitter"),
                        );
                        has_cross_repo = true;
                    }
                    for caller in impact.callers.iter().take(10) {
                        let key_file = format!("{}:{}", caller.project, caller.file);
                        let bucket = if caller.resolution_tier == "scip_resolved" {
                            SourceBucket::ScipCaller
                        } else {
                            SourceBucket::Caller
                        };
                        upsert(
                            &key_file,
                            &caller.caller,
                            caller.line,
                            caller.line,
                            "cross_repo_caller",
                            format!(
                                "cross-repo caller of `{sym_name}` in project `{}` ({})",
                                caller.project, caller.confidence
                            ),
                            bucket,
                            2,
                            Some(caller.resolution_tier.as_str()),
                        );
                        has_cross_repo = true;
                    }
                }
            }
        }
    }

    // 4d. When [infra] enabled = true and task mentions service/infra terms,
    //     include matching infrastructure nodes.
    if trace_cfg.infra.enabled && crate::infra::mentions_infra(task_description) {
        let ig = crate::infra::scan_infra(root, graph);
        for node in ig.nodes.into_iter().take(6) {
            upsert(
                &node.file,
                &node.name,
                node.line,
                node.line,
                &node.node_type,
                format!("infra node ({})", node.node_type),
                SourceBucket::Importer,
                1,
                None,
            );
        }
    }

    drop(upsert);

    // 4c. Hybrid retrieval expansion (BM25 + optional local semantic embeddings).
    if hybrid_on {
        // Only inject BM25-only fallback entries when graph evidence is sparse,
        // so wording-mismatch queries are rescued without crowding strong graph
        // matches with noisy same-file helpers. Existing entries still receive
        // their BM25 signal during scoring below.
        if records.len() < 8 {
            let mut sorted_bm25: Vec<(&(String, String), &f64)> = bm25_hits.iter().collect();
            sorted_bm25.sort_by(|a, b| {
                b.1.partial_cmp(a.1)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.0.0.cmp(&b.0.0))
                    .then_with(|| a.0.1.cmp(&b.0.1))
            });
            let budget_new = 8usize.saturating_sub(records.len());
            for ((rel, qname), _) in sorted_bm25.into_iter().take(budget_new) {
                if let Some(sym) = graph.file(rel).and_then(|indexed| {
                    indexed
                        .facts
                        .symbols
                        .iter()
                        .find(|s| s.qualified_name() == *qname)
                }) {
                    let sdeg = *symbol_in_degree.get(&sym.name).unwrap_or(&0)
                        + *symbol_out_degree.get(qname).unwrap_or(&0);
                    let key = record_key(rel, qname, sym.line);
                    records.entry(key).or_insert_with(|| CandidateRecord {
                        file: rel.to_string(),
                        symbol: qname.to_string(),
                        line_start: sym.line,
                        line_end: sym.end_line.max(sym.line),
                        kind: sym.kind.as_str().to_string(),
                        reasons: vec!["matched via BM25 FTS5 index".to_string()],
                        bucket: SourceBucket::PartialMatch,
                        match_score: SourceBucket::PartialMatch.base_score(),
                        degree: sdeg,
                        resolution_tier: None,
                    });
                }
            }
        }
        for (rel, qname, line, sim) in semantic_hits.iter().take(8) {
            if let Some(sym) = graph.file(rel).and_then(|indexed| {
                indexed
                    .facts
                    .symbols
                    .iter()
                    .find(|s| s.qualified_name() == *qname && s.line == *line)
            }) {
                let sdeg = *symbol_in_degree.get(&sym.name).unwrap_or(&0)
                    + *symbol_out_degree.get(qname).unwrap_or(&0);
                let key = record_key(rel, qname, sym.line);
                records.entry(key).or_insert_with(|| CandidateRecord {
                    file: rel.to_string(),
                    symbol: qname.to_string(),
                    line_start: sym.line,
                    line_end: sym.end_line.max(sym.line),
                    kind: sym.kind.as_str().to_string(),
                    reasons: vec![format!("semantic similarity ({sim:.2})")],
                    bucket: SourceBucket::PartialMatch,
                    match_score: SourceBucket::PartialMatch.base_score(),
                    degree: sdeg,
                    resolution_tier: None,
                });
            }
        }
    }

    // 5. Fallback: when lexical extraction yields nothing (e.g. generic task),
    //    surface top-degree symbols in scope so the agent still gets a starting map.
    if records.is_empty() {
        let mut fallback: Vec<&Symbol> = graph
            .symbols()
            .filter(|s| in_scope(&s.file) && s.exported)
            .collect();
        fallback.sort_by(|a, b| {
            let da = *symbol_in_degree.get(&a.name).unwrap_or(&0)
                + *symbol_out_degree.get(&a.qualified_name()).unwrap_or(&0);
            let db = *symbol_in_degree.get(&b.name).unwrap_or(&0)
                + *symbol_out_degree.get(&b.qualified_name()).unwrap_or(&0);
            db.cmp(&da)
                .then_with(|| a.file.cmp(&b.file))
                .then_with(|| a.line.cmp(&b.line))
        });
        for sym in fallback.into_iter().take(10) {
            let q = sym.qualified_name();
            let sdeg = *symbol_in_degree.get(&sym.name).unwrap_or(&0)
                + *symbol_out_degree.get(&q).unwrap_or(&0);
            let key = record_key(&sym.file, &q, sym.line);
            records.entry(key).or_insert_with(|| CandidateRecord {
                file: sym.file.to_string(),
                symbol: q,
                line_start: sym.line,
                line_end: sym.end_line.max(sym.line),
                kind: sym.kind.as_str().to_string(),
                reasons: vec!["high-centrality exported symbol in scope".to_string()],
                bucket: SourceBucket::Fallback,
                match_score: SourceBucket::Fallback.base_score(),
                degree: sdeg,
                resolution_tier: None,
            });
        }
    }

    // 6. Compute composite relevance score:
    //    graph/match tier (0.78) + centrality (0.10) + git recency (0.05) + rule proximity (0.07)
    //    This ensures graph evidence strictly outranks same-file priors.
    let max_degree = records.values().map(|r| r.degree).max().unwrap_or(1).max(1) as f64;
    let mut scored: Vec<(SourceBucket, ContextEntry)> = records
        .into_values()
        .map(|rec| {
            let centrality = (rec.degree as f64 / max_degree).min(1.0);
            let recency_score = match recency.get(&rec.file) {
                Some(&ts) if newest_ts > oldest_ts => {
                    ((ts - oldest_ts) as f64 / (newest_ts - oldest_ts) as f64).clamp(0.0, 1.0)
                }
                Some(_) => 0.5,
                None => 0.0,
            };
            let (_, simple) = split_qualified(&rec.symbol);
            let rule_sym_hit = rule_signals
                .forbidden_symbols
                .contains(&simple.to_ascii_lowercase())
                || rule_signals
                    .forbidden_symbols
                    .contains(&rec.symbol.to_ascii_lowercase());
            let rule_file_hit = rule_signals
                .target_globs
                .iter()
                .any(|m| m.is_match(&rec.file));
            let rule_score = if rule_sym_hit {
                1.0
            } else if rule_file_hit {
                0.6
            } else {
                0.0
            };

            let mut reasons = rec.reasons;
            if rule_sym_hit {
                reasons.push("referenced in architectural rules".into());
            } else if rule_file_hit {
                reasons.push("covered by architectural rule".into());
            }

            let source_weight = if !rec.file.contains(':')
                && !crate::structural::classify_source_class(&rec.file).is_source()
            {
                0.5
            } else {
                1.0
            };
            let graph_signal = ((rec.match_score * 0.78
                + centrality * 0.10
                + recency_score * 0.05
                + rule_score * 0.07)
                * source_weight)
                .clamp(0.0, 1.0);
            let bm25_sig = if hybrid_on {
                bm25_hits
                    .get(&(rec.file.clone(), rec.symbol.clone()))
                    .copied()
                    .unwrap_or(0.0)
                    * source_weight
            } else {
                0.0
            };
            let sem_sig = if embeddings_on {
                semantic_map
                    .get(&(rec.file.clone(), rec.symbol.clone()))
                    .copied()
                    .unwrap_or(0.0)
            } else {
                0.0
            };
            let learned_sig = if learned_on {
                usefulness_boosts
                    .get(&rec.symbol)
                    .or_else(|| usefulness_boosts.get(simple))
                    .copied()
                    .unwrap_or(0.0)
                    .min(crate::retrieval::MAX_LEARNED_BOOST)
            } else {
                0.0
            };
            // RRF-style additive blend keeping graph evidence dominant and
            // capping learned usefulness boost at MAX_LEARNED_BOOST (0.05).
            let mut composite = (graph_signal
                + if hybrid_on { bm25_sig * 0.08 + sem_sig * 0.12 + learned_sig } else { 0.0 })
                .clamp(0.0, 1.0);
            // Bug C: cap lexical/fallback matches with no distinctive token match at 0.30.
            let is_graph_neighbor = matches!(
                rec.bucket,
                SourceBucket::ScipCaller
                    | SourceBucket::Caller
                    | SourceBucket::Callee
                    | SourceBucket::FieldReference
                    | SourceBucket::Importer
            );
            if !distinctive_tokens.is_empty() && !is_graph_neighbor {
                let hay = format!(
                    "{} {}",
                    rec.file.to_ascii_lowercase(),
                    rec.symbol.to_ascii_lowercase()
                );
                if !distinctive_tokens.iter().any(|t| hay.contains(t.as_str())) {
                    composite = composite.min(0.30);
                }
            }
            let rounded = (composite * 100.0).round() / 100.0;
            let retrieval_signals = hybrid_on.then_some(crate::retrieval::RetrievalSignals {
                b: (bm25_sig * 100.0).round() / 100.0,
                g: (graph_signal * 100.0).round() / 100.0,
                s: (sem_sig * 100.0).round() / 100.0,
                l: (learned_sig * 100.0).round() / 100.0,
            });

            (
                rec.bucket,
                ContextEntry {
                    file: rec.file,
                    symbol: rec.symbol,
                    line_range: [rec.line_start, rec.line_end],
                    kind: rec.kind,
                    rationale: reasons.join("; "),
                    relevance_score: rounded,
                    resolution_tier: rec.resolution_tier,
                    retrieval_signals,
                    adrs: Vec::new(),
                },
            )
        })
        .collect();

    // Optional role-scoped reweighting for shared team graph views (no IAM):
    // - "security" emphasizes auth/crypto/secret/permission symbols
    // - "reviewer" emphasizes files modified in `git diff --name-only`
    let role = trace_cfg.shared_graph.role.trim().to_ascii_lowercase();
    let changed_files: HashSet<String> = if role == "reviewer" {
        std::process::Command::new("git")
            .args(["diff", "--name-only"])
            .current_dir(root)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .map(|l| l.trim().replace('\\', "/"))
                    .filter(|l| !l.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    } else {
        HashSet::new()
    };
    if role == "security" || role == "reviewer" {
        const SECURITY_TERMS: &[&str] = &[
            "auth", "token", "secret", "crypto", "jwt", "password", "permission", "rbac", "hash",
            "session", "sign", "verify",
        ];
        for (_bucket, entry) in &mut scored {
            let mut boost = 0.0;
            if role == "security" {
                let hay = format!("{} {}", entry.file, entry.symbol).to_ascii_lowercase();
                if SECURITY_TERMS.iter().any(|t| hay.contains(t)) {
                    boost = 0.15;
                }
            } else if role == "reviewer" && changed_files.contains(&entry.file) {
                boost = 0.15;
            }
            if boost > 0.0 {
                entry.relevance_score = ((entry.relevance_score + boost).clamp(0.0, 1.0) * 100.0).round() / 100.0;
                if entry.rationale.is_empty() {
                    entry.rationale = format!("role:{role}");
                } else {
                    entry.rationale.push_str(&format!("; role:{role}"));
                }
            }
        }
    }

    // Sort strictly by evidence tier first, then composite score, then deterministic tie-breakers.
    scored.sort_by(|(ba, a), (bb, b)| {
        ba.priority()
            .cmp(&bb.priority())
            .then_with(|| {
                b.relevance_score
                    .partial_cmp(&a.relevance_score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.line_range[0].cmp(&b.line_range[0]))
            .then_with(|| a.symbol.cmp(&b.symbol))
    });

    // Cap per-source contributions per file. Allow up to 5 per bucket when the
    // resulting payload fits within `budget`; tighten to 3 only when it would
    // otherwise exceed `budget`.
    let apply_cap = |cap: usize| -> Vec<ContextEntry> {
        let mut bucket_file_counts: HashMap<(u8, String), usize> = HashMap::new();
        let mut out: Vec<ContextEntry> = Vec::with_capacity(scored.len());
        for (bucket, entry) in &scored {
            let capped = matches!(
                bucket,
                SourceBucket::SameFileDef
                    | SourceBucket::PartialMatch
                    | SourceBucket::ScipCaller
                    | SourceBucket::Caller
                    | SourceBucket::Callee
                    | SourceBucket::FieldReference
            );
            if capped {
                let key = (
                    if matches!(bucket, SourceBucket::ScipCaller | SourceBucket::Caller) {
                        SourceBucket::Caller.priority()
                    } else {
                        bucket.priority()
                    },
                    entry.file.clone(),
                );
                let count = bucket_file_counts.entry(key).or_default();
                if *count >= cap {
                    continue;
                }
                *count += 1;
            }
            out.push(entry.clone());
        }
        out
    };

    let current_tokens = |p: &TaskContext| {
        serde_json::to_string(p)
            .map(|s| estimate_tokens(&s))
            .unwrap_or(0)
    };

    let attach_top_signals = |entries: &mut [ContextEntry]| {
        for entry in entries.iter_mut().skip(7) {
            entry.retrieval_signals = None;
        }
    };

    // Attach linked ADRs only when the project actually has ADR files (zero
    // payload overhead when no ADRs exist).
    let has_adrs = !crate::adr::list_decisions(root).is_empty();
    let attach_adrs = |entries: &mut [ContextEntry]| {
        if !has_adrs {
            return;
        }
        for entry in entries.iter_mut() {
            if entry.symbol != "<module>" {
                entry.adrs =
                    crate::adr::find_decisions_for_symbol(root, &entry.symbol, Some(&entry.file));
            }
        }
    };

    let mut headroom_entries = apply_cap(MAX_PER_FILE_BUCKET_HEADROOM);
    attach_top_signals(&mut headroom_entries);
    attach_adrs(&mut headroom_entries);
    let probe = TaskContext {
        summary: String::new(),
        entries: headroom_entries.clone(),
        suggested_next_tools: Vec::new(),
        truncated: false,
        risk_summary: None,
    };
    let ranked_entries = if current_tokens(&probe) <= budget {
        headroom_entries
    } else {
        let mut capped = apply_cap(MAX_PER_FILE_BUCKET);
        attach_top_signals(&mut capped);
        attach_adrs(&mut capped);
        capped
    };

    // Suggested follow-up tools based on what was found.
    let mut suggested_next_tools = Vec::new();
    if let Some(first) = ranked_entries.first() {
        if first.symbol != "<module>" {
            suggested_next_tools.push("find_impact".to_string());
        }
        suggested_next_tools.push("get_symbol_outline".to_string());
    }
    if ranked_entries
        .iter()
        .any(|e| e.rationale.contains("architectural rule"))
    {
        suggested_next_tools.push("eval_plan".to_string());
    } else {
        suggested_next_tools.push("search_decisions".to_string());
    }
    if !suggested_next_tools.contains(&"eval_plan".to_string()) {
        suggested_next_tools.push("eval_plan".to_string());
    }
    if has_cross_repo {
        suggested_next_tools.push("get_cross_repo_impact".to_string());
    }

    let total_candidates = ranked_entries.len();
    let distinct_files: HashSet<&str> = ranked_entries.iter().map(|e| e.file.as_str()).collect();
    let base_summary = format!(
        "Found {total_candidates} relevant symbol(s) across {} file(s) for task context (candidates: {} files, {} symbols).",
        distinct_files.len(),
        candidates.file_paths.len(),
        candidates.identifiers.len() + candidates.qualified_symbols.len(),
    );

    // Fill the budget strictly from the top of the ranked list and stop at
    // the first entry that does not fit (with slack swap for < BUDGET_SLACK_TOKENS overshoot).
    let mut payload = TaskContext {
        summary: base_summary,
        entries: Vec::new(),
        suggested_next_tools,
        truncated: false,
        risk_summary: None,
    };
    fill_budget_with_slack(&mut payload, ranked_entries, budget);
    if trace_cfg.risk.enabled {
        if let Some(top) = payload.entries.first() {
            let target = if top.symbol == "<module>" {
                top.file.as_str()
            } else {
                top.symbol.as_str()
            };
            payload.risk_summary = Some(crate::risk::assess_change_risk(root, graph, target).summary);
        }
    }
    if payload.truncated {
        let kept_files: HashSet<&str> = payload.entries.iter().map(|e| e.file.as_str()).collect();
        payload.summary = format!(
            "Showing top {} of {total_candidates} relevant symbol(s) across {} file(s) (truncated to fit ~{budget} tokens).",
            payload.entries.len(),
            kept_files.len(),
        );
    }
    if learned_on && !payload.entries.is_empty() {
        let syms: Vec<String> = payload.entries.iter().map(|e| e.symbol.clone()).collect();
        crate::retrieval::record_returned_symbols(root, &syms);
    }

    payload
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::scan_repo;
    use tempfile::TempDir;

    #[test]
    fn extract_candidates_finds_paths_qualified_and_identifiers() {
        let c = extract_candidates(
            "Update Store::open and processPayment in src/payments/service.ts to handle retry_limit",
        );
        assert!(c.file_paths.contains(&"src/payments/service.ts".to_string()));
        assert!(c.qualified_symbols.contains(&"Store::open".to_string()));
        assert!(c.identifiers.contains(&"processPayment".to_string()));
        assert!(c.identifiers.contains(&"retry_limit".to_string()));
        assert!(c.identifiers.contains(&"open".to_string()));
    }

    #[test]
    fn task_context_ranks_affected_symbols_and_respects_max_tokens() {
        let dir = TempDir::new().unwrap();
        let write = |rel: &str, content: &str| {
            let p = dir.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, content).unwrap();
        };
        write(
            "src/auth.rs",
            "pub fn validate_token(tok: &str) -> bool { check_sig(tok) }\nfn check_sig(_t: &str) -> bool { true }\n",
        );
        write(
            "src/handler.rs",
            "use crate::auth::validate_token;\npub fn login(tok: &str) -> bool { validate_token(tok) }\n",
        );
        write(
            "src/unrelated.rs",
            "pub fn format_date() {}\npub fn render_banner() {}\npub fn parse_csv() {}\n",
        );
        write(
            ".architectural-rules.json",
            r#"{"rules":[{"id":"auth-guard","target_path":"src/handler.rs","forbidden_symbols":["raw_sql"],"severity":"error","message":"no raw sql"}]}"#,
        );

        let (graph, _) = scan_repo(dir.path());
        let ctx = build_task_context(
            dir.path(),
            &graph,
            "Change validate_token to support expiry",
            None,
            Some(2000),
        );
        assert!(!ctx.entries.is_empty());
        let names: Vec<&str> = ctx.entries.iter().map(|e| e.symbol.as_str()).collect();
        assert!(names.contains(&"validate_token"), "missing validate_token: {names:?}");
        assert!(names.contains(&"login"), "missing caller login: {names:?}");
        assert!(
            !names.contains(&"render_banner"),
            "unrelated symbol should not appear: {names:?}"
        );

        let small = build_task_context(
            dir.path(),
            &graph,
            "Change validate_token to support expiry",
            None,
            Some(120),
        );
        assert!(small.truncated || small.entries.len() < ctx.entries.len());
        let full_len = serde_json::to_string(&ctx).unwrap().len();
        let small_len = serde_json::to_string(&small).unwrap().len();
        assert!(small_len < full_len, "expected smaller output: {small_len} vs {full_len}");
    }

    #[test]
    fn caller_outranks_same_file_helper_and_budget_stops_strictly() {
        let dir = TempDir::new().unwrap();
        let write = |rel: &str, content: &str| {
            let p = dir.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, content).unwrap();
        };
        write(
            "src/core.rs",
            "pub fn helper_c() {}\npub fn helper_d() {}\npub fn helper_e() {}\npub fn helper_f() {}\npub fn target_a() {}\n",
        );
        write(
            "src/consumer.rs",
            "use crate::core::target_a;\npub fn caller_b() { target_a(); }\n",
        );

        let (graph, _) = scan_repo(dir.path());
        let ctx = build_task_context(
            dir.path(),
            &graph,
            "update target_a in src/core.rs",
            None,
            Some(2000),
        );

        let idx_b = ctx
            .entries
            .iter()
            .position(|e| e.symbol == "caller_b")
            .expect("caller_b should be present");
        let idx_a = ctx
            .entries
            .iter()
            .position(|e| e.symbol == "target_a")
            .expect("target_a should be present");
        assert!(
            idx_b < idx_a,
            "caller_b ({idx_b}) must outrank exact match target_a ({idx_a}): {:?}",
            ctx.entries
        );
        if let Some(idx_c) = ctx.entries.iter().position(|e| e.symbol == "helper_c") {
            assert!(
                idx_b < idx_c && idx_a < idx_c,
                "caller_b ({idx_b}) and target_a ({idx_a}) must outrank same-file helper_c ({idx_c}): {:?}",
                ctx.entries
            );
        }

        // When budget has headroom, up to MAX_PER_FILE_BUCKET_HEADROOM (5)
        // same_file_definition priors from src/core.rs are allowed.
        let same_file_count = ctx
            .entries
            .iter()
            .filter(|e| {
                e.file == "src/core.rs"
                    && e.rationale.contains("same_file_definition")
                    && !e.rationale.contains("exact match")
            })
            .count();
        assert!(
            same_file_count <= MAX_PER_FILE_BUCKET_HEADROOM,
            "expected <= {MAX_PER_FILE_BUCKET_HEADROOM} same_file_definition entries, got {same_file_count}: {:?}",
            ctx.entries
        );

        // Strict top-down truncation: tight budget keeps caller_b and never backfills helper_c.
        let tight = build_task_context(
            dir.path(),
            &graph,
            "update target_a in src/core.rs",
            None,
            Some(140),
        );
        assert!(tight.truncated);
        assert_eq!(tight.entries[0].symbol, "caller_b");
        assert!(!tight.entries.iter().any(|e| e.symbol == "helper_c"));
    }

    #[test]
    fn budget_slack_includes_borderline_entry_and_drops_lowest_ranked() {
        let mk = |sym: &str, score: f64| ContextEntry {
            file: format!("src/{sym}.rs"),
            symbol: sym.to_string(),
            line_range: [1, 10],
            kind: "function".to_string(),
            rationale: "matched fixture".to_string(),
            relevance_score: score,
            resolution_tier: None,
            retrieval_signals: None,
            adrs: Vec::new(),
        };
        let high = mk("high_entry", 0.90);
        let low = mk("lowest_entry", 0.15);
        let borderline = mk("borderline_entry", 0.50);

        // Compute budget so `high + low` fits, while `high + low + borderline`
        // overshoots by ~1..49 tokens (< BUDGET_SLACK_TOKENS).
        let mut probe = TaskContext {
            summary: "s".into(),
            entries: vec![high.clone(), low.clone(), borderline.clone()],
            suggested_next_tools: Vec::new(),
            truncated: false,
            risk_summary: None,
        };
        let full_tok = estimate_tokens(&serde_json::to_string(&probe).unwrap());
        let budget = full_tok - 20;

        probe.entries.clear();
        probe.truncated = false;
        fill_budget_with_slack(&mut probe, vec![high, low, borderline], budget);

        let syms: Vec<&str> = probe.entries.iter().map(|e| e.symbol.as_str()).collect();
        assert!(syms.contains(&"high_entry"), "syms={syms:?}");
        assert!(syms.contains(&"borderline_entry"), "syms={syms:?}");
        assert!(!syms.contains(&"lowest_entry"), "syms={syms:?}");
        assert!(probe.truncated);
    }
}
