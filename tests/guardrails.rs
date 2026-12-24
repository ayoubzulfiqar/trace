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

fn run_git(dir: &std::path::Path, args: &[&str]) {
    let out = Command::new("git").args(args).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn pre_edit_gate_duplication_rename_and_drift_work() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src/controllers")).unwrap();
    std::fs::create_dir_all(dir.path().join("src/db")).unwrap();
    std::fs::write(
        dir.path().join(".architectural-rules.json"),
        r#"{"rules":[{"id":"no-db","target_path":"src/controllers/**","forbidden_imports":["crate::db"],"severity":"error","message":"No db in controllers"}]}"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/db/pool.rs"),
        "pub fn query_user() {}\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/controllers/users.rs"),
        "pub fn list_users() {}\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/controllers/api.rs"),
        "use crate::controllers::users::list_users;\npub fn handler() { list_users(); }\n",
    )
    .unwrap();

    // Create git history: initial clean commit, then introduce forbidden import.
    run_git(dir.path(), &["init"]);
    run_git(dir.path(), &["config", "user.email", "test@example.com"]);
    run_git(dir.path(), &["config", "user.name", "Test"]);
    run_git(dir.path(), &["add", "."]);
    run_git(dir.path(), &["commit", "-m", "clean baseline"]);

    let mut cfg = TraceConfig::default();
    cfg.guardrails.pre_edit_gate = true;
    cfg.guardrails.duplicate_detection = true;
    cfg.save(dir.path()).unwrap();

    let server = Server::new(dir.path().to_path_buf());
    let mut session = init(&server);

    // Pre-edit gate blocks forbidden import and updates trace://guardrails/status.
    let (gate, err) = call_tool(
        &server,
        &mut session,
        "check_edit_safe",
        json!({
            "file": "src/controllers/users.rs",
            "proposed_change": "use crate::db::pool;\npub fn list_users() {}\n"
        }),
    );
    assert!(!err, "{gate}");
    assert_eq!(gate["verdict"], "block", "{gate}");

    let rread = json!({"jsonrpc":"2.0","id":3,"method":"resources/read","params":{"uri":"trace://guardrails/status"}});
    let rraw = server.handle_message(&mut session, &rread.to_string()).unwrap();
    let rval: Value = serde_json::from_str(&rraw).unwrap();
    assert!(rval["result"]["contents"][0]["text"].as_str().unwrap().contains("\"block\""));

    // Duplicate detection returns existing symbol.
    let (dup, err) = call_tool(
        &server,
        &mut session,
        "check_duplication",
        json!({ "symbol_name": "list_users" }),
    );
    assert!(!err, "{dup}");
    assert!(!dup["matches"].as_array().unwrap().is_empty(), "{dup}");
    assert_eq!(dup["matches"][0]["name"], "list_users");

    // Rename check lists callers and detects collision.
    let (ren, err) = call_tool(
        &server,
        &mut session,
        "check_rename",
        json!({ "old_name": "list_users", "new_name": "handler" }),
    );
    assert!(!err, "{ren}");
    assert_eq!(ren["safe"], false);
    assert!(!ren["references"].as_array().unwrap().is_empty());
    assert!(!ren["collisions"].as_array().unwrap().is_empty());

    // Introduce violation and commit to verify drift trend.
    std::fs::write(
        dir.path().join("src/controllers/users.rs"),
        "use crate::db::pool;\npub fn list_users() {}\n",
    )
    .unwrap();
    run_git(dir.path(), &["add", "."]);
    run_git(dir.path(), &["commit", "-m", "introduce violation"]);

    let (drift, err) = call_tool(
        &server,
        &mut session,
        "check_architecture_drift",
        json!({ "days": 30 }),
    );
    assert!(!err, "{drift}");
    assert_eq!(drift["git_available"], true);
    assert_eq!(drift["trend"], "worsening", "{drift}");
    assert!(drift["introduced_count"].as_u64().unwrap() >= 1);
}
