//! Phase 4: Risk scoring, heuristic test coverage, 90-day git churn, and
//! offline cross-branch symbol diffs (`[risk] enabled = true`).

use crate::adr::{self, SearchOptions};
use crate::config::TraceConfig;
use crate::humanize::now_ms;
use crate::model::normalize_rel;
use crate::store::TraceStore;
use crate::structural::{extract_file, ResolutionTier, StructuralGraph};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RiskFactors {
    pub blast_radius: usize,
    pub complexity: usize,
    pub churn_90d: usize,
    pub test_coverage: usize,
    pub coupling: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RiskSummary {
    pub level: String, // "low" | "medium" | "high" | "critical"
    pub factors: RiskFactors,
    pub recommendations: Vec<String>,
    /// Status of the most relevant ADR referencing this symbol/file, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adr_status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RiskReport {
    pub target: String,
    #[serde(flatten)]
    pub summary: RiskSummary,
}

pub fn require_enabled(root: &Path) -> Result<(), String> {
    let cfg = TraceConfig::load(root)?;
    if !cfg.risk.enabled {
        return Err(
            "risk analysis is disabled; set `[risk] enabled = true` in .trace/config.toml"
                .to_string(),
        );
    }
    Ok(())
}

/// Convention-based test file detection across languages.
pub fn is_test_file(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    lower.contains("/tests/")
        || lower.starts_with("tests/")
        || lower.contains("/test/")
        || lower.starts_with("test/")
        || lower.contains("__tests__")
        || lower.contains("/spec/")
        || lower.starts_with("spec/")
        || lower.contains("_test.")
        || lower.contains("_spec.")
        || lower.contains(".test.")
        || lower.contains(".spec.")
        || lower
            .rsplit('/')
            .next()
            .is_some_and(|f| f.starts_with("test_"))
}

/// Refresh `symbol_test_coverage` table from test files in `graph`.
pub fn refresh_test_coverage(root: &Path, graph: &StructuralGraph) -> usize {
    let db_path = root.join(".trace/trace.db");
    let Ok(mut store) = TraceStore::open(&db_path) else {
        return 0;
    };
    let Ok(tx) = store.conn.transaction() else {
        return 0;
    };
    let _ = tx.execute("DELETE FROM symbol_test_coverage", []);
    let mut count = 0usize;
    if let Ok(mut stmt) = tx.prepare_cached(
        "INSERT OR REPLACE INTO symbol_test_coverage (symbol_name, test_file, line)
         VALUES (?1, ?2, ?3)",
    ) {
        for (rel, indexed) in graph.files() {
            if !is_test_file(rel) {
                continue;
            }
            for edge in &indexed.facts.call_edges {
                if stmt.execute(params![&edge.callee, rel, edge.line as i64]).is_ok() {
                    count += 1;
                }
            }
            for imp in &indexed.facts.imports {
                for name in &imp.names {
                    if stmt.execute(params![name, rel, imp.line as i64]).is_ok() {
                        count += 1;
                    }
                }
            }
        }
    }
    let _ = tx.commit();
    count
}

/// Refresh 90-day git commit churn counts per file in `file_churn`.
pub fn refresh_file_churn(root: &Path) -> HashMap<String, usize> {
    let mut map: HashMap<String, usize> = HashMap::new();
    if !root.join(".git").exists() {
        return map;
    }
    let out = Command::new("git")
        .args(["log", "--since=90 days ago", "--name-only", "--format="])
        .current_dir(root)
        .output();
    let Ok(out) = out else {
        return map;
    };
    if !out.status.success() {
        return map;
    }
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            *map.entry(normalize_rel(trimmed)).or_default() += 1;
        }
    }

    let db_path = root.join(".trace/trace.db");
    if let Ok(mut store) = TraceStore::open(&db_path) {
        if let Ok(tx) = store.conn.transaction() {
            let _ = tx.execute("DELETE FROM file_churn", []);
            let ts = now_ms();
            if let Ok(mut stmt) = tx.prepare_cached(
                "INSERT OR REPLACE INTO file_churn (rel_path, commits_90d, updated_ms)
                 VALUES (?1, ?2, ?3)",
            ) {
                for (rel, n) in &map {
                    let _ = stmt.execute(params![rel, *n as i64, ts]);
                }
            }
            let _ = tx.commit();
        }
    }
    map
}

/// Cyclomatic complexity proxy: count branching keywords inside a symbol's line range.
fn complexity_proxy(root: &Path, rel: &str, start_line: usize, end_line: usize) -> usize {
    let Ok(content) = std::fs::read_to_string(root.join(rel)) else {
        return 1;
    };
    let slice = content
        .lines()
        .skip(start_line.saturating_sub(1))
        .take(end_line.saturating_sub(start_line) + 1);
    let mut branches = 1usize;
    for line in slice {
        for tok in line.split(|c: char| !c.is_alphanumeric() && c != '_') {
            if matches!(
                tok,
                "if" | "else" | "elif" | "match" | "switch" | "case" | "for" | "while" | "catch" | "rescue"
            ) {
                branches += 1;
            }
        }
        branches += line.matches("&&").count() + line.matches("||").count();
    }
    branches
}

/// Compute change risk for a symbol name or repository file path.
pub fn assess_change_risk(
    root: &Path,
    graph: &StructuralGraph,
    target: &str,
) -> RiskReport {
    let norm = normalize_rel(target);
    let is_file = graph.contains_file(&norm);
    let churn_map = refresh_file_churn(root);
    let _ = refresh_test_coverage(root, graph);

    let (files, symbol_names, complexity, scip_coupling, ts_coupling) = if is_file {
        let syms: Vec<String> = graph
            .file(&norm)
            .map(|f| f.facts.symbols.iter().map(|s| s.name.clone()).collect())
            .unwrap_or_default();
        let line_count = std::fs::read_to_string(root.join(&norm))
            .map(|c| c.lines().count())
            .unwrap_or(1);
        let c = complexity_proxy(root, &norm, 1, line_count);
        let mut scip = 0usize;
        let mut ts = 0usize;
        if let Some(f) = graph.file(&norm) {
            for e in &f.facts.call_edges {
                if e.resolution_tier == ResolutionTier::ScipResolved {
                    scip += 1;
                } else {
                    ts += 1;
                }
            }
        }
        (vec![norm.clone()], syms, c, scip, ts)
    } else {
        let defs = graph.definitions(target);
        let files: Vec<String> = defs.iter().map(|d| d.file.to_string()).collect();
        let c: usize = defs
            .iter()
            .map(|d| complexity_proxy(root, &d.file, d.line, d.end_line.max(d.line)))
            .max()
            .unwrap_or(1);
        let mut scip = 0usize;
        let mut ts = 0usize;
        for (e, _) in graph.find_callers(target) {
            if e.resolution_tier == ResolutionTier::ScipResolved {
                scip += 1;
            } else {
                ts += 1;
            }
        }
        (files, vec![target.to_string()], c, scip, ts)
    };

    let mut blast_radius = if is_file {
        graph.find_importers(&norm).len()
            + symbol_names
                .iter()
                .map(|s| graph.find_callers(s).len())
                .sum::<usize>()
    } else {
        graph.find_callers(target).len()
    };

    // Add cross-repo callers when topology is enabled.
    if TraceConfig::load(root).is_ok_and(|c| c.topology.enabled)
        && root.join(crate::topology::TOPOLOGY_DB_REL).is_file()
    {
        if let Ok(topo) = crate::topology::TopologyStore::open_for_root(root) {
            for s in symbol_names.iter().take(5) {
                if let Ok((_, callers)) = topo.find_cross_repo_callers(s, None) {
                    blast_radius += callers.len();
                }
            }
        }
    }

    let churn_90d: usize = files
        .iter()
        .map(|f| churn_map.get(f).copied().unwrap_or(0))
        .max()
        .unwrap_or(0);

    // Heuristic test file count referencing this symbol/file.
    let mut test_files = HashSet::new();
    for s in &symbol_names {
        for (e, _) in graph.find_callers(s) {
            if is_test_file(&e.from_file) {
                test_files.insert(e.from_file.to_string());
            }
        }
    }
    let test_coverage = test_files.len();
    let coupling = scip_coupling * 2 + ts_coupling;

    // Composite risk points.
    let mut points = 0i32;
    if blast_radius >= 8 {
        points += 4;
    } else if blast_radius >= 4 {
        points += 2;
    } else if blast_radius >= 2 {
        points += 1;
    }
    if churn_90d >= 8 {
        points += 3;
    } else if churn_90d >= 4 {
        points += 2;
    } else if churn_90d >= 2 {
        points += 1;
    }
    if complexity >= 10 {
        points += 2;
    } else if complexity >= 5 {
        points += 1;
    }
    if test_coverage == 0 {
        points += 2;
    }
    if coupling >= 6 {
        points += 2;
    } else if coupling >= 3 {
        points += 1;
    }

    let level = if points >= 8 {
        "critical"
    } else if points >= 5 {
        "high"
    } else if points >= 3 {
        "medium"
    } else {
        "low"
    };

    let mut recommendations = Vec::new();
    if test_coverage == 0 {
        recommendations.push(format!("add unit/integration test for `{target}`"));
    }
    if blast_radius >= 4 {
        recommendations.push(format!(
            "review all {blast_radius} callers/importers before changing `{target}`"
        ));
    }
    if churn_90d >= 4 {
        recommendations.push(format!(
            "high churn ({churn_90d} commits in 90d) — keep change minimal and verify with tests"
        ));
    }
    let linked_adrs = adr::find_decisions_for_symbol(root, target, files.first().map(String::as_str));
    let mut adr_status: Option<String> = None;
    if let Some(superseded) = linked_adrs
        .iter()
        .find(|a| a.status.eq_ignore_ascii_case("superseded"))
    {
        adr_status = Some(superseded.status.clone());
        recommendations.push(format!(
            "ADR-{} ({}) was superseded — review the superseding decision before changing `{target}`",
            superseded.adr_id, superseded.title
        ));
    } else if let Some(first_adr) = linked_adrs.first() {
        adr_status = Some(first_adr.status.clone());
        if churn_90d >= 4 {
            recommendations.push(format!(
                "review ADR-{} ({}) before changing high-churn `{target}`",
                first_adr.adr_id, first_adr.title
            ));
        } else {
            recommendations.push(format!(
                "review ADR-{} ({}) before change",
                first_adr.adr_id, first_adr.title
            ));
        }
    } else if let Some((adr_rec, _)) = adr::search(
        root,
        &SearchOptions {
            query: target,
            status: Some("accepted"),
            limit: 1,
        },
    )
    .first()
    {
        adr_status = Some(adr_rec.status.clone());
        recommendations.push(format!("review ADR-{} ({}) before change", adr_rec.id, adr_rec.title));
    }

    RiskReport {
        target: target.to_string(),
        summary: RiskSummary {
            level: level.to_string(),
            factors: RiskFactors {
                blast_radius,
                complexity,
                churn_90d,
                test_coverage,
                coupling,
            },
            recommendations,
            adr_status,
        },
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SymbolChange {
    pub name: String,
    pub kind: String,
    pub line: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blast_radius: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub risk_level: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FileSymbolDiff {
    pub added: Vec<SymbolChange>,
    pub modified: Vec<SymbolChange>,
    pub removed: Vec<SymbolChange>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranchComparison {
    pub base: String,
    pub head: String,
    pub merge_base: String,
    pub files: BTreeMap<String, FileSymbolDiff>,
}

/// Compare two local git branches at the symbol level using `git merge-base`.
pub fn compare_branches(
    root: &Path,
    graph: &StructuralGraph,
    base: &str,
    head: &str,
) -> Result<BranchComparison, String> {
    let mb_out = Command::new("git")
        .args(["merge-base", base, head])
        .current_dir(root)
        .output()
        .map_err(|e| format!("failed to run git merge-base: {e}"))?;
    if !mb_out.status.success() {
        return Err(format!(
            "git merge-base failed: {}",
            String::from_utf8_lossy(&mb_out.stderr).trim()
        ));
    }
    let merge_base = String::from_utf8_lossy(&mb_out.stdout).trim().to_string();

    let diff_out = Command::new("git")
        .args(["diff", "--name-only", &merge_base, head])
        .current_dir(root)
        .output()
        .map_err(|e| format!("failed to run git diff: {e}"))?;
    if !diff_out.status.success() {
        return Err(format!(
            "git diff failed: {}",
            String::from_utf8_lossy(&diff_out.stderr).trim()
        ));
    }

    let mut files: BTreeMap<String, FileSymbolDiff> = BTreeMap::new();
    for raw in String::from_utf8_lossy(&diff_out.stdout).lines() {
        let rel = normalize_rel(raw);
        if rel.is_empty() || crate::tree_sitter_detector::Lang::from_path(&rel).is_none() {
            continue;
        }
        let show = |rev: &str| -> String {
            Command::new("git")
                .args(["show", &format!("{rev}:{rel}")])
                .current_dir(root)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default()
        };
        let old_src = show(&merge_base);
        let new_src = show(head);
        let old_facts = extract_file(&rel, &old_src);
        let new_facts = extract_file(&rel, &new_src);

        let old_map: HashMap<String, &crate::structural::Symbol> = old_facts
            .symbols
            .iter()
            .map(|s| (s.qualified_name(), s))
            .collect();
        let new_map: HashMap<String, &crate::structural::Symbol> = new_facts
            .symbols
            .iter()
            .map(|s| (s.qualified_name(), s))
            .collect();

        let mut fdiff = FileSymbolDiff::default();
        for (qname, nsym) in &new_map {
            match old_map.get(qname) {
                None => fdiff.added.push(SymbolChange {
                    name: qname.clone(),
                    kind: nsym.kind.as_str().to_string(),
                    line: nsym.line,
                    blast_radius: None,
                    risk_level: None,
                }),
                Some(osym) => {
                    let old_body = slice_lines(&old_src, osym.line, osym.end_line.max(osym.line));
                    let new_body = slice_lines(&new_src, nsym.line, nsym.end_line.max(nsym.line));
                    if old_body != new_body || osym.signature != nsym.signature {
                        let rr = assess_change_risk(root, graph, &nsym.name);
                        fdiff.modified.push(SymbolChange {
                            name: qname.clone(),
                            kind: nsym.kind.as_str().to_string(),
                            line: nsym.line,
                            blast_radius: Some(rr.summary.factors.blast_radius),
                            risk_level: Some(rr.summary.level),
                        });
                    }
                }
            }
        }
        for (qname, osym) in &old_map {
            if !new_map.contains_key(qname) {
                fdiff.removed.push(SymbolChange {
                    name: qname.clone(),
                    kind: osym.kind.as_str().to_string(),
                    line: osym.line,
                    blast_radius: None,
                    risk_level: None,
                });
            }
        }
        if !fdiff.added.is_empty() || !fdiff.modified.is_empty() || !fdiff.removed.is_empty() {
            files.insert(rel, fdiff);
        }
    }

    Ok(BranchComparison {
        base: base.to_string(),
        head: head.to_string(),
        merge_base,
        files,
    })
}

fn slice_lines(src: &str, start: usize, end: usize) -> String {
    src.lines()
        .skip(start.saturating_sub(1))
        .take(end.saturating_sub(start) + 1)
        .collect::<Vec<_>>()
        .join("\n")
}
