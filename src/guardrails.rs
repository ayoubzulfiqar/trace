//! Phase 2: Active guardrails (pre-edit gate, duplicate detection, rename
//! collision check, and architectural drift trend).

use crate::config::TraceConfig;
use crate::humanize::now_ms;
use crate::invariant::{self, PlannedFile, Violation};
use crate::root::resolve_in_root;
use crate::structural::{StructuralGraph, Symbol};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::process::Command;

pub const GUARDRAIL_STATUS_REL: &str = ".trace/guardrail_status.json";

/// Pre-edit / watcher verdict payload exposed via `check_edit_safe` and
/// `trace://guardrails/status`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardrailStatus {
    pub verdict: String, // "allow" | "warn" | "block"
    pub violations: Vec<Violation>,
    pub file: String,
    pub timestamp: i64,
    /// Non-fatal operational warnings (e.g. daemon stale-binary mismatch).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl Default for GuardrailStatus {
    fn default() -> Self {
        Self {
            verdict: "allow".to_string(),
            violations: Vec::new(),
            file: String::new(),
            timestamp: 0,
            warnings: Vec::new(),
        }
    }
}

/// Evaluate one file (with optional proposed content) against architectural
/// rules, persist the verdict to `.trace/guardrail_status.json`, and log to
/// stderr on `block`.
pub fn evaluate_edit(
    root: &Path,
    file: &str,
    proposed_change: Option<String>,
) -> Result<GuardrailStatus, String> {
    let resolved = resolve_in_root(root, file)?;
    let planned = vec![PlannedFile {
        path: resolved.rel.clone(),
        content: proposed_change,
    }];
    let res = invariant::eval_plan(root, &planned);
    let verdict = if !res.allowed {
        "block"
    } else if res.warnings > 0 {
        "warn"
    } else {
        "allow"
    };
    let status = GuardrailStatus {
        verdict: verdict.to_string(),
        violations: res.violations,
        file: resolved.rel.clone(),
        timestamp: now_ms(),
        warnings: load_status(root).warnings,
    };
    if let Some(parent) = root.join(GUARDRAIL_STATUS_REL).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(body) = serde_json::to_string_pretty(&status) {
        let _ = std::fs::write(root.join(GUARDRAIL_STATUS_REL), body);
    }
    if verdict == "block" {
        eprintln!(
            "trace guardrail BLOCK on {}: {} violation(s)",
            status.file,
            status.violations.len()
        );
    }
    Ok(status)
}

/// Persist a non-fatal warning message into `trace://guardrails/status` without
/// clearing existing architectural violations.
pub fn record_warning(root: &Path, message: &str) {
    let mut status = load_status(root);
    if !status.warnings.iter().any(|w| w == message) {
        status.warnings.push(message.to_string());
    }
    if status.verdict == "allow" {
        status.verdict = "warn".to_string();
    }
    status.timestamp = now_ms();
    if let Some(parent) = root.join(GUARDRAIL_STATUS_REL).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(body) = serde_json::to_string_pretty(&status) {
        let _ = std::fs::write(root.join(GUARDRAIL_STATUS_REL), body);
    }
}

/// Read the latest persisted guardrail status for `trace://guardrails/status`.
pub fn load_status(root: &Path) -> GuardrailStatus {
    let p = root.join(GUARDRAIL_STATUS_REL);
    std::fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// One potential duplicate symbol match.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DuplicateMatch {
    pub name: String,
    pub qualified_name: String,
    pub kind: String,
    pub file: String,
    pub line: usize,
    pub similarity: f64,
    pub signature_hash: String,
    pub exact_name_match: bool,
}

fn sig_tokens(sym: &Symbol) -> HashSet<String> {
    let mut out = HashSet::new();
    out.insert(sym.kind.as_str().to_string());
    for tok in crate::retrieval::tokenize(&format!("{} {}", sym.name, sym.signature)) {
        out.insert(tok);
    }
    out
}

fn structural_similarity(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    let inter = a.intersection(b).count() as f64;
    let union = a.union(b).count().max(1) as f64;
    ((inter / union) * 100.0).round() / 100.0
}

fn signature_hash(sym: &Symbol) -> String {
    let key = format!("{}:{}:{}", sym.kind.as_str(), sym.name.to_ascii_lowercase(), sym.signature);
    format!("{:016x}", crate::scan::content_hash(key.as_bytes()))
}

/// Detect existing symbols with the same name (case-insensitive) or high
/// structural signature similarity.
pub fn check_duplication(
    graph: &StructuralGraph,
    symbol_name: &str,
    file: Option<&str>,
) -> Vec<DuplicateMatch> {
    let target_lower = symbol_name.trim().to_ascii_lowercase();
    let reference = file.and_then(|f| {
        graph
            .file(f)
            .and_then(|idx| idx.facts.symbols.iter().find(|s| s.name.eq_ignore_ascii_case(symbol_name)))
    });
    let ref_tokens: HashSet<String> = reference.map(sig_tokens).unwrap_or_else(|| {
        crate::retrieval::tokenize(symbol_name).into_iter().collect()
    });

    let mut matches = Vec::new();
    for sym in graph.symbols() {
        let exact = sym.name.eq_ignore_ascii_case(symbol_name.trim());
        let same_site = file.is_some_and(|f| &*sym.file == f)
            && reference.is_some_and(|r| r.line == sym.line);
        if same_site {
            continue;
        }
        let tokens = sig_tokens(sym);
        let sim = structural_similarity(&ref_tokens, &tokens);
        let substring_match = sym.name.to_ascii_lowercase().contains(&target_lower)
            || target_lower.contains(&sym.name.to_ascii_lowercase());
        if exact || sim >= 0.5 || (substring_match && sim >= 0.35) {
            matches.push(DuplicateMatch {
                name: sym.name.clone(),
                qualified_name: sym.qualified_name(),
                kind: sym.kind.as_str().to_string(),
                file: sym.file.to_string(),
                line: sym.line,
                similarity: if exact { sim.max(0.85) } else { sim },
                signature_hash: signature_hash(sym),
                exact_name_match: exact,
            });
        }
    }
    matches.sort_by(|a, b| {
        b.exact_name_match
            .cmp(&a.exact_name_match)
            .then_with(|| {
                b.similarity
                    .partial_cmp(&a.similarity)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.line.cmp(&b.line))
    });
    matches.truncate(25);
    matches
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenameImpactRef {
    pub kind: String,
    pub file: String,
    pub symbol: String,
    pub line: usize,
    pub resolution_tier: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenameReport {
    pub old_name: String,
    pub new_name: Option<String>,
    pub definitions: Vec<RenameImpactRef>,
    pub references: Vec<RenameImpactRef>,
    pub collisions: Vec<RenameImpactRef>,
    pub safe: bool,
}

/// Inspect all definitions, callers, and field references affected by renaming
/// `old_name` (and any collisions if `new_name` already exists).
pub fn check_rename(
    graph: &StructuralGraph,
    old_name: &str,
    new_name: Option<&str>,
) -> RenameReport {
    let defs: Vec<RenameImpactRef> = graph
        .definitions(old_name)
        .into_iter()
        .map(|s| RenameImpactRef {
            kind: s.kind.as_str().to_string(),
            file: s.file.to_string(),
            symbol: s.qualified_name(),
            line: s.line,
            resolution_tier: "tree_sitter".to_string(),
        })
        .collect();

    let mut refs: Vec<RenameImpactRef> = graph
        .find_callers(old_name)
        .into_iter()
        .map(|(e, _)| RenameImpactRef {
            kind: "caller".to_string(),
            file: e.from_file.to_string(),
            symbol: e.caller.clone(),
            line: e.line,
            resolution_tier: e.resolution_tier.as_str().to_string(),
        })
        .collect();

    for fref in graph.find_field_refs(old_name) {
        refs.push(RenameImpactRef {
            kind: "field_reference".to_string(),
            file: fref.from_file.to_string(),
            symbol: fref.owner.clone(),
            line: fref.line,
            resolution_tier: fref.resolution_tier.as_str().to_string(),
        });
    }

    let collisions: Vec<RenameImpactRef> = match new_name.map(str::trim).filter(|s| !s.is_empty()) {
        Some(nn) => graph
            .definitions(nn)
            .into_iter()
            .map(|s| RenameImpactRef {
                kind: s.kind.as_str().to_string(),
                file: s.file.to_string(),
                symbol: s.qualified_name(),
                line: s.line,
                resolution_tier: "tree_sitter".to_string(),
            })
            .collect(),
        None => Vec::new(),
    };

    let safe = collisions.is_empty();
    RenameReport {
        old_name: old_name.to_string(),
        new_name: new_name.map(str::to_string),
        definitions: defs,
        references: refs,
        collisions,
        safe,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriftReport {
    pub git_available: bool,
    pub days: u64,
    pub current_violations: usize,
    pub introduced_count: usize,
    pub removed_count: usize,
    pub trend: String, // "worsening" | "improving" | "stable" | "unavailable"
    pub by_file: BTreeMap<String, usize>,
    pub commits_inspected: usize,
}

/// Evaluate current rule violations grouped by file plus a git-history trend
/// (violations introduced vs removed over the last `days`). Skips cleanly on
/// non-git repos.
pub fn check_architecture_drift(root: &Path, days: u64) -> DriftReport {
    let files: Vec<PlannedFile> = crate::scan::collect_files(root)
        .files
        .into_iter()
        .map(|f| PlannedFile::path(f.rel))
        .collect();
    let current = invariant::eval_plan(root, &files);
    let mut by_file: BTreeMap<String, usize> = BTreeMap::new();
    for v in &current.violations {
        if !v.file.is_empty() {
            *by_file.entry(v.file.clone()).or_default() += 1;
        }
    }

    if !root.join(".git").exists() {
        return DriftReport {
            git_available: false,
            days,
            current_violations: current.violations.len(),
            introduced_count: 0,
            removed_count: 0,
            trend: "unavailable".to_string(),
            by_file,
            commits_inspected: 0,
        };
    }

    let since_arg = format!("--since={days} days ago");
    let log = Command::new("git")
        .args(["log", &since_arg, "--format=%H", "-n", "25"])
        .current_dir(root)
        .output();
    let Ok(log_out) = log else {
        return DriftReport {
            git_available: false,
            days,
            current_violations: current.violations.len(),
            introduced_count: 0,
            removed_count: 0,
            trend: "unavailable".to_string(),
            by_file,
            commits_inspected: 0,
        };
    };
    if !log_out.status.success() {
        return DriftReport {
            git_available: false,
            days,
            current_violations: current.violations.len(),
            introduced_count: 0,
            removed_count: 0,
            trend: "unavailable".to_string(),
            by_file,
            commits_inspected: 0,
        };
    }
    let commits: Vec<String> = String::from_utf8_lossy(&log_out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();

    if commits.is_empty() {
        return DriftReport {
            git_available: true,
            days,
            current_violations: current.violations.len(),
            introduced_count: 0,
            removed_count: 0,
            trend: "stable".to_string(),
            by_file,
            commits_inspected: 0,
        };
    }

    // Compare oldest commit in window against HEAD using `git show <rev>:<path>`.
    let oldest = commits.last().unwrap();
    let mut old_violations = 0usize;
    let mut planned_old = Vec::new();
    for pf in &files {
        let show = Command::new("git")
            .args(["show", &format!("{oldest}:{}", pf.path)])
            .current_dir(root)
            .output();
        if let Ok(out) = show {
            if out.status.success() {
                planned_old.push(PlannedFile {
                    path: pf.path.clone(),
                    content: Some(String::from_utf8_lossy(&out.stdout).into_owned()),
                });
            }
        }
    }
    if !planned_old.is_empty() {
        old_violations = invariant::eval_plan(root, &planned_old).violations.len();
    }

    let cur_count = current.violations.len();
    let (introduced_count, removed_count, trend) = if cur_count > old_violations {
        (cur_count - old_violations, 0, "worsening")
    } else if old_violations > cur_count {
        (0, old_violations - cur_count, "improving")
    } else {
        (0, 0, "stable")
    };

    DriftReport {
        git_available: true,
        days,
        current_violations: cur_count,
        introduced_count,
        removed_count,
        trend: trend.to_string(),
        by_file,
        commits_inspected: commits.len(),
    }
}

pub fn require_duplicate_detection(root: &Path) -> Result<(), String> {
    let cfg = TraceConfig::load(root)?;
    if !cfg.guardrails.duplicate_detection {
        return Err(
            "duplicate detection is disabled; set `[guardrails] duplicate_detection = true` in .trace/config.toml"
                .to_string(),
        );
    }
    Ok(())
}
