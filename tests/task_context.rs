use serde_json::{json, Value};
use tempfile::TempDir;
use trace::mcp::{Server, Session};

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
    let raw = server
        .handle_message(session, &req.to_string())
        .expect("tool response");
    let resp: Value = serde_json::from_str(&raw).unwrap();
    let is_error = resp["result"]["isError"].as_bool().unwrap_or(false);
    let text = resp["result"]["content"][0]["text"].as_str().unwrap_or("");
    let body: Value = serde_json::from_str(text).unwrap_or(Value::String(text.to_string()));
    (body, is_error)
}

#[test]
fn get_task_context_replaces_discovery_chain_and_respects_budget() {
    let dir = TempDir::new().unwrap();
    let write = |rel: &str, content: &str| {
        let path = dir.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    };

    write(
        "src/tokens.rs",
        r#"
pub fn verify_token(token: &str) -> bool {
    let parsed = parse_claims(token);
    check_expiry(parsed)
}

pub fn parse_claims(token: &str) -> usize {
    token.len()
}

fn check_expiry(len: usize) -> bool {
    len > 4
}
"#,
    );
    write(
        "src/middleware/auth.rs",
        r#"
use crate::tokens::verify_token;

pub fn require_auth(header: &str) -> bool {
    verify_token(header)
}
"#,
    );
    write(
        "src/routes/orders.rs",
        r#"
use crate::middleware::auth::require_auth;

pub fn create_order(header: &str) -> bool {
    require_auth(header)
}
"#,
    );
    write(
        "src/utils/noise.rs",
        r#"
pub fn render_invoice() {}
pub fn format_currency() {}
pub fn encode_csv() {}
pub fn decode_base64() {}
pub fn generate_pdf() {}
"#,
    );
    write(
        ".architectural-rules.json",
        r#"{"rules":[{"id":"auth-boundary","target_path":"src/middleware/**","forbidden_symbols":["raw_query"],"severity":"error","message":"Keep DB queries out of middleware"}]}"#,
    );

    let server = Server::new(dir.path().to_path_buf());
    let mut session = init(&server);

    let (ctx, err) = call_tool(
        &server,
        &mut session,
        "get_task_context",
        json!({
            "task_description": "Update verify_token in src/tokens.rs to reject expired claims",
            "max_tokens": 2000
        }),
    );
    assert!(!err, "{ctx}");
    let entries = ctx["entries"].as_array().unwrap();
    assert!(!entries.is_empty());

    let expected_symbols = ["verify_token", "parse_claims", "check_expiry", "require_auth"];
    let returned_symbols: Vec<&str> = entries
        .iter()
        .filter_map(|e| e["symbol"].as_str())
        .collect();
    for sym in expected_symbols {
        assert!(
            returned_symbols.contains(&sym),
            "expected {sym} in {returned_symbols:?}"
        );
    }
    assert!(
        !returned_symbols.contains(&"render_invoice"),
        "unrelated noise leaked into context: {returned_symbols:?}"
    );
    assert!(ctx["suggested_next_tools"].as_array().unwrap().len() >= 2);
    assert!(entries
        .iter()
        .any(|e| e["rationale"]
            .as_str()
            .unwrap_or("")
            .contains("architectural rule")));
    // Edge-derived entries carry resolution_tier additively.
    let edge_entries: Vec<&Value> = entries
        .iter()
        .filter(|e| matches!(e["kind"].as_str(), Some("caller" | "callee" | "importer")))
        .collect();
    assert!(!edge_entries.is_empty());
    for e in edge_entries {
        assert_eq!(e["resolution_tier"], "tree_sitter", "{e}");
    }

    // Compare against concatenating individual discovery tool responses.
    let mut combined_bytes = 0usize;
    for (tool, args) in [
        ("find_symbol", json!({"query": "verify_token"})),
        ("find_callers", json!({"symbol": "verify_token"})),
        ("find_callees", json!({"symbol": "verify_token"})),
        ("find_importers", json!({"target": "src/tokens.rs"})),
        ("find_impact", json!({"target": "verify_token", "depth": 3})),
        ("get_symbol_outline", json!({"path": "src/tokens.rs"})),
        ("get_symbol_outline", json!({"path": "src/middleware/auth.rs"})),
    ] {
        let (resp, tool_err) = call_tool(&server, &mut session, tool, args);
        assert!(!tool_err, "{tool}: {resp}");
        combined_bytes += resp.to_string().len();
    }
    let ctx_bytes = ctx.to_string().len();
    assert!(
        ctx_bytes < combined_bytes,
        "expected get_task_context ({ctx_bytes} bytes) < combined individual tools ({combined_bytes} bytes)"
    );

    // Budget truncation shrinks output and flips truncated=true.
    let (tight, err) = call_tool(
        &server,
        &mut session,
        "get_task_context",
        json!({
            "task_description": "Update verify_token in src/tokens.rs to reject expired claims",
            "max_tokens": 120
        }),
    );
    assert!(!err, "{tight}");
    assert_eq!(tight["truncated"], true, "{tight}");
    assert!(tight.to_string().len() < ctx_bytes);

    // Prompt exists and explains usage.
    let prompt_req = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "prompts/get",
        "params": {
            "name": "explain_task_context",
            "arguments": { "task_description": "Update verify_token" }
        }
    });
    let prompt_raw = server
        .handle_message(&mut session, &prompt_req.to_string())
        .unwrap();
    let prompt_resp: Value = serde_json::from_str(&prompt_raw).unwrap();
    let prompt_text = prompt_resp["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap();
    assert!(prompt_text.contains("get_task_context"));
    assert!(prompt_text.contains("relevance_score"));
}

#[test]
fn get_task_context_is_deterministic_across_five_runs() {
    let dir = TempDir::new().unwrap();
    let write = |rel: &str, content: &str| {
        let path = dir.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    };
    write(
        "src/a.rs",
        "pub fn alpha() { beta(); }\npub fn beta() { gamma(); }\npub fn gamma() {}\n",
    );
    write("src/b.rs", "use crate::a::alpha;\npub fn entry() { alpha(); }\n");
    write("src/c.rs", "use crate::a::beta;\npub fn alt() { beta(); }\n");

    let server = Server::new(dir.path().to_path_buf());
    let mut session = init(&server);
    let (baseline, err) = call_tool(
        &server,
        &mut session,
        "get_task_context",
        json!({ "task_description": "Refactor beta and alpha call sites" }),
    );
    assert!(!err, "{baseline}");
    assert!(!baseline["entries"].as_array().unwrap().is_empty());

    for run in 1..5 {
        let (next, err) = call_tool(
            &server,
            &mut session,
            "get_task_context",
            json!({ "task_description": "Refactor beta and alpha call sites" }),
        );
        assert!(!err, "run {run}: {next}");
        assert_eq!(next["entries"], baseline["entries"], "entry order drifted on run {run}");
        assert_eq!(next, baseline, "payload drifted on run {run}");
    }
}

#[test]
fn get_task_context_works_without_git_directory() {
    let dir = TempDir::new().unwrap();
    assert!(!dir.path().join(".git").exists());
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/pricing.rs"),
        "pub fn compute_discount(amount: u64) -> u64 { amount / 10 }\npub fn apply_tax(v: u64) -> u64 { v }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/checkout.rs"),
        "use crate::pricing::compute_discount;\npub fn finalize(total: u64) -> u64 { total - compute_discount(total) }\n",
    )
    .unwrap();

    let server = Server::new(dir.path().to_path_buf());
    let mut session = init(&server);
    let (ctx, err) = call_tool(
        &server,
        &mut session,
        "get_task_context",
        json!({ "task_description": "Fix compute_discount rounding" }),
    );
    assert!(!err, "{ctx}");
    let entries = ctx["entries"].as_array().unwrap();
    assert!(!entries.is_empty());
    let syms: Vec<&str> = entries
        .iter()
        .filter_map(|e| e["symbol"].as_str())
        .collect();
    assert!(syms.contains(&"compute_discount"), "{syms:?}");
    assert!(syms.contains(&"finalize"), "{syms:?}");
    // Verify scores are valid finite numbers sorted descending (recency contributed 0).
    for pair in entries.windows(2) {
        let a = pair[0]["relevance_score"].as_f64().unwrap();
        let b = pair[1]["relevance_score"].as_f64().unwrap();
        assert!(a >= b, "entries not sorted by relevance_score: {a} < {b}");
    }
}
