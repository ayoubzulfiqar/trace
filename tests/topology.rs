use serde_json::{json, Value};
use tempfile::TempDir;
use trace::config::TraceConfig;
use trace::mcp::{Server, Session};
use trace::topology;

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
fn topology_mcp_tools_respect_flag_and_find_cross_repo_callers() {
    let ws = TempDir::new().unwrap();
    let lib = ws.path().join("core-lib");
    let svc = ws.path().join("billing-svc");

    std::fs::create_dir_all(lib.join("src")).unwrap();
    std::fs::write(
        lib.join("Cargo.toml"),
        "[package]\nname = \"core-lib\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        lib.join("src/lib.rs"),
        "pub fn calculate_tax(amount: u64) -> u64 {\n    amount / 10\n}\n",
    )
    .unwrap();

    std::fs::create_dir_all(svc.join("src")).unwrap();
    std::fs::write(
        svc.join("Cargo.toml"),
        "[package]\nname = \"billing-svc\"\nversion = \"0.1.0\"\n[dependencies]\ncore-lib = { path = \"../core-lib\" }\n",
    )
    .unwrap();
    std::fs::write(
        svc.join("src/main.rs"),
        "use core_lib::calculate_tax;\npub fn bill(amount: u64) -> u64 {\n    calculate_tax(amount)\n}\n",
    )
    .unwrap();

    let server = Server::new(svc.clone());
    let mut session = init(&server);

    // Disabled by default.
    let (msg, err) = call_tool(&server, &mut session, "list_projects", json!({}));
    assert!(err);
    assert!(msg.as_str().unwrap().contains("topology"));

    // Enable, init, scan.
    let mut cfg = TraceConfig::default();
    cfg.topology.enabled = true;
    cfg.save(&svc).unwrap();
    topology::init_topology(&svc).unwrap();
    topology::scan_topology(&svc).unwrap();

    let (projects, err) = call_tool(&server, &mut session, "list_projects", json!({}));
    assert!(!err, "{projects}");
    assert_eq!(projects["total"], 2);

    let (callers, err) = call_tool(
        &server,
        &mut session,
        "find_cross_repo_callers",
        json!({ "symbol": "calculate_tax", "project": "core-lib" }),
    );
    assert!(!err, "{callers}");
    let hit = callers["callers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["project"] == "billing-svc")
        .expect("billing-svc caller missing");
    assert_eq!(hit["file"], "src/main.rs");
    assert_eq!(hit["line"], 3);
    assert_eq!(hit["caller"], "bill");
    assert_eq!(hit["confidence"], "manifest_linked");
    assert_eq!(hit["resolution_tier"], "tree_sitter");

    let (impact, err) = call_tool(
        &server,
        &mut session,
        "get_cross_repo_impact",
        json!({ "symbol": "calculate_tax" }),
    );
    assert!(!err, "{impact}");
    assert_eq!(
        impact["callers"][0]["resolution_tier"], "tree_sitter",
        "{impact}"
    );
    assert_eq!(
        impact["dependency_edges"][0]["resolution_tier"], "manifest_only",
        "{impact}"
    );
    let impacted: Vec<&str> = impact["impacted_projects"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(impacted.contains(&"core-lib"));
    assert!(impacted.contains(&"billing-svc"));

    // When [topology] enabled = true, get_task_context includes cross-repo callers and impact.
    let (ctx, err) = call_tool(
        &server,
        &mut session,
        "get_task_context",
        json!({ "task_description": "Update calculate_tax rounding logic" }),
    );
    assert!(!err, "{ctx}");
    let entries = ctx["entries"].as_array().unwrap();
    assert!(
        entries
            .iter()
            .any(|e| e["kind"] == "cross_repo_definition"
                && e["file"] == "core-lib:src/lib.rs"),
        "expected cross-repo definition from core-lib: {entries:?}"
    );
    assert!(
        entries
            .iter()
            .any(|e| e["kind"] == "cross_repo_caller"
                && e["file"] == "billing-svc:src/main.rs"
                && e["resolution_tier"] == "tree_sitter"),
        "expected cross-repo caller from billing-svc: {entries:?}"
    );
    assert!(ctx["suggested_next_tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t == "get_cross_repo_impact"));
}
