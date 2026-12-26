use serde_json::{json, Value};
use tempfile::TempDir;
use trace::mcp::{Server, Session};
use trace::shared_graph;

fn init(server: &Server) -> Session {
    let mut session = Session::default();
    let req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "clientInfo": { "name": "test" }
        }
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
fn second_instance_connects_to_published_snapshot_and_answers_task_context_without_reindexing() {
    let publisher = TempDir::new().unwrap();
    let share = TempDir::new().unwrap();
    let consumer = TempDir::new().unwrap();

    // Publisher has source files.
    std::fs::create_dir_all(publisher.path().join("src")).unwrap();
    std::fs::write(
        publisher.path().join("src/billing.rs"),
        "pub fn charge_card(cents: u64) -> bool { cents > 0 }\npub fn refund_card() {}\n",
    )
    .unwrap();
    std::fs::write(
        publisher.path().join("src/checkout.rs"),
        "use crate::billing::charge_card;\npub fn submit_order() -> bool { charge_card(500) }\n",
    )
    .unwrap();

    let published =
        shared_graph::publish_snapshot(publisher.path(), share.path(), Some("s3cr3t")).unwrap();
    assert_eq!(published.manifest.file_count, 2);

    // Consumer directory intentionally contains NO source files — proving queries
    // are served strictly from the read-only published snapshot without re-indexing.
    shared_graph::connect(
        consumer.path(),
        share.path(),
        Some(3600),
        Some("s3cr3t".into()),
    )
    .unwrap();

    let server = Server::new(consumer.path().to_path_buf());
    let mut session = init(&server);
    let (ctx, err) = call_tool(
        &server,
        &mut session,
        "get_task_context",
        json!({ "task_description": "Modify charge_card validation logic" }),
    );
    assert!(!err, "{ctx}");
    let syms: Vec<&str> = ctx["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["symbol"].as_str())
        .collect();
    assert!(syms.contains(&"charge_card"), "symbols: {syms:?}");
    assert!(syms.contains(&"submit_order"), "symbols: {syms:?}");

    // Topology tools explicitly report when no topology snapshot is bundled.
    for (tool, args) in [
        ("list_projects", json!({})),
        ("find_cross_repo_callers", json!({ "symbol": "charge_card" })),
        ("get_cross_repo_impact", json!({ "symbol": "charge_card" })),
    ] {
        let (msg, tool_err) = call_tool(&server, &mut session, tool, args);
        assert!(tool_err, "{tool} should error without bundled topology: {msg}");
        let text = msg.as_str().unwrap_or("");
        assert!(
            text.contains("local daemon") && text.contains("connected mode"),
            "{tool} gave unclear message: {text}"
        );
    }

    shared_graph::disconnect(consumer.path()).unwrap();
}

#[test]
fn connected_instance_queries_bundled_topology_snapshot_without_reindexing() {
    let ws = TempDir::new().unwrap();
    let lib = ws.path().join("auth-lib");
    let svc = ws.path().join("orders-svc");
    let share = TempDir::new().unwrap();
    let consumer = TempDir::new().unwrap();

    std::fs::create_dir_all(lib.join("src")).unwrap();
    std::fs::write(
        lib.join("Cargo.toml"),
        "[package]\nname = \"auth-lib\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        lib.join("src/lib.rs"),
        "pub fn verify_token(tok: &str) -> bool { !tok.is_empty() }\n",
    )
    .unwrap();

    std::fs::create_dir_all(svc.join("src")).unwrap();
    std::fs::write(
        svc.join("Cargo.toml"),
        "[package]\nname = \"orders-svc\"\nversion = \"0.1.0\"\n[dependencies]\nauth-lib = { path = \"../auth-lib\" }\n",
    )
    .unwrap();
    std::fs::write(
        svc.join("src/main.rs"),
        "use auth_lib::verify_token;\npub fn create_order(tok: &str) -> bool { verify_token(tok) }\n",
    )
    .unwrap();

    let mut cfg = trace::config::TraceConfig::default();
    cfg.topology.enabled = true;
    cfg.save(&svc).unwrap();
    trace::topology::init_topology(&svc).unwrap();
    trace::topology::scan_topology(&svc).unwrap();

    let report = shared_graph::publish_snapshot(&svc, share.path(), None).unwrap();
    assert!(report.manifest.has_topology);
    assert!(share.path().join(shared_graph::TOPOLOGY_SNAPSHOT_FILE).is_file());

    // Consumer connects in an empty directory with role = "security".
    shared_graph::connect(consumer.path(), share.path(), Some(3600), None).unwrap();
    let mut consumer_cfg = trace::config::TraceConfig::load(consumer.path()).unwrap();
    consumer_cfg.shared_graph.role = "security".into();
    consumer_cfg.save(consumer.path()).unwrap();

    let server = Server::new(consumer.path().to_path_buf());
    let mut session = init(&server);
    let (projects, err) = call_tool(&server, &mut session, "list_projects", json!({}));
    assert!(!err, "{projects}");
    assert_eq!(projects["total"], 2, "expected 2 bundled projects: {projects}");

    let (xcallers, err) = call_tool(
        &server,
        &mut session,
        "find_cross_repo_callers",
        json!({ "symbol": "verify_token", "project": "auth-lib" }),
    );
    assert!(!err, "{xcallers}");

    let (ctx, err) = call_tool(
        &server,
        &mut session,
        "get_task_context",
        json!({ "task_description": "Update create_order auth flow" }),
    );
    assert!(!err, "{ctx}");
    let entries = ctx["entries"].as_array().unwrap();
    assert!(
        entries.iter().any(|e| e["rationale"].as_str().unwrap_or("").contains("role:security")),
        "expected security role rationale: {ctx}"
    );
}
