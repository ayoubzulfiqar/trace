use serde_json::{json, Value};
use tempfile::TempDir;
use trace::config::TraceConfig;
use trace::dx;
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

#[test]
fn bench_audit_config_and_telemetry_work() {
    let report = dx::run_bench(None).unwrap();
    assert_eq!(report.recall_hits, report.recall_total, "{report:?}");
    assert!(report.max_mcp_ctx_tokens <= 1500);

    let dir = TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("AGENTS.md"),
        "Check `src/does_not_exist.rs` and call `trace__nonexistent_tool` before editing.\n\
         Always run tests before committing your final changes.\n\
         Always run tests before committing your final changes.\n",
    )
    .unwrap();

    let mut cfg = TraceConfig::default();
    cfg.telemetry.enabled = true;
    cfg.save(dir.path()).unwrap();

    let server = Server::new(dir.path().to_path_buf());
    let mut session = init(&server);

    let (audit, err) = call_tool(&server, &mut session, "audit_config", json!({}));
    assert!(!err, "{audit}");
    let findings = audit["findings"].as_array().unwrap();
    assert!(findings.iter().any(|f| f["issue"].as_str().unwrap_or("").contains("dead file path")));
    assert!(findings.iter().any(|f| f["issue"].as_str().unwrap_or("").contains("unknown MCP tool")));
    assert!(findings.iter().any(|f| f["issue"].as_str().unwrap_or("").contains("duplicate")));

    // Generate telemetry entries and query analyze_perf.
    let _ = call_tool(&server, &mut session, "get_repo_overview", json!({}));
    let (perf, err) = call_tool(&server, &mut session, "analyze_perf", json!({}));
    assert!(!err, "{perf}");
    assert!(!perf["tools"].as_array().unwrap().is_empty(), "{perf}");

    let (slow, err) = call_tool(&server, &mut session, "analyze_perf", json!({ "slowest": 2 }));
    assert!(!err, "{slow}");
    assert!(!slow["slowest"].as_array().unwrap().is_empty(), "{slow}");
}
