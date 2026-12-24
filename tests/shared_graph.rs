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

    // Topology tools explicitly report that they require a local daemon in connected mode.
    for (tool, args) in [
        ("list_projects", json!({})),
        ("find_cross_repo_callers", json!({ "symbol": "charge_card" })),
        ("get_cross_repo_impact", json!({ "symbol": "charge_card" })),
    ] {
        let (msg, tool_err) = call_tool(&server, &mut session, tool, args);
        assert!(tool_err, "{tool} should error in connected mode: {msg}");
        let text = msg.as_str().unwrap_or("");
        assert!(
            text.contains("local daemon") && text.contains("connected mode"),
            "{tool} gave unclear message: {text}"
        );
    }

    shared_graph::disconnect(consumer.path()).unwrap();
}
