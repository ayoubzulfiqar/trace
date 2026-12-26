//! Phase 5: Developer experience — `trace bench`, `audit_config`, and
//! rolling local MCP performance telemetry (`[telemetry] enabled = false`).

use crate::config::TraceConfig;
use crate::humanize::now_ms;
use crate::mcp::tool_names;
use crate::scan::{content_hash, scan_repo};
use crate::store::TraceStore;
use crate::task_context::{build_task_context, estimate_tokens};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

// ── 1. Local performance telemetry ────────────────────────────────────────────

const MAX_TELEMETRY_ROWS: i64 = 10_000;

/// Record one MCP tool invocation in `trace_telemetry` (when `[telemetry] enabled = true`).
pub fn record_telemetry(
    root: &Path,
    tool: &str,
    args_json: &str,
    latency_ms: i64,
    result_size_tokens: usize,
    is_error: bool,
) {
    if !TraceConfig::load(root).is_ok_and(|c| c.telemetry.enabled) {
        return;
    }
    let Ok(store) = TraceStore::open(&root.join(".trace/trace.db")) else {
        return;
    };
    let args_hash = format!("{:016x}", content_hash(args_json.as_bytes()));
    let _ = store.conn.execute(
        "INSERT INTO trace_telemetry (timestamp_ms, tool, args_hash, latency_ms, result_size_tokens, error)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            now_ms(),
            tool,
            args_hash,
            latency_ms,
            result_size_tokens as i64,
            i64::from(is_error),
        ],
    );
    // Rolling window: keep last 10,000 entries.
    let _ = store.conn.execute(
        "DELETE FROM trace_telemetry WHERE id NOT IN (SELECT id FROM trace_telemetry ORDER BY id DESC LIMIT ?1)",
        params![MAX_TELEMETRY_ROWS],
    );
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolPerfStats {
    pub tool: String,
    pub count: usize,
    pub p50: i64,
    pub p95: i64,
    pub max: i64,
    pub error_rate: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlowQuery {
    pub timestamp_ms: i64,
    pub tool: String,
    pub args_hash: String,
    pub latency_ms: i64,
    pub result_size_tokens: usize,
    pub error: bool,
}

fn percentile(sorted: &[i64], pct: f64) -> i64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * pct).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// Analyze local `trace_telemetry`: either per-tool percentiles or the `slowest` N queries.
pub fn analyze_perf(root: &Path, slowest: Option<usize>) -> Result<serde_json::Value, String> {
    if !TraceConfig::load(root)?.telemetry.enabled {
        return Err(
            "telemetry is disabled; set `[telemetry] enabled = true` in .trace/config.toml"
                .to_string(),
        );
    }
    let store = TraceStore::open(&root.join(".trace/trace.db")).map_err(|e| e.to_string())?;
    if let Some(n) = slowest {
        let mut stmt = store
            .conn
            .prepare(
                "SELECT timestamp_ms, tool, args_hash, latency_ms, result_size_tokens, error
                 FROM trace_telemetry
                 ORDER BY latency_ms DESC, id DESC
                 LIMIT ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![n as i64], |r| {
                Ok(SlowQuery {
                    timestamp_ms: r.get(0)?,
                    tool: r.get(1)?,
                    args_hash: r.get(2)?,
                    latency_ms: r.get(3)?,
                    result_size_tokens: r.get::<_, i64>(4)? as usize,
                    error: r.get::<_, i64>(5)? != 0,
                })
            })
            .map_err(|e| e.to_string())?;
        let items: Vec<SlowQuery> = rows.filter_map(Result::ok).collect();
        return Ok(serde_json::json!({ "slowest": items }));
    }

    let mut stmt = store
        .conn
        .prepare("SELECT tool, latency_ms, error FROM trace_telemetry ORDER BY tool")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)? != 0,
            ))
        })
        .map_err(|e| e.to_string())?;

    let mut grouped: BTreeMap<String, (Vec<i64>, usize)> = BTreeMap::new();
    for (tool, lat, err) in rows.filter_map(Result::ok) {
        let entry = grouped.entry(tool).or_default();
        entry.0.push(lat);
        if err {
            entry.1 += 1;
        }
    }
    let stats: Vec<ToolPerfStats> = grouped
        .into_iter()
        .map(|(tool, (mut lats, errs))| {
            lats.sort_unstable();
            let count = lats.len();
            let error_rate = ((errs as f64 / count.max(1) as f64) * 1000.0).round() / 1000.0;
            ToolPerfStats {
                tool,
                count,
                p50: percentile(&lats, 0.50),
                p95: percentile(&lats, 0.95),
                max: lats.last().copied().unwrap_or(0),
                error_rate,
            }
        })
        .collect();
    Ok(serde_json::json!({ "tools": stats }))
}

// ── 2. Agent-config drift auditor ─────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditFinding {
    pub file: String,
    pub issue: String,
    pub severity: String, // "warning" | "error" | "info"
    pub suggestion: String,
}

/// Audit common agent-config files for dead paths, oversized configs (> 500 lines),
/// unknown MCP tool names, and duplicate instructions.
pub fn audit_config(root: &Path) -> Vec<AuditFinding> {
    let mut candidates = vec![
        "CLAUDE.md".to_string(),
        "AGENTS.md".to_string(),
        ".cursorrules".to_string(),
        ".aider.conf.yml".to_string(),
        "opencode.json".to_string(),
    ];
    let cursor_rules_dir = root.join(".cursor/rules");
    if cursor_rules_dir.is_dir() {
        if let Ok(entries) = std::fs::read_dir(&cursor_rules_dir) {
            for e in entries.flatten() {
                if e.path().is_file() {
                    if let Ok(rel) = e.path().strip_prefix(root) {
                        candidates.push(rel.to_string_lossy().replace('\\', "/"));
                    }
                }
            }
        }
    }

    let known_tools: HashSet<&str> = tool_names().into_iter().collect();
    let mut findings = Vec::new();

    for rel in candidates {
        let abs = root.join(&rel);
        let Ok(content) = std::fs::read_to_string(&abs) else {
            continue;
        };
        let lines: Vec<&str> = content.lines().collect();
        if lines.len() > 500 {
            findings.push(AuditFinding {
                file: rel.clone(),
                issue: format!("oversized config ({} lines > 500)", lines.len()),
                severity: "warning".to_string(),
                suggestion: "Split large instruction files into focused, scoped rule docs."
                    .to_string(),
            });
        }

        // Duplicate instructions (identical non-trivial lines repeated).
        let mut seen_lines: HashMap<String, usize> = HashMap::new();
        for (idx, line) in lines.iter().enumerate() {
            let t = line.trim();
            if t.len() >= 30 && !t.starts_with('#') && !t.starts_with("```") {
                if let Some(prev) = seen_lines.insert(t.to_string(), idx + 1) {
                    findings.push(AuditFinding {
                        file: rel.clone(),
                        issue: format!("duplicate instruction on lines {prev} and {}", idx + 1),
                        severity: "info".to_string(),
                        suggestion: "Deduplicate repeated instructions to save agent context tokens.".to_string(),
                    });
                }
            }
        }

        // Dead file paths and unknown MCP tool references inside backticks.
        for raw_seg in content.split('`').skip(1).step_by(2) {
            let tok = raw_seg.trim();
            if tok.is_empty() || tok.contains(' ') {
                continue;
            }
            if (tok.starts_with("src/")
                || tok.starts_with("docs/")
                || tok.starts_with("scripts/")
                || tok.starts_with("tests/"))
                && !tok.contains('*')
                && !tok.contains('<')
                && !root.join(tok).exists()
            {
                findings.push(AuditFinding {
                    file: rel.clone(),
                    issue: format!("dead file path reference `{tok}`"),
                    severity: "warning".to_string(),
                    suggestion: format!("Update or remove stale reference to `{tok}`."),
                });
            } else if let Some(tool) = tok.strip_prefix("trace__") {
                if !known_tools.contains(tool) {
                    findings.push(AuditFinding {
                        file: rel.clone(),
                        issue: format!("unknown MCP tool reference `{tok}`"),
                        severity: "error".to_string(),
                        suggestion: "Update tool name to match the connected trace MCP server."
                            .to_string(),
                    });
                }
            } else if (tok.starts_with("find_")
                || tok.starts_with("get_")
                || tok.starts_with("check_")
                || tok.starts_with("list_")
                || tok.starts_with("assess_")
                || tok.starts_with("compare_")
                || tok.starts_with("analyze_"))
                && !tok.contains('/')
                && !tok.contains('.')
                && !known_tools.contains(tok)
            {
                findings.push(AuditFinding {
                    file: rel.clone(),
                    issue: format!("possible unknown tool name `{tok}`"),
                    severity: "warning".to_string(),
                    suggestion: "Verify this tool name exists in `trace` MCP `tools/list`."
                        .to_string(),
                });
            }
        }
    }
    findings
}

// ── 3. Built-in `trace bench` command ─────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchTask {
    pub label: String,
    pub task_description: String,
    pub expected_symbols: Vec<String>,
    pub target_symbol: Option<String>,
    pub target_file: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchRow {
    pub task: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    pub recall_hits: usize,
    pub recall_total: usize,
    pub mcp_ctx_tokens: usize,
    pub mcp_ind_tokens: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missed_symbols: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchReport {
    pub fixture: String,
    pub tasks: usize,
    pub recall_hits: usize,
    pub recall_total: usize,
    pub recall_pct: f64,
    pub mcp_ctx_tokens: usize,
    pub mcp_ind_tokens: usize,
    pub payload_reduction_pct: f64,
    pub max_mcp_ctx_tokens: usize,
    pub rows: Vec<BenchRow>,
}

fn default_bench_fixture(dir: &Path) -> Vec<BenchTask> {
    let write = |rel: &str, content: &str| {
        let p = dir.join(rel);
        let _ = std::fs::create_dir_all(p.parent().unwrap());
        let _ = std::fs::write(p, content);
    };
    write(
        "packages/auth/src/tokens.rs",
        "pub struct TokenClaims { pub user_id: String, pub exp_secs: u64 }\npub fn verify_token(tok: &str) -> bool { check_expiry(&parse_claims(tok)) }\npub fn parse_claims(tok: &str) -> TokenClaims { TokenClaims { user_id: tok.into(), exp_secs: 1 } }\npub fn check_expiry(c: &TokenClaims) -> bool { c.exp_secs > 0 }\n",
    );
    write(
        "packages/auth/src/middleware.rs",
        "use crate::auth::tokens::verify_token;\npub fn require_auth(h: &str) -> bool { verify_token(h) }\n",
    );
    write(
        "packages/billing/src/ledger.rs",
        "pub struct ChargeRequest { pub cents: u64 }\npub fn charge_card(r: &ChargeRequest) -> u64 { r.cents }\npub fn refund_charge(id: &str) -> bool { !id.is_empty() }\n",
    );
    write(
        "packages/orders/src/service.rs",
        "use crate::auth::middleware::require_auth;\nuse crate::billing::ledger::{charge_card, ChargeRequest, refund_charge};\npub fn create_order(h: &str) -> u64 { if require_auth(h) { charge_card(&ChargeRequest { cents: 100 }) } else { 0 } }\npub fn cancel_order(id: &str) -> bool { refund_charge(id) }\n",
    );
    vec![
        BenchTask {
            label: "rename verify_token".into(),
            task_description: "Rename verify_token in packages/auth/src/tokens.rs".into(),
            expected_symbols: vec!["verify_token".into(), "require_auth".into()],
            target_symbol: Some("verify_token".into()),
            target_file: Some("packages/auth/src/tokens.rs".into()),
            category: Some("rename".into()),
        },
        BenchTask {
            label: "add field to TokenClaims".into(),
            task_description: "Add tenant_id field to TokenClaims in packages/auth/src/tokens.rs".into(),
            expected_symbols: vec!["TokenClaims".into(), "parse_claims".into(), "check_expiry".into()],
            target_symbol: Some("TokenClaims".into()),
            target_file: Some("packages/auth/src/tokens.rs".into()),
            category: Some("add_field".into()),
        },
        BenchTask {
            label: "fix refund_charge".into(),
            task_description: "Fix refund_charge idempotency in packages/billing/src/ledger.rs".into(),
            expected_symbols: vec!["refund_charge".into(), "cancel_order".into()],
            target_symbol: Some("refund_charge".into()),
            target_file: Some("packages/billing/src/ledger.rs".into()),
            category: Some("bug_fix".into()),
        },
        BenchTask {
            label: "refactor create_order".into(),
            task_description: "Refactor create_order in packages/orders/src/service.rs".into(),
            expected_symbols: vec!["create_order".into(), "require_auth".into(), "charge_card".into()],
            target_symbol: Some("create_order".into()),
            target_file: Some("packages/orders/src/service.rs".into()),
            category: Some("refactor".into()),
        },
        BenchTask {
            label: "add field to ChargeRequest".into(),
            task_description: "Add currency field to ChargeRequest in packages/billing/src/ledger.rs".into(),
            expected_symbols: vec!["ChargeRequest".into(), "charge_card".into(), "create_order".into()],
            target_symbol: Some("ChargeRequest".into()),
            target_file: Some("packages/billing/src/ledger.rs".into()),
            category: Some("add_field".into()),
        },
    ]
}

struct TempFixtureDir(std::path::PathBuf);

impl TempFixtureDir {
    fn new() -> Result<Self, String> {
        let path = std::env::temp_dir().join(format!(
            "trace-bench-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&path).map_err(|e| format!("failed to create temp fixture: {e}"))?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempFixtureDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Run the built-in discovery benchmark on either a user-supplied fixture (with
/// `.trace/bench_tasks.json`) or a built-in temporary multi-package fixture.
pub fn run_bench(fixture: Option<&Path>) -> Result<BenchReport, String> {
    run_bench_with_tasks(fixture, None)
}

/// Run the discovery benchmark using an explicit tasks JSON file when provided.
pub fn run_bench_with_tasks(
    fixture: Option<&Path>,
    tasks_override: Option<&Path>,
) -> Result<BenchReport, String> {
    let temp_holder;
    let (root, tasks, label) = if let Some(path) = fixture {
        let tasks_path = tasks_override
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| path.join(".trace/bench_tasks.json"));
        let raw = std::fs::read_to_string(&tasks_path)
            .map_err(|e| format!("failed to read {}: {e}", tasks_path.display()))?;
        let tasks: Vec<BenchTask> = serde_json::from_str(&raw)
            .map_err(|e| format!("invalid {}: {e}", tasks_path.display()))?;
        (path.to_path_buf(), tasks, path.display().to_string())
    } else if let Some(tasks_path) = tasks_override {
        let raw = std::fs::read_to_string(tasks_path)
            .map_err(|e| format!("failed to read {}: {e}", tasks_path.display()))?;
        let tasks: Vec<BenchTask> = serde_json::from_str(&raw)
            .map_err(|e| format!("invalid {}: {e}", tasks_path.display()))?;
        (
            std::env::current_dir().map_err(|e| format!("failed to get cwd: {e}"))?,
            tasks,
            tasks_path.display().to_string(),
        )
    } else {
        temp_holder = TempFixtureDir::new()?;
        let tasks = default_bench_fixture(temp_holder.path());
        (
            temp_holder.path().to_path_buf(),
            tasks,
            "built-in fixture".to_string(),
        )
    };

    let (mut graph, _) = scan_repo(&root);
    if TraceConfig::load(&root).is_ok_and(|c| c.scip.enabled) {
        let db_path = root.join(".trace/trace.db");
        if db_path.is_file() {
            if let Ok(store) = TraceStore::open(&db_path) {
                if let Ok(scip_edges) = store.load_scip_edges() {
                    crate::scip_ingest::merge_scip_edges_into_graph(&mut graph, &scip_edges);
                }
            }
        }
    }
    let mut rows = Vec::new();
    let mut total_hits = 0usize;
    let mut total_gt = 0usize;
    let mut total_ctx = 0usize;
    let mut total_ind = 0usize;
    let mut max_ctx = 0usize;

    for task in &tasks {
        let ctx = build_task_context(&root, &graph, &task.task_description, None, Some(2000));
        let ctx_tokens = estimate_tokens(&serde_json::to_string(&ctx).unwrap_or_default());
        max_ctx = max_ctx.max(ctx_tokens);
        let returned: HashSet<String> = ctx
            .entries
            .iter()
            .map(|e| e.symbol.rsplit([':', '.']).next().unwrap_or(&e.symbol).to_string())
            .collect();
        let mut missed_symbols = Vec::new();
        let mut hits = 0usize;
        for s in &task.expected_symbols {
            let short = s.rsplit([':', '.']).next().unwrap_or(s.as_str());
            if returned.contains(short) || ctx.entries.iter().any(|e| e.symbol == *s) {
                hits += 1;
            } else {
                missed_symbols.push(s.clone());
            }
        }

        // Individual 6-tool baseline matching scripts/bench_discovery.sh:
        // find_symbol, find_callers, find_callees, find_importers, find_impact, get_symbol_outline.
        let mut ind_tokens = 0usize;
        if let Some(sym) = &task.target_symbol {
            let q = crate::structural::SymbolQuery {
                text: sym,
                kind: None,
                exported_only: false,
                path_prefix: None,
                limit: 20,
                include_synthetic: false,
            };
            let syms: Vec<_> = graph.find_symbols(&q).into_iter().map(|(s, _)| s).collect();
            ind_tokens += estimate_tokens(&serde_json::to_string(&syms).unwrap_or_default());
            ind_tokens += estimate_tokens(&serde_json::to_string(&graph.find_callers(sym)).unwrap_or_default());
            ind_tokens += estimate_tokens(&serde_json::to_string(&graph.find_callees(sym, None)).unwrap_or_default());
            ind_tokens += estimate_tokens(&serde_json::to_string(&graph.find_impact(sym, 3)).unwrap_or_default());
        }
        if let Some(file) = &task.target_file {
            let importers: Vec<_> = graph
                .find_importers(file)
                .into_iter()
                .map(|h| serde_json::json!({ "import": h.import, "resolved": h.resolved }))
                .collect();
            ind_tokens += estimate_tokens(&serde_json::to_string(&importers).unwrap_or_default());
            if let Some(idx) = graph.file(file) {
                ind_tokens += estimate_tokens(&serde_json::to_string(&idx.facts.symbols).unwrap_or_default());
            }
        }

        total_hits += hits;
        total_gt += task.expected_symbols.len();
        total_ctx += ctx_tokens;
        total_ind += ind_tokens;
        rows.push(BenchRow {
            task: task.label.clone(),
            category: task.category.clone(),
            recall_hits: hits,
            recall_total: task.expected_symbols.len(),
            mcp_ctx_tokens: ctx_tokens,
            mcp_ind_tokens: ind_tokens,
            missed_symbols,
        });
    }

    let recall_pct = if total_gt == 0 {
        100.0
    } else {
        ((total_hits as f64 / total_gt as f64) * 1000.0).round() / 10.0
    };
    let payload_reduction_pct = if total_ind == 0 {
        0.0
    } else {
        (((total_ind as f64 - total_ctx as f64) / total_ind as f64) * 1000.0).round() / 10.0
    };

    Ok(BenchReport {
        fixture: label,
        tasks: tasks.len(),
        recall_hits: total_hits,
        recall_total: total_gt,
        recall_pct,
        mcp_ctx_tokens: total_ctx,
        mcp_ind_tokens: total_ind,
        payload_reduction_pct,
        max_mcp_ctx_tokens: max_ctx,
        rows,
    })
}
