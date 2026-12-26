use serde_json::{json, Value};
use tempfile::TempDir;
use trace::config::TraceConfig;
use trace::mcp::{Server, Session};
use trace::retrieval;
use trace::scan::scan_repo;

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
fn hybrid_retrieval_with_local_embeddings_finds_non_matching_wording() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/tokens.rs"),
        "/// Validates user login session bearer expiration.\npub fn verify_token(tok: &str) -> bool { !tok.is_empty() }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/export.rs"),
        "/// Builds printable spreadsheet reports.\npub fn export_csv() {}\n",
    )
    .unwrap();

    // Default (hybrid = false): retrieval_signals is omitted.
    let server_default = Server::new(dir.path().to_path_buf());
    let mut s_def = init(&server_default);
    let (def_ctx, err) = call_tool(
        &server_default,
        &mut s_def,
        "get_task_context",
        json!({ "task_description": "check verify_token" }),
    );
    assert!(!err, "{def_ctx}");
    assert!(def_ctx["entries"][0].get("retrieval_signals").is_none());

    // Enable hybrid + local embeddings + learned ranking.
    let mut cfg = TraceConfig::default();
    cfg.retrieval.hybrid = true;
    cfg.retrieval.embeddings = true;
    cfg.retrieval.learned_ranking = true;
    cfg.save(dir.path()).unwrap();

    let (graph, _) = scan_repo(dir.path());
    retrieval::reindex_bm25(dir.path(), &graph).unwrap();
    let (embedded, meta_path) = retrieval::build_embeddings(dir.path(), &graph).unwrap();
    assert_eq!(embedded, 2);
    assert!(std::path::Path::new(&meta_path).is_file());

    let server = Server::new(dir.path().to_path_buf());
    let mut session = init(&server);
    let (ctx, err) = call_tool(
        &server,
        &mut session,
        "get_task_context",
        json!({ "task_description": "authentication credentials issue" }),
    );
    assert!(!err, "{ctx}");
    let hit = ctx["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["symbol"] == "verify_token")
        .expect("verify_token should be returned via semantic/BM25 retrieval");
    assert!(
        hit["retrieval_signals"]["s"].as_f64().unwrap_or(0.0) > 0.0,
        "expected semantic signal `s` > 0: {hit}"
    );

    // Follow-up query records usefulness co-access.
    let _ = call_tool(&server, &mut session, "find_callers", json!({ "symbol": "verify_token" }));
    let boosts = retrieval::load_usefulness_boosts(dir.path());
    assert!(boosts.get("verify_token").copied().unwrap_or(0.0) > 0.0);

    // Default build must clearly reject `embeddings_backend = "neural"`.
    let mut neural_cfg = TraceConfig::default();
    neural_cfg.retrieval.embeddings_backend = "neural".into();
    neural_cfg.save(dir.path()).unwrap();
    if !cfg!(feature = "neural-embeddings") {
        let err = trace::retrieval::validate_embedding_backend(dir.path()).unwrap_err();
        assert!(err.contains("neural-embeddings"), "{err}");
    }
}

#[test]
#[cfg(feature = "neural-embeddings")]
fn neural_embeddings_backend_reports_bge_model() {
    let dir = TempDir::new().unwrap();
    let mut cfg = TraceConfig::default();
    cfg.retrieval.embeddings_backend = "neural".into();
    cfg.save(dir.path()).unwrap();
    assert_eq!(
        trace::retrieval::validate_embedding_backend(dir.path()).unwrap(),
        trace::retrieval::NEURAL_EMBEDDING_MODEL
    );
}
