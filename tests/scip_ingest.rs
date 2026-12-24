use protobuf::Message;
use scip::types::{Document, Index, Occurrence, SymbolRole};
use serde_json::{json, Value};
use tempfile::TempDir;
use trace::config::TraceConfig;
use trace::mcp::{Server, Session};
use trace::scip_ingest;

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
fn scip_ingestion_prefers_scip_resolved_over_ambiguous_tree_sitter_overload() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/formatters.ts"),
        "export class StringFormatter {\n  format(v: string): string { return v; }\n}\nexport class NumberFormatter {\n  format(v: number): string { return String(v); }\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/app.ts"),
        "import { StringFormatter, NumberFormatter } from './formatters';\nexport function render(fmt: StringFormatter | NumberFormatter) {\n  return fmt.format(42);\n}\n",
    )
    .unwrap();

    // Before SCIP: falls back to tree_sitter resolution tier.
    let server = Server::new(dir.path().to_path_buf());
    let mut session = init(&server);
    let (before, err) = call_tool(
        &server,
        &mut session,
        "find_callers",
        json!({ "symbol": "format" }),
    );
    assert!(!err, "{before}");
    assert_eq!(before["callers"][0]["resolution_tier"], "tree_sitter");

    // Build a real SCIP protobuf index resolving line 3 `fmt.format(42)` to NumberFormatter#format.
    let mut idx = Index::new();
    let mut doc_defs = Document::new();
    doc_defs.relative_path = "src/formatters.ts".into();
    doc_defs.language = "TypeScript".into();
    let mut def_num = Occurrence::new();
    def_num.range = vec![4, 2, 8];
    def_num.symbol = "scip-typescript npm app 1.0 `formatters.ts`/NumberFormatter#format().".into();
    def_num.symbol_roles = SymbolRole::Definition as i32;
    doc_defs.occurrences.push(def_num);
    idx.documents.push(doc_defs);

    let mut doc_app = Document::new();
    doc_app.relative_path = "src/app.ts".into();
    doc_app.language = "TypeScript".into();
    let mut def_render = Occurrence::new();
    def_render.range = vec![1, 16, 22];
    def_render.symbol = "scip-typescript npm app 1.0 `app.ts`/render().".into();
    def_render.symbol_roles = SymbolRole::Definition as i32;
    doc_app.occurrences.push(def_render);

    let mut call_occ = Occurrence::new();
    call_occ.range = vec![2, 13, 19]; // 1-based line 3
    call_occ.symbol = "scip-typescript npm app 1.0 `formatters.ts`/NumberFormatter#format().".into();
    call_occ.symbol_roles = 0;
    doc_app.occurrences.push(call_occ);
    idx.documents.push(doc_app);

    let scip_file = dir.path().join("index.scip");
    std::fs::write(&scip_file, idx.write_to_bytes().unwrap()).unwrap();

    // Enable [scip] and ingest.
    let mut cfg = TraceConfig::default();
    cfg.scip.enabled = true;
    cfg.save(dir.path()).unwrap();

    let report = scip_ingest::ingest_scip_file(dir.path(), &scip_file, "typescript").unwrap();
    assert_eq!(report.edges_ingested, 1);

    // Re-running ingest on the same .scip file must replace (not append) edges for that language.
    let report2 = scip_ingest::ingest_scip_file(dir.path(), &scip_file, "typescript").unwrap();
    assert_eq!(report2.edges_ingested, 1);
    let store = trace::store::TraceStore::open(&dir.path().join(".trace/trace.db")).unwrap();
    assert_eq!(store.load_scip_edges().unwrap().len(), 1);
    drop(store);

    // Rebuild server (simulates fresh daemon start loading persisted SCIP edges).
    let server2 = Server::new(dir.path().to_path_buf());
    let mut session2 = init(&server2);
    let (after, err) = call_tool(
        &server2,
        &mut session2,
        "find_callers",
        json!({ "symbol": "NumberFormatter.format" }),
    );
    assert!(!err, "{after}");
    let callers = after["callers"].as_array().unwrap();
    assert!(!callers.is_empty(), "{after}");
    assert_eq!(callers[0]["resolution_tier"], "scip_resolved");
    assert_eq!(callers[0]["via"], "NumberFormatter");
    assert_eq!(callers[0]["file"], "src/app.ts");
    assert_eq!(callers[0]["line"], 3);
}
