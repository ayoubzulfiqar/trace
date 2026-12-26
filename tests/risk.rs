use serde_json::{json, Value};
use std::process::Command;
use tempfile::TempDir;
use trace::config::TraceConfig;
use trace::mcp::{Server, Session};

fn init(server: &Server) -> Session {
    let mut session = Session::default();
    let req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": { "protocolVersion": "2025-06-18", "clientInfo": { "name": "test" } }
    });
    server.handle_message(&mut session, &req.to_string());
    session
}

fn call_tool(server: &Server, session: &mut Session, name: &str, args: Value) -> (Value, bool) {
    let req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": { "name": name, "arguments": args }
    });
    let raw = server.handle_message(session, &req.to_string()).unwrap();
    let resp: Value = serde_json::from_str(&raw).unwrap();
    let is_error = resp["result"]["isError"].as_bool().unwrap_or(false);
    let text = resp["result"]["content"][0]["text"].as_str().unwrap_or("");
    let body: Value = serde_json::from_str(text).unwrap_or(Value::String(text.to_string()));
    (body, is_error)
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let out = Command::new("git").args(args).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn risk_scoring_branch_diff_and_task_context_risk_summary_work() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();

    std::fs::write(
        dir.path().join("src/core.rs"),
        "pub fn hot_fn(x: i32) -> i32 {\n  if x > 0 && x < 10 { x } else if x == 0 { 1 } else { 2 }\n}\npub fn removed_fn() {}\n",
    )
    .unwrap();
    let callers = (0..5)
        .map(|i| format!("pub fn caller_{i}() {{ crate::core::hot_fn({i}); }}\n"))
        .collect::<String>();
    std::fs::write(dir.path().join("src/callers.rs"), &callers).unwrap();

    git(dir.path(), &["init", "-b", "main"]);
    git(dir.path(), &["config", "user.email", "t@example.com"]);
    git(dir.path(), &["config", "user.name", "Test"]);
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-m", "initial"]);

    // Add churn on main so hot_fn scores high/critical with no tests.
    for i in 1..=4 {
        std::fs::write(
            dir.path().join("src/core.rs"),
            format!("// rev {i}\npub fn hot_fn(x: i32) -> i32 {{\n  if x > 0 && x < 10 {{ x + {i} }} else if x == 0 {{ 1 }} else {{ 2 }}\n}}\npub fn removed_fn() {{}}\n"),
        )
        .unwrap();
        git(dir.path(), &["add", "src/core.rs"]);
        git(dir.path(), &["commit", "-m", &format!("churn {i}")]);
    }

    // Create feature branch adding a symbol, modifying hot_fn, and removing removed_fn.
    git(dir.path(), &["checkout", "-b", "feat"]);
    std::fs::write(
        dir.path().join("src/core.rs"),
        "pub fn hot_fn(x: i32) -> i32 {\n  if x > 0 && x < 10 { x + 99 } else { 0 }\n}\npub fn added_fn() {}\n",
    )
    .unwrap();
    git(dir.path(), &["add", "src/core.rs"]);
    git(dir.path(), &["commit", "-m", "feature changes"]);

    let mut cfg = TraceConfig::default();
    cfg.risk.enabled = true;
    cfg.save(dir.path()).unwrap();

    let server = Server::new(dir.path().to_path_buf());
    let mut session = init(&server);

    let (risk, err) = call_tool(
        &server,
        &mut session,
        "assess_change_risk",
        json!({ "symbol_or_file": "hot_fn" }),
    );
    assert!(!err, "{risk}");
    let level = risk["level"].as_str().unwrap();
    assert!(matches!(level, "high" | "critical"), "expected high/critical: {risk}");
    assert_eq!(risk["factors"]["test_coverage"], 0);
    assert!(risk["factors"]["blast_radius"].as_u64().unwrap() >= 5);

    let (diff, err) = call_tool(
        &server,
        &mut session,
        "compare_branches",
        json!({ "base": "main", "head": "feat" }),
    );
    assert!(!err, "{diff}");
    let core_diff = &diff["files"]["src/core.rs"];
    assert_eq!(core_diff["added"][0]["name"], "added_fn", "{diff}");
    assert_eq!(core_diff["modified"][0]["name"], "hot_fn", "{diff}");
    assert_eq!(core_diff["removed"][0]["name"], "removed_fn", "{diff}");

    let (ctx, err) = call_tool(
        &server,
        &mut session,
        "get_task_context",
        json!({ "task_description": "Update hot_fn behavior" }),
    );
    assert!(!err, "{ctx}");
    assert!(ctx["risk_summary"].is_object(), "expected risk_summary: {ctx}");
}

#[test]
fn team_decision_memory_surfaces_adrs_in_task_context_and_risk_reports() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::create_dir_all(dir.path().join("docs/decisions")).unwrap();
    std::fs::write(
        dir.path().join("src/auth.rs"),
        "pub fn verify_token(tok: &str) -> bool { !tok.is_empty() }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("docs/decisions/0001-token-verification.md"),
        "---\nid: \"0001\"\ntitle: Token verification policy\nstatus: Superseded\ndate: 2026-01-01\n---\n\n## Context\nLegacy check in verify_token.\n\n## Decision\nUse HMAC-SHA256 inside verify_token.\n",
    )
    .unwrap();

    let mut cfg = TraceConfig::default();
    cfg.risk.enabled = true;
    cfg.save(dir.path()).unwrap();

    let server = Server::new(dir.path().to_path_buf());
    let mut session = init(&server);

    let (found, err) = call_tool(
        &server,
        &mut session,
        "find_decisions_for_symbol",
        json!({ "symbol": "verify_token" }),
    );
    assert!(!err, "{found}");
    assert_eq!(found["total"], 1, "{found}");
    assert_eq!(found["decisions"][0]["adr_id"], "0001");
    assert_eq!(found["decisions"][0]["status"], "Superseded");

    let (ctx, err) = call_tool(
        &server,
        &mut session,
        "get_task_context",
        json!({ "task_description": "Modify verify_token" }),
    );
    assert!(!err, "{ctx}");
    let entries = ctx["entries"].as_array().unwrap();
    assert!(
        entries.iter().any(|e| {
            e["adrs"]
                .as_array()
                .is_some_and(|a| a.iter().any(|d| d["adr_id"] == "0001"))
        }),
        "expected ADR metadata on task_context entry: {ctx}"
    );

    let (risk, err) = call_tool(
        &server,
        &mut session,
        "assess_change_risk",
        json!({ "symbol_or_file": "verify_token" }),
    );
    assert!(!err, "{risk}");
    assert_eq!(risk["adr_status"], "Superseded", "{risk}");
    assert!(
        risk["recommendations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r.as_str().unwrap_or("").contains("superseding decision")),
        "expected superseding decision recommendation: {risk}"
    );
}

#[test]
fn imported_lcov_coverage_sets_zero_coverage_and_lists_uncovered_callers() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/pay.rs"),
        "pub fn charge(cents: u64) -> bool {\n    cents > 0\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/api.rs"),
        "use crate::pay::charge;\npub fn checkout() -> bool {\n    charge(100)\n}\n",
    )
    .unwrap();
    let lcov = dir.path().join("lcov.info");
    std::fs::write(
        &lcov,
        "TN:\nSF:src/pay.rs\nDA:1,0\nDA:2,0\nDA:3,0\nend_of_record\nSF:src/api.rs\nDA:2,0\nDA:3,0\nDA:4,0\nend_of_record\n",
    )
    .unwrap();

    let mut cfg = TraceConfig::default();
    cfg.risk.enabled = true;
    cfg.save(dir.path()).unwrap();

    let report = trace::risk::import_coverage_report(dir.path(), &lcov).unwrap();
    assert_eq!(report.format, "lcov");
    assert_eq!(report.lines_stored, 6);

    let server = Server::new(dir.path().to_path_buf());
    let mut session = init(&server);
    let (risk, err) = call_tool(
        &server,
        &mut session,
        "assess_change_risk",
        json!({ "symbol_or_file": "charge" }),
    );
    assert!(!err, "{risk}");
    assert_eq!(risk["coverage"], 0.0, "expected 0.0 coverage from lcov: {risk}");

    let (uncov, err) = call_tool(
        &server,
        &mut session,
        "get_uncovered_callers",
        json!({ "symbol": "charge" }),
    );
    assert!(!err, "{uncov}");
    assert_eq!(uncov["total"], 1, "{uncov}");
    assert_eq!(uncov["uncovered_callers"][0]["caller"], "checkout");
    assert_eq!(uncov["uncovered_callers"][0]["source"], "line_coverage");
}
