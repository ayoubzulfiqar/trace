//! Phase 3: SCIP ingestion using the official `scip` Rust crate.
//!
//! - Decodes `.scip` binary indexes through `scip::types::Index` + `protobuf`
//!   (no custom protobuf parser).
//! - Provides a thin per-language indexer registry that shells out to external
//!   SCIP indexers (`scip-typescript`, `scip-python`, `scip-java`, `rust-analyzer`,
//!   etc.) and skips languages cleanly with a reason when an indexer is missing
//!   (following the skip-with-reason pattern).
//! - Pilot CLI ingestion targets **TypeScript** and **Python** only; other
//!   languages retain their existing Tree-sitter edges with
//!   `resolution_tier = "tree_sitter"`.

use crate::config::TraceConfig;
use crate::model::normalize_rel;
use crate::store::{ScipEdgeRecord, TraceStore};
use crate::structural::{CallEdge, ResolutionTier, StructuralGraph, MODULE_SCOPE};
use protobuf::Message;
use scip::types::{Index, SymbolRole};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Languages enabled for SCIP ingestion beyond the initial TS/Python pilot.
pub const PILOT_LANGUAGES: &[&str] = &[
    "typescript",
    "python",
    "java",
    "go",
    "rust",
    "csharp",
    "kotlin",
];

/// Maturity label for a registered SCIP language integration.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ScipMaturity {
    Stable,
    Experimental,
    Unsupported,
}

impl ScipMaturity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Experimental => "experimental",
            Self::Unsupported => "unsupported",
        }
    }
}

/// Definition of one external SCIP indexer in the thin registry.
#[derive(Debug, Clone)]
pub struct IndexerSpec {
    pub lang: &'static str,
    pub default_binary: &'static str,
    pub default_args: &'static [&'static str],
    pub pilot_enabled: bool,
    pub maturity: ScipMaturity,
}

/// Per-language SCIP indexer registry.
///
/// The registry maps language names to external CLI indexers installed on the
/// user's machine. Missing binaries are reported as skipped rather than fatal.
pub const INDEXER_REGISTRY: &[IndexerSpec] = &[
    IndexerSpec {
        lang: "typescript",
        default_binary: "scip-typescript",
        default_args: &["index"],
        pilot_enabled: true,
        maturity: ScipMaturity::Experimental,
    },
    IndexerSpec {
        lang: "python",
        default_binary: "scip-python",
        default_args: &["index", "."],
        pilot_enabled: true,
        maturity: ScipMaturity::Experimental,
    },
    IndexerSpec {
        lang: "java",
        default_binary: "scip-java",
        default_args: &["index"],
        pilot_enabled: true,
        maturity: ScipMaturity::Experimental,
    },
    IndexerSpec {
        lang: "go",
        default_binary: "scip-go",
        default_args: &[],
        pilot_enabled: true,
        maturity: ScipMaturity::Experimental,
    },
    IndexerSpec {
        lang: "rust",
        default_binary: "rust-analyzer",
        default_args: &["scip", "."],
        pilot_enabled: true,
        maturity: ScipMaturity::Experimental,
    },
    IndexerSpec {
        lang: "csharp",
        default_binary: "scip-dotnet",
        default_args: &["index"],
        pilot_enabled: true,
        maturity: ScipMaturity::Experimental,
    },
    IndexerSpec {
        lang: "kotlin",
        default_binary: "scip-java",
        default_args: &["index"],
        pilot_enabled: true,
        maturity: ScipMaturity::Experimental,
    },
    IndexerSpec {
        lang: "ruby",
        default_binary: "scip-ruby",
        default_args: &[],
        pilot_enabled: false,
        maturity: ScipMaturity::Unsupported,
    },
];

/// Normalize language aliases (`ts`/`tsx` -> `typescript`, `py` -> `python`, `cs`/`c#` -> `csharp`, etc.).
pub fn canonical_lang(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ts" | "tsx" | "typescript" => "typescript".to_string(),
        "py" | "python" => "python".to_string(),
        "rs" | "rust" => "rust".to_string(),
        "js" | "javascript" => "javascript".to_string(),
        "cs" | "c#" | "csharp" | "c-sharp" => "csharp".to_string(),
        "kt" | "kts" | "kotlin" => "kotlin".to_string(),
        "golang" | "go" => "go".to_string(),
        other => other.to_string(),
    }
}

/// Status row returned by `trace scip status`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScipLanguageStatus {
    pub language: String,
    pub indexer: String,
    pub installed: bool,
    pub enabled: bool,
    pub maturity: ScipMaturity,
    pub scip_edges: usize,
}

/// Outcome of evaluating `trace scip status` exit-code rules.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScipStatusGate {
    /// Stable languages with 0 edges whose indexer is not installed (warn only unless `--strict`).
    pub warn_missing: Vec<String>,
    /// Stable languages with 0 edges that must fail `trace scip status` (installed, or `--strict`).
    pub fail: Vec<String>,
}

/// Evaluate `trace scip status` exit-code gating for `stable` languages:
/// - Indexer not on `PATH` (and not `--strict`) -> warn and exit 0
/// - Indexer on `PATH` with 0 `scip_edges` -> fail (exit non-zero)
/// - `--strict` -> fail regardless of whether the indexer is installed
pub fn evaluate_scip_status_gate(rows: &[ScipLanguageStatus], strict: bool) -> ScipStatusGate {
    let mut gate = ScipStatusGate::default();
    for r in rows {
        if r.maturity == ScipMaturity::Stable && r.scip_edges == 0 {
            if r.installed || strict {
                gate.fail.push(r.language.clone());
            } else {
                gate.warn_missing.push(r.language.clone());
            }
        }
    }
    gate
}

/// Return languages marked `stable` that currently have zero persisted `scip_resolved` edges.
pub fn unverified_stable_languages(rows: &[ScipLanguageStatus]) -> Vec<String> {
    evaluate_scip_status_gate(rows, true).fail
}

/// Inspect installed SCIP indexers and persisted SCIP edge counts per language.
pub fn scip_status(root: &Path) -> Vec<ScipLanguageStatus> {
    let cfg = TraceConfig::load(root).unwrap_or_default();
    let mut counts: HashMap<String, usize> = HashMap::new();
    let db_path = root.join(".trace/trace.db");
    if db_path.is_file() {
        if let Ok(store) = TraceStore::open(&db_path) {
            if let Ok(edges) = store.load_scip_edges() {
                for edge in edges {
                    *counts.entry(canonical_lang(&edge.language)).or_insert(0) += 1;
                }
            }
        }
    }
    INDEXER_REGISTRY
        .iter()
        .map(|spec| {
            let cmd = resolve_indexer_command(&cfg, spec.lang)
                .unwrap_or_else(|| spec.default_binary.to_string());
            let bin = cmd.split_whitespace().next().unwrap_or(spec.default_binary);
            ScipLanguageStatus {
                language: spec.lang.to_string(),
                indexer: bin.to_string(),
                installed: binary_exists(bin),
                enabled: spec.pilot_enabled,
                maturity: spec.maturity,
                scip_edges: counts.get(spec.lang).copied().unwrap_or(0),
            }
        })
        .collect()
}

/// Look up an indexer spec by language name or alias.
pub fn lookup_indexer(lang: &str) -> Option<&'static IndexerSpec> {
    let canon = canonical_lang(lang);
    INDEXER_REGISTRY.iter().find(|s| s.lang == canon)
}

/// Status of probing/running one language's SCIP indexer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum IndexerOutcome {
    Ingested {
        lang: String,
        command: String,
        edges: usize,
    },
    Skipped {
        lang: String,
        command: String,
        reason: String,
    },
}

/// Resolve the command string for a language (config override or registry default).
pub fn resolve_indexer_command(cfg: &TraceConfig, lang: &str) -> Option<String> {
    let canon = canonical_lang(lang);
    if let Some(custom) = cfg.scip.indexer_command.get(&canon) {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    lookup_indexer(&canon).map(|spec| {
        if spec.default_args.is_empty() {
            spec.default_binary.to_string()
        } else {
            format!("{} {}", spec.default_binary, spec.default_args.join(" "))
        }
    })
}

/// Check whether an executable exists on `PATH` (or as a direct path).
pub fn binary_exists(bin: &str) -> bool {
    let candidate = Path::new(bin);
    if candidate.components().count() > 1 {
        return candidate.is_file();
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path_var) {
        let full = dir.join(bin);
        if full.is_file() {
            return true;
        }
        #[cfg(windows)]
        {
            for ext in ["exe", "cmd", "bat"] {
                if dir.join(format!("{bin}.{ext}")).is_file() {
                    return true;
                }
            }
        }
    }
    false
}

/// Probe and optionally execute registered SCIP indexers for detected languages,
/// skipping any language whose indexer is missing or outside the pilot without
/// failing the overall scan.
pub fn run_available_indexers(root: &Path, languages: &[String]) -> Vec<IndexerOutcome> {
    let cfg = TraceConfig::load(root).unwrap_or_default();
    let mut outcomes = Vec::new();
    for raw_lang in languages {
        let lang = canonical_lang(raw_lang);
        let Some(cmd_line) = resolve_indexer_command(&cfg, &lang) else {
            outcomes.push(IndexerOutcome::Skipped {
                lang: lang.clone(),
                command: String::new(),
                reason: "no SCIP indexer registered for this language; keeping tree_sitter edges"
                    .to_string(),
            });
            continue;
        };
        if !cfg.scip.enabled {
            outcomes.push(IndexerOutcome::Skipped {
                lang,
                command: cmd_line,
                reason: "SCIP disabled in .trace/config.toml ([scip] enabled = false)".to_string(),
            });
            continue;
        }
        if !PILOT_LANGUAGES.contains(&lang.as_str())
            && !cfg.scip.indexer_command.contains_key(&lang)
        {
            outcomes.push(IndexerOutcome::Skipped {
                lang,
                command: cmd_line,
                reason: format!(
                    "language outside enabled SCIP registry ({}); keeping tree_sitter edges",
                    PILOT_LANGUAGES.join(", ")
                ),
            });
            continue;
        }
        let mut parts = cmd_line.split_whitespace();
        let Some(bin) = parts.next() else {
            outcomes.push(IndexerOutcome::Skipped {
                lang,
                command: cmd_line,
                reason: "empty indexer command".to_string(),
            });
            continue;
        };
        if !binary_exists(bin) {
            let reason = format!("indexer '{bin}' not found in PATH; keeping tree_sitter edges");
            outcomes.push(IndexerOutcome::Skipped {
                lang,
                command: cmd_line,
                reason,
            });
            continue;
        }
        let args: Vec<&str> = parts.collect();
        let status = Command::new(bin).args(&args).current_dir(root).status();
        match status {
            Ok(s) if s.success() => {
                let candidate = root.join("index.scip");
                if candidate.is_file() {
                    match ingest_scip_file(root, &candidate, &lang) {
                        Ok(report) => outcomes.push(IndexerOutcome::Ingested {
                            lang,
                            command: cmd_line,
                            edges: report.edges_ingested,
                        }),
                        Err(e) => outcomes.push(IndexerOutcome::Skipped {
                            lang,
                            command: cmd_line,
                            reason: format!("failed to ingest index.scip: {e}"),
                        }),
                    }
                } else {
                    outcomes.push(IndexerOutcome::Skipped {
                        lang,
                        command: cmd_line,
                        reason: "indexer exited 0 but did not produce index.scip".to_string(),
                    });
                }
            }
            Ok(s) => outcomes.push(IndexerOutcome::Skipped {
                lang,
                command: cmd_line,
                reason: format!("indexer exited with status {s}; keeping tree_sitter edges"),
            }),
            Err(e) => {
                let reason = format!("failed to launch indexer '{bin}': {e}");
                outcomes.push(IndexerOutcome::Skipped {
                    lang,
                    command: cmd_line,
                    reason,
                });
            }
        }
    }
    outcomes
}

/// Summary returned after ingesting a `.scip` file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScipIngestReport {
    pub language: String,
    pub scip_path: String,
    pub documents_seen: usize,
    pub definitions_seen: usize,
    pub edges_ingested: usize,
}

/// Extract a readable `(qualifier, simple_name)` from a SCIP symbol string.
///
/// Examples:
/// - `scip-typescript npm app 1.0 \`fmt.ts\`/Formatter#format(number).`
///   -> `(Some("Formatter"), "format")`
/// - `scip-python python app 1.0 \`mod\`/compute().`
///   -> `(None, "compute")`
/// - `local 42` -> skipped (caller handles `local `)
pub fn parse_scip_symbol(symbol: &str) -> Option<(Option<String>, String)> {
    let trimmed = symbol.trim();
    if trimmed.is_empty() || trimmed.starts_with("local ") {
        return None;
    }
    // Strip trailing descriptor markers like `.` or `().` or `(#param).`.
    let clean = trimmed.trim_end_matches('.');
    // Take the descriptor part after the last `/` (if any).
    let descriptor = clean.rsplit('/').next().unwrap_or(clean);
    let mut parts: Vec<String> = Vec::new();
    for seg in descriptor.split('#') {
        let seg = seg.trim_matches('`').trim();
        if seg.is_empty() {
            continue;
        }
        // Strip parameter signatures: `format(number)` -> `format`
        let base = seg.split('(').next().unwrap_or(seg).trim();
        let base = base.trim_matches('`').trim();
        if !base.is_empty() {
            parts.push(base.to_string());
        }
    }
    let name = parts.pop()?;
    let qualifier = parts.pop();
    Some((qualifier, name))
}

fn occurrence_line(range: &[i32]) -> usize {
    range.first().copied().unwrap_or(0).max(0) as usize + 1
}

/// Extract a 1-based inclusive `(start_line, end_line)` from a SCIP `enclosing_range`.
/// SCIP ranges have 3 elements (`[line, start_col, end_col]`) or 4 elements
/// (`[start_line, start_col, end_line, end_col]`).
fn enclosing_line_span(occ: &scip::types::Occurrence) -> Option<(usize, usize)> {
    let er = &occ.enclosing_range;
    if er.len() >= 4 {
        let s = er[0].max(0) as usize + 1;
        let e = er[2].max(0) as usize + 1;
        Some((s, e.max(s)))
    } else if er.len() == 3 {
        let l = er[0].max(0) as usize + 1;
        Some((l, l))
    } else {
        None
    }
}

/// Pick the innermost enclosing definition for `line`:
/// 1. Prefer definitions with an explicit `enclosing_range` containing `line`,
///    picking the **smallest** span (breaking ties by latest start line).
/// 2. Fall back to the latest definition starting at or before `line`.
fn pick_innermost_caller(defs: &[(usize, Option<usize>, String)], line: usize) -> String {
    if let Some((_, _, name)) = defs
        .iter()
        .filter_map(|(s, e_opt, name)| {
            let e = (*e_opt)?;
            (*s <= line && line <= e).then_some((e.saturating_sub(*s), *s, name))
        })
        .min_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)))
    {
        return name.clone();
    }
    defs.iter()
        .rev()
        .find(|(def_line, _, _)| *def_line <= line)
        .map(|(_, _, c)| c.clone())
        .unwrap_or_else(|| MODULE_SCOPE.to_string())
}

/// Return true for SCIP property/field/variable definitions that represent
/// object-literal data rather than callable code (`checks0:`, `Kind::Property`, etc.).
fn is_property_like_caller(
    raw_symbol: &str,
    parsed_name: &str,
    non_callable_props: &HashSet<String>,
) -> bool {
    parsed_name.ends_with(':') || non_callable_props.contains(raw_symbol)
}

fn collect_non_callable_properties(doc: &scip::types::Document) -> HashSet<String> {
    use scip::types::symbol_information::Kind;
    let mut props = HashSet::new();
    for info in &doc.symbols {
        let kind = info.kind.enum_value_or_default();
        let is_data_kind = matches!(
            kind,
            Kind::Property
                | Kind::Field
                | Kind::Variable
                | Kind::StaticProperty
                | Kind::StaticField
                | Kind::StaticVariable
        );
        let has_callable_suffix = info.symbol.ends_with("().") || info.symbol.contains("().");
        if is_data_kind && !has_callable_suffix {
            props.insert(info.symbol.clone());
        }
    }
    props
}

/// Convert a decoded `scip::types::Index` into persisted [`ScipEdgeRecord`]s.
pub fn extract_scip_edges(index: &Index, language: &str) -> (usize, Vec<ScipEdgeRecord>) {
    let lang = canonical_lang(language);
    let mut def_locations: HashMap<String, (String, usize, Option<String>, String)> =
        HashMap::new();

    // Pass 1: collect all symbol definitions and their enclosing file/line.
    for doc in &index.documents {
        let file = normalize_rel(&doc.relative_path);
        for occ in &doc.occurrences {
            if occ.symbol.is_empty() || occ.symbol.starts_with("local ") {
                continue;
            }
            let is_def = (occ.symbol_roles & SymbolRole::Definition as i32) != 0;
            if is_def {
                let line = occurrence_line(&occ.range);
                let parsed = parse_scip_symbol(&occ.symbol);
                let (qual, name) = parsed.unwrap_or_else(|| (None, occ.symbol.clone()));
                def_locations.insert(occ.symbol.clone(), (file.clone(), line, qual, name));
            }
        }
    }

    // Pass 2: collect non-definition, non-import reference occurrences and
    // attribute each to its enclosing definition (sorted by line in the file).
    let mut edges: Vec<ScipEdgeRecord> = Vec::new();
    let mut seen: HashSet<(String, String, String, usize, String)> = HashSet::new();

    for doc in &index.documents {
        let file = normalize_rel(&doc.relative_path);
        let non_callable_props = collect_non_callable_properties(doc);
        let mut doc_defs: Vec<(usize, Option<usize>, String)> = doc
            .occurrences
            .iter()
            .filter(|o| {
                !o.symbol.is_empty()
                    && !o.symbol.starts_with("local ")
                    && (o.symbol_roles & SymbolRole::Definition as i32) != 0
            })
            .filter_map(|o| {
                let (start_line, end_line) = match enclosing_line_span(o) {
                    Some((s, e)) => (s, Some(e)),
                    None => (occurrence_line(&o.range), None),
                };
                let (q, name) = parse_scip_symbol(&o.symbol)?;
                if is_property_like_caller(&o.symbol, &name, &non_callable_props) {
                    return None;
                }
                let caller = match q {
                    Some(parent) => format!("{parent}.{name}"),
                    None => name,
                };
                Some((start_line, end_line, caller))
            })
            .collect();
        doc_defs.sort_by_key(|(line, _, _)| *line);

        for occ in &doc.occurrences {
            if occ.symbol.is_empty() || occ.symbol.starts_with("local ") {
                continue;
            }
            let is_def = (occ.symbol_roles & SymbolRole::Definition as i32) != 0;
            let is_import = (occ.symbol_roles & SymbolRole::Import as i32) != 0;
            if is_def || is_import {
                continue;
            }
            let line = occurrence_line(&occ.range);
            let Some((qual, callee)) = parse_scip_symbol(&occ.symbol) else {
                continue;
            };
            let caller = pick_innermost_caller(&doc_defs, line);
            let target_file = def_locations.get(&occ.symbol).map(|(f, _, _, _)| f.clone());
            let key = (
                file.clone(),
                caller.clone(),
                callee.clone(),
                line,
                occ.symbol.clone(),
            );
            if seen.insert(key) {
                edges.push(ScipEdgeRecord {
                    from_file: file.clone(),
                    caller,
                    callee,
                    qualifier: qual,
                    line,
                    target_symbol: occ.symbol.clone(),
                    target_file,
                    language: lang.clone(),
                    resolution_tier: ResolutionTier::ScipResolved.as_str().to_string(),
                });
            }
        }
    }

    (def_locations.len(), edges)
}

/// Decode a `.scip` binary file via the official `scip` crate.
pub fn parse_scip_bytes(bytes: &[u8]) -> Result<Index, String> {
    Index::parse_from_bytes(bytes).map_err(|e| format!("failed to parse SCIP protobuf: {e}"))
}

/// Ingest a `.scip` file into `<root>/.trace/trace.db`.
pub fn ingest_scip_file(
    root: &Path,
    scip_path: &Path,
    lang: &str,
) -> Result<ScipIngestReport, String> {
    let canon = canonical_lang(lang);
    if !PILOT_LANGUAGES.contains(&canon.as_str()) {
        return Err(format!(
            "SCIP ingestion does not support '{lang}' yet (enabled: {}); leaving Tree-sitter edges in place",
            PILOT_LANGUAGES.join(", ")
        ));
    }
    let bytes = std::fs::read(scip_path)
        .map_err(|e| format!("failed to read {}: {e}", scip_path.display()))?;
    let index = parse_scip_bytes(&bytes)?;
    let (definitions_seen, edges) = extract_scip_edges(&index, &canon);
    let db_path = root.join(".trace/trace.db");
    let mut store = TraceStore::open(&db_path)
        .map_err(|e| format!("failed to open {}: {e}", db_path.display()))?;
    let count = store
        .replace_scip_edges(&canon, &edges)
        .map_err(|e| format!("failed to save SCIP edges: {e}"))?;

    Ok(ScipIngestReport {
        language: canon,
        scip_path: scip_path.display().to_string(),
        documents_seen: index.documents.len(),
        definitions_seen,
        edges_ingested: count,
    })
}

/// Merge persisted SCIP edges into a `StructuralGraph`'s call edges:
/// - When a Tree-sitter edge and a SCIP edge share the same call site
///   `(from_file, line, callee)`:
///   - Prefer SCIP (`resolution_tier = "scip_resolved"`).
///   - Keep the Tree-sitter edge only if its qualifier/target differs from SCIP.
/// - All remaining Tree-sitter edges remain untouched with `resolution_tier = "tree_sitter"`.
pub fn merge_scip_edges_into_graph(graph: &mut StructuralGraph, scip_edges: &[ScipEdgeRecord]) {
    if scip_edges.is_empty() {
        return;
    }
    let mut by_file: BTreeMap<&str, Vec<&ScipEdgeRecord>> = BTreeMap::new();
    for edge in scip_edges {
        by_file.entry(edge.from_file.as_str()).or_default().push(edge);
    }

    for (rel, scip_list) in by_file {
        let Some(existing) = graph.file(rel).cloned() else {
            continue;
        };
        let mut updated = existing;
        // Map (line, callee) -> set of qualifiers resolved by SCIP at that call site.
        let mut scip_sites: HashMap<(usize, String), HashSet<Option<String>>> = HashMap::new();
        for se in &scip_list {
            scip_sites
                .entry((se.line, se.callee.clone()))
                .or_default()
                .insert(se.qualifier.clone());
        }

        let mut merged_edges: Vec<CallEdge> = Vec::with_capacity(
            updated.facts.call_edges.len() + scip_list.len(),
        );
        let mut merged_field_refs: Vec<crate::structural::FieldRef> =
            updated.facts.field_refs.clone();
        // Add SCIP-resolved edges first. Type/field references (symbols without
        // trailing `().` signature) are also surfaced as `field_refs` with
        // `resolution_tier = "scip_resolved"`.
        for se in scip_list {
            let is_callable_sig = se.target_symbol.contains('(');
            if !is_callable_sig {
                merged_field_refs.push(crate::structural::FieldRef {
                    from_file: rel.into(),
                    owner: se.caller.clone(),
                    target: se.qualifier.clone().unwrap_or_else(|| se.callee.clone()),
                    field: se.qualifier.as_ref().map(|_| se.callee.clone()),
                    line: se.line,
                    resolution_tier: ResolutionTier::ScipResolved,
                });
            }
            merged_edges.push(CallEdge {
                from_file: rel.into(),
                caller: se.caller.clone(),
                callee: se.callee.clone(),
                qualifier: se.qualifier.clone(),
                line: se.line,
                resolution_tier: ResolutionTier::ScipResolved,
            });
        }
        // Keep Tree-sitter edges unless SCIP resolved the exact same target at that call site.
        for te in updated.facts.call_edges {
            if te.resolution_tier == ResolutionTier::ScipResolved {
                continue;
            }
            let key = (te.line, te.callee.clone());
            let shadowed = scip_sites
                .get(&key)
                .is_some_and(|quals| quals.contains(&te.qualifier) || te.qualifier.is_none());
            if !shadowed {
                merged_edges.push(te);
            }
        }
        updated.facts.call_edges = merged_edges;
        updated.facts.field_refs = merged_field_refs;
        graph.insert_file(rel.to_string(), updated);
    }
}

/// Resolve an optional SCIP index file path relative to `root`.
pub fn resolve_scip_path(root: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scip::types::{Document, Occurrence};

    fn make_overload_scip_index() -> Index {
        let mut idx = Index::new();

        // Definitions: StringFormatter#format and NumberFormatter#format
        let mut defs_doc = Document::new();
        defs_doc.relative_path = "src/formatters.ts".into();
        defs_doc.language = "TypeScript".into();

        let mut def_str = Occurrence::new();
        def_str.range = vec![1, 2, 8];
        def_str.symbol = "scip-typescript npm app 1.0 `formatters.ts`/StringFormatter#format().".into();
        def_str.symbol_roles = SymbolRole::Definition as i32;
        defs_doc.occurrences.push(def_str);

        let mut def_num = Occurrence::new();
        def_num.range = vec![5, 2, 8];
        def_num.symbol = "scip-typescript npm app 1.0 `formatters.ts`/NumberFormatter#format().".into();
        def_num.symbol_roles = SymbolRole::Definition as i32;
        defs_doc.occurrences.push(def_num);
        idx.documents.push(defs_doc);

        // Caller file with an ambiguous call on line 3 that SCIP resolves to NumberFormatter#format.
        let mut app_doc = Document::new();
        app_doc.relative_path = "src/app.ts".into();
        app_doc.language = "TypeScript".into();

        let mut def_main = Occurrence::new();
        def_main.range = vec![1, 16, 20];
        def_main.symbol = "scip-typescript npm app 1.0 `app.ts`/render().".into();
        def_main.symbol_roles = SymbolRole::Definition as i32;
        app_doc.occurrences.push(def_main);

        let mut call_ref = Occurrence::new();
        call_ref.range = vec![2, 10, 16]; // 1-based line 3
        call_ref.symbol = "scip-typescript npm app 1.0 `formatters.ts`/NumberFormatter#format().".into();
        call_ref.symbol_roles = 0; // reference
        app_doc.occurrences.push(call_ref);

        idx.documents.push(app_doc);
        idx
    }

    #[test]
    fn parses_real_scip_protobuf_bytes_and_extracts_edges() {
        let index = make_overload_scip_index();
        let bytes = index.write_to_bytes().unwrap();
        let decoded = parse_scip_bytes(&bytes).unwrap();
        let (defs, edges) = extract_scip_edges(&decoded, "typescript");
        assert_eq!(defs, 3);
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].from_file, "src/app.ts");
        assert_eq!(edges[0].caller, "render");
        assert_eq!(edges[0].callee, "format");
        assert_eq!(edges[0].qualifier.as_deref(), Some("NumberFormatter"));
        assert_eq!(edges[0].line, 3);
        assert_eq!(edges[0].target_file.as_deref(), Some("src/formatters.ts"));
        assert_eq!(edges[0].resolution_tier, "scip_resolved");
    }

    #[test]
    fn registry_skips_missing_indexer_without_failing() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = TraceConfig::default();
        cfg.scip.enabled = true;
        cfg.scip
            .indexer_command
            .insert("typescript".into(), "definitely-nonexistent-scip-bin index".into());
        cfg.save(dir.path()).unwrap();

        let outcomes = run_available_indexers(dir.path(), &["typescript".into(), "lua".into()]);
        assert_eq!(outcomes.len(), 2);
        assert!(matches!(outcomes[0], IndexerOutcome::Skipped { .. }));
        assert!(matches!(outcomes[1], IndexerOutcome::Skipped { .. }));
    }

    #[test]
    fn rejects_unsupported_language_on_ingest() {
        let dir = tempfile::TempDir::new().unwrap();
        let scip_file = dir.path().join("index.scip");
        std::fs::write(&scip_file, []).unwrap();
        let err = ingest_scip_file(dir.path(), &scip_file, "ruby").unwrap_err();
        assert!(err.contains("does not support 'ruby'"));
    }

    #[test]
    fn scip_status_gate_respects_installed_and_strict() {
        let rows = vec![
            ScipLanguageStatus {
                language: "java".into(),
                indexer: "scip-java".into(),
                installed: true,
                enabled: true,
                maturity: ScipMaturity::Stable,
                scip_edges: 0,
            },
            ScipLanguageStatus {
                language: "rust".into(),
                indexer: "rust-analyzer".into(),
                installed: false,
                enabled: true,
                maturity: ScipMaturity::Stable,
                scip_edges: 0,
            },
            ScipLanguageStatus {
                language: "go".into(),
                indexer: "scip-go".into(),
                installed: false,
                enabled: true,
                maturity: ScipMaturity::Experimental,
                scip_edges: 0,
            },
        ];
        let normal = evaluate_scip_status_gate(&rows, false);
        assert_eq!(normal.fail, vec!["java"]);
        assert_eq!(normal.warn_missing, vec!["rust"]);

        let strict = evaluate_scip_status_gate(&rows, true);
        assert_eq!(strict.fail, vec!["java", "rust"]);
        assert!(strict.warn_missing.is_empty());
        assert_eq!(unverified_stable_languages(&rows), vec!["java", "rust"]);
    }

    #[test]
    fn innermost_enclosing_symbol_wins_over_outer_constructor() {
        let mut idx = Index::new();
        let mut doc = scip::types::Document::new();
        doc.relative_path = "src/union.ts".into();
        doc.language = "TypeScript".into();

        // Outer constructor spanning lines 1..20 (0-based: 0..19)
        let mut outer = scip::types::Occurrence::new();
        outer.range = vec![0, 13, 21];
        outer.enclosing_range = vec![0, 0, 19, 1];
        outer.symbol = "scip-typescript npm zod 1.0 `union.ts`/ZodUnion().".into();
        outer.symbol_roles = SymbolRole::Definition as i32;
        doc.occurrences.push(outer);

        // Nested helper spanning lines 5..12 (0-based: 4..11)
        let mut inner = scip::types::Occurrence::new();
        inner.range = vec![4, 11, 29];
        inner.enclosing_range = vec![4, 2, 11, 3];
        inner.symbol = "scip-typescript npm zod 1.0 `union.ts`/handleUnionResults().".into();
        inner.symbol_roles = SymbolRole::Definition as i32;
        doc.occurrences.push(inner);

        // Call to cleanRegex on line 8 (0-based: 7) inside nested helper
        let mut call = scip::types::Occurrence::new();
        call.range = vec![7, 10, 20];
        call.symbol = "scip-typescript npm zod 1.0 `util.ts`/cleanRegex().".into();
        call.symbol_roles = 0;
        doc.occurrences.push(call);

        idx.documents.push(doc);
        let (_, edges) = extract_scip_edges(&idx, "typescript");
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].callee, "cleanRegex");
        assert_eq!(edges[0].caller, "handleUnionResults");
    }

    #[test]
    fn object_literal_property_definitions_do_not_leak_as_callers() {
        use scip::types::symbol_information::Kind;
        let mut idx = Index::new();
        let mut doc = scip::types::Document::new();
        doc.relative_path = "src/schema.ts".into();
        doc.language = "TypeScript".into();

        // Real enclosing function spanning lines 1..15.
        let mut outer = scip::types::Occurrence::new();
        outer.range = vec![0, 9, 20];
        outer.enclosing_range = vec![0, 0, 14, 1];
        outer.symbol = "scip-typescript npm zod 1.0 `schema.ts`/buildSchema().".into();
        outer.symbol_roles = SymbolRole::Definition as i32;
        doc.occurrences.push(outer);

        // Suffix-colon property (`checks0:`) on line 3.
        let mut prop_colon = scip::types::Occurrence::new();
        prop_colon.range = vec![2, 4, 12];
        prop_colon.enclosing_range = vec![2, 4, 6, 5];
        prop_colon.symbol = "scip-typescript npm zod 1.0 `schema.ts`/checks0:.".into();
        prop_colon.symbol_roles = SymbolRole::Definition as i32;
        doc.occurrences.push(prop_colon);

        // Kind::Property symbol (`meta`) with no callable suffix on line 4.
        let mut prop_kind = scip::types::Occurrence::new();
        prop_kind.range = vec![3, 4, 8];
        prop_kind.enclosing_range = vec![3, 4, 5, 5];
        prop_kind.symbol = "scip-typescript npm zod 1.0 `schema.ts`/meta.".into();
        prop_kind.symbol_roles = SymbolRole::Definition as i32;
        doc.occurrences.push(prop_kind);

        let mut sym_info = scip::types::SymbolInformation::new();
        sym_info.symbol = "scip-typescript npm zod 1.0 `schema.ts`/meta.".into();
        sym_info.kind = Kind::Property.into();
        doc.symbols.push(sym_info);

        // Call on line 5 inside both property ranges.
        let mut call = scip::types::Occurrence::new();
        call.range = vec![4, 10, 16];
        call.symbol = "scip-typescript npm zod 1.0 `util.ts`/encode().".into();
        call.symbol_roles = 0;
        doc.occurrences.push(call);

        idx.documents.push(doc);
        let (_, edges) = extract_scip_edges(&idx, "typescript");
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].caller, "buildSchema");
        assert!(!edges.iter().any(|e| e.caller == "checks0:" || e.caller == "meta"));
    }
}
