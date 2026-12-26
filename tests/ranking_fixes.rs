use serde_json::{json, Value};
use tempfile::TempDir;
use trace::config::TraceConfig;
use trace::mcp::{Server, Session};
use trace::structural::{classify_source_class, detect_synthetic_kind, SourceClass};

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
fn bug_a_excludes_synthetic_nodes_from_find_symbol_and_task_context() {
    assert_eq!(detect_synthetic_kind("<module>"), Some("module"));
    assert_eq!(detect_synthetic_kind("<anonymous>"), Some("anonymous"));
    assert_eq!(detect_synthetic_kind("<lambda>"), Some("lambda"));
    assert_eq!(detect_synthetic_kind("<comprehension>"), Some("comprehension"));
    assert_eq!(detect_synthetic_kind("parse"), None);

    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src/flask")).unwrap();
    std::fs::write(
        dir.path().join("src/flask/wrappers.py"),
        "class Request:\n    def user(self):\n        return self\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/parse.ts"),
        "export function parse(input: string) { return input; }\nexport const fn = () => parse('x');\n",
    )
    .unwrap();

    let server = Server::new(dir.path().to_path_buf());
    let mut session = init(&server);

    let (py_res, err) = call_tool(&server, &mut session, "find_symbol", json!({ "query": "request" }));
    assert!(!err, "{py_res}");
    for sym in py_res["symbols"].as_array().unwrap() {
        assert_ne!(sym["name"], "<module>", "{py_res}");
    }

    let (ts_res, err) = call_tool(&server, &mut session, "find_symbol", json!({ "query": "parse" }));
    assert!(!err, "{ts_res}");
    for sym in ts_res["symbols"].as_array().unwrap() {
        assert_ne!(sym["name"], "<anonymous>", "{ts_res}");
    }
}

#[test]
fn bug_b_classifies_and_excludes_non_source_files_by_default() {
    assert_eq!(classify_source_class("src/flask/urls.py"), SourceClass::Source);
    assert_eq!(classify_source_class("tests/test_urls.py"), SourceClass::Test);
    assert_eq!(classify_source_class("packages/bench/datetime.ts"), SourceClass::Bench);
    assert_eq!(classify_source_class("examples/hello.py"), SourceClass::Example);
    assert_eq!(classify_source_class("docs/README.md"), SourceClass::Docs);

    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src/flask")).unwrap();
    std::fs::create_dir_all(dir.path().join("tests")).unwrap();
    std::fs::write(
        dir.path().join("src/flask/urls.py"),
        "def parse_url(raw):\n    return raw.strip()\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("tests/test_urls.py"),
        "from src.flask.urls import parse_url\ndef test_parse_url():\n    assert parse_url('a') == 'a'\n",
    )
    .unwrap();

    let server = Server::new(dir.path().to_path_buf());
    let mut session = init(&server);
    let (ctx, err) = call_tool(
        &server,
        &mut session,
        "get_task_context",
        json!({ "task_description": "rename parse_url" }),
    );
    assert!(!err, "{ctx}");
    let entries = ctx["entries"].as_array().unwrap();
    assert!(!entries.is_empty(), "{ctx}");
    assert_eq!(entries[0]["file"], "src/flask/urls.py", "{ctx}");
    assert!(
        entries.iter().all(|e| e["file"] != "tests/test_urls.py"),
        "expected tests/ excluded by default: {ctx}"
    );
}

#[test]
fn bug_c_damps_generic_verbs_and_caps_stopword_only_matches() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src/flask")).unwrap();
    std::fs::create_dir_all(dir.path().join("tests")).unwrap();
    std::fs::write(
        dir.path().join("src/flask/wrappers.py"),
        "class Request:\n    def user(self):\n        return None\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("tests/test_config.py"),
        "def update_config():\n    return {}\n",
    )
    .unwrap();

    let mut cfg = TraceConfig::default();
    cfg.retrieval.include_non_source = true;
    cfg.save(dir.path()).unwrap();

    let server = Server::new(dir.path().to_path_buf());
    let mut session = init(&server);
    let (ctx, err) = call_tool(
        &server,
        &mut session,
        "get_task_context",
        json!({ "task_description": "update user" }),
    );
    assert!(!err, "{ctx}");
    let entries = ctx["entries"].as_array().unwrap();
    assert!(!entries.is_empty(), "{ctx}");
    assert_eq!(entries[0]["file"], "src/flask/wrappers.py", "{ctx}");
    assert!(
        entries[0]["symbol"].as_str().unwrap_or("").contains("user"),
        "expected Request.user ranked first: {ctx}"
    );
    if let Some(cfg_entry) = entries.iter().find(|e| e["symbol"] == "update_config") {
        assert!(
            cfg_entry["relevance_score"].as_f64().unwrap() <= 0.30,
            "stopword-only match must be capped at 0.30: {cfg_entry}"
        );
    }
}
