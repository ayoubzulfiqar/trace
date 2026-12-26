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

struct OverloadCase<'a> {
    lang: &'a str,
    scip_lang: &'a str,
    defs_file: &'a str,
    defs_src: &'a str,
    app_file: &'a str,
    app_src: &'a str,
    def_line_0based: i32,
    app_def_line_0based: i32,
    call_line_0based: i32,
    target_symbol_scip: &'a str,
    caller_symbol_scip: &'a str,
    query_symbol: &'a str,
    expected_via: &'a str,
}

fn assert_language_overload_scip_resolved(c: OverloadCase<'_>) {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join(c.defs_file).parent().unwrap()).unwrap();
    std::fs::create_dir_all(dir.path().join(c.app_file).parent().unwrap()).unwrap();
    std::fs::write(dir.path().join(c.defs_file), c.defs_src).unwrap();
    std::fs::write(dir.path().join(c.app_file), c.app_src).unwrap();

    let mut idx = Index::new();
    let mut doc_defs = Document::new();
    doc_defs.relative_path = c.defs_file.into();
    doc_defs.language = c.scip_lang.into();
    let mut def_occ = Occurrence::new();
    def_occ.range = vec![c.def_line_0based, 0, 6];
    def_occ.symbol = c.target_symbol_scip.into();
    def_occ.symbol_roles = SymbolRole::Definition as i32;
    doc_defs.occurrences.push(def_occ);
    idx.documents.push(doc_defs);

    let mut doc_app = Document::new();
    doc_app.relative_path = c.app_file.into();
    doc_app.language = c.scip_lang.into();
    let mut def_caller = Occurrence::new();
    def_caller.range = vec![c.app_def_line_0based, 0, 6];
    def_caller.symbol = c.caller_symbol_scip.into();
    def_caller.symbol_roles = SymbolRole::Definition as i32;
    doc_app.occurrences.push(def_caller);

    let mut call_occ = Occurrence::new();
    call_occ.range = vec![c.call_line_0based, 4, 10];
    call_occ.symbol = c.target_symbol_scip.into();
    call_occ.symbol_roles = 0;
    doc_app.occurrences.push(call_occ);
    idx.documents.push(doc_app);

    let scip_file = dir.path().join("index.scip");
    std::fs::write(&scip_file, idx.write_to_bytes().unwrap()).unwrap();

    let mut cfg = TraceConfig::default();
    cfg.scip.enabled = true;
    cfg.save(dir.path()).unwrap();

    let report = scip_ingest::ingest_scip_file(dir.path(), &scip_file, c.lang).unwrap();
    assert_eq!(report.edges_ingested, 1, "{}", c.lang);

    let status = scip_ingest::scip_status(dir.path());
    let row = status.iter().find(|r| r.language == c.lang).unwrap();
    assert_eq!(row.scip_edges, 1, "{}", c.lang);
    assert!(row.enabled, "{}", c.lang);

    let server = Server::new(dir.path().to_path_buf());
    let mut session = init(&server);
    let (after, err) = call_tool(
        &server,
        &mut session,
        "find_callers",
        json!({ "symbol": c.query_symbol }),
    );
    assert!(!err, "{}: {after}", c.lang);
    let callers = after["callers"].as_array().unwrap();
    assert!(!callers.is_empty(), "{}: {after}", c.lang);
    assert_eq!(callers[0]["resolution_tier"], "scip_resolved", "{}", c.lang);
    assert_eq!(callers[0]["via"], c.expected_via, "{}", c.lang);
    assert_eq!(callers[0]["file"], c.app_file, "{}", c.lang);
    assert_eq!(callers[0]["line"], c.call_line_0based + 1, "{}", c.lang);
}

#[test]
fn scip_expansion_resolves_java_go_rust_csharp_and_kotlin_overloads() {
    let cases = [
        OverloadCase {
            lang: "java",
            scip_lang: "Java",
            defs_file: "src/Formatters.java",
            defs_src: "class TextFmt {\n  String format(String s) { return s; }\n}\nclass NumFmt {\n  String format(int n) { return String.valueOf(n); }\n}\n",
            app_file: "src/App.java",
            app_src: "class App {\n  String run(NumFmt f) {\n    return f.format(42);\n  }\n}\n",
            def_line_0based: 4,
            app_def_line_0based: 1,
            call_line_0based: 2,
            target_symbol_scip: "scip-java maven app 1.0 `Formatters.java`/NumFmt#format(int).",
            caller_symbol_scip: "scip-java maven app 1.0 `App.java`/App#run().",
            query_symbol: "NumFmt.format",
            expected_via: "NumFmt",
        },
        OverloadCase {
            lang: "go",
            scip_lang: "Go",
            defs_file: "formatters.go",
            defs_src: "package app\ntype TextFmt struct{}\nfunc (t TextFmt) Format(s string) string { return s }\ntype NumFmt struct{}\nfunc (n NumFmt) Format(v int) string { return \"\" }\n",
            app_file: "main.go",
            app_src: "package app\nfunc Run(f NumFmt) string {\n\treturn f.Format(42)\n}\n",
            def_line_0based: 4,
            app_def_line_0based: 1,
            call_line_0based: 2,
            target_symbol_scip: "scip-go gomod app 1.0 `formatters.go`/NumFmt#Format().",
            caller_symbol_scip: "scip-go gomod app 1.0 `main.go`/Run().",
            query_symbol: "NumFmt.Format",
            expected_via: "NumFmt",
        },
        OverloadCase {
            lang: "rust",
            scip_lang: "Rust",
            defs_file: "src/formatters.rs",
            defs_src: "pub struct TextFmt;\nimpl TextFmt { pub fn format(&self, s: &str) -> String { s.into() } }\npub struct NumFmt;\nimpl NumFmt { pub fn format(&self, n: i32) -> String { n.to_string() } }\n",
            app_file: "src/app.rs",
            app_src: "use crate::formatters::NumFmt;\npub fn run(f: &NumFmt) -> String {\n    f.format(42)\n}\n",
            def_line_0based: 3,
            app_def_line_0based: 1,
            call_line_0based: 2,
            target_symbol_scip: "rust-analyzer cargo app 0.1.0 `src/formatters.rs`/NumFmt#format().",
            caller_symbol_scip: "rust-analyzer cargo app 0.1.0 `src/app.rs`/run().",
            query_symbol: "NumFmt.format",
            expected_via: "NumFmt",
        },
        OverloadCase {
            lang: "csharp",
            scip_lang: "CSharp",
            defs_file: "Formatters.cs",
            defs_src: "class TextFmt {\n  public string Format(string s) => s;\n}\nclass NumFmt {\n  public string Format(int n) => n.ToString();\n}\n",
            app_file: "App.cs",
            app_src: "class App {\n  public string Run(NumFmt f) {\n    return f.Format(42);\n  }\n}\n",
            def_line_0based: 4,
            app_def_line_0based: 1,
            call_line_0based: 2,
            target_symbol_scip: "scip-dotnet nuget app 1.0 `Formatters.cs`/NumFmt#Format().",
            caller_symbol_scip: "scip-dotnet nuget app 1.0 `App.cs`/App#Run().",
            query_symbol: "NumFmt.Format",
            expected_via: "NumFmt",
        },
        OverloadCase {
            lang: "kotlin",
            scip_lang: "Kotlin",
            defs_file: "src/Formatters.kt",
            defs_src: "class TextFmt {\n  fun format(s: String): String = s\n}\nclass NumFmt {\n  fun format(n: Int): String = n.toString()\n}\n",
            app_file: "src/App.kt",
            app_src: "fun run(f: NumFmt): String {\n  return f.format(42)\n}\n",
            def_line_0based: 4,
            app_def_line_0based: 0,
            call_line_0based: 1,
            target_symbol_scip: "scip-java maven app 1.0 `Formatters.kt`/NumFmt#format(Int).",
            caller_symbol_scip: "scip-java maven app 1.0 `App.kt`/run().",
            query_symbol: "NumFmt.format",
            expected_via: "NumFmt",
        },
    ];
    for case in cases {
        assert_language_overload_scip_resolved(case);
    }
}

#[test]
fn trace_bench_and_mcp_merge_scip_edges_identically() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/formatters.ts"),
        "export class StringFormatter {\n  format(v: string): string { return v; }\n}\nexport class NumberFormatter {\n  format(v: number): string { return String(v); }\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/app.ts"),
        "import { NumberFormatter } from './formatters';\nexport function render(fmt: NumberFormatter) {\n  return fmt.format(42);\n}\n",
    )
    .unwrap();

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
    call_occ.range = vec![2, 13, 19];
    call_occ.symbol = "scip-typescript npm app 1.0 `formatters.ts`/NumberFormatter#format().".into();
    call_occ.symbol_roles = 0;
    doc_app.occurrences.push(call_occ);
    idx.documents.push(doc_app);

    let scip_file = dir.path().join("index.scip");
    std::fs::write(&scip_file, idx.write_to_bytes().unwrap()).unwrap();

    let mut cfg = TraceConfig::default();
    cfg.scip.enabled = true;
    cfg.save(dir.path()).unwrap();
    scip_ingest::ingest_scip_file(dir.path(), &scip_file, "typescript").unwrap();

    let tasks_file = dir.path().join("tasks.json");
    std::fs::write(
        &tasks_file,
        serde_json::to_string_pretty(&json!([
            {
                "label": "update NumberFormatter.format",
                "task_description": "Update NumberFormatter.format in src/formatters.ts",
                "expected_symbols": ["format", "render"],
                "target_symbol": "NumberFormatter.format",
                "target_file": "src/formatters.ts"
            }
        ]))
        .unwrap(),
    )
    .unwrap();

    let bench = trace::dx::run_bench_with_tasks(Some(dir.path()), Some(&tasks_file)).unwrap();
    let server = Server::new(dir.path().to_path_buf());
    let mut session = init(&server);
    let (mcp_ctx, err) = call_tool(
        &server,
        &mut session,
        "get_task_context",
        json!({
            "task_description": "Update NumberFormatter.format in src/formatters.ts",
            "max_tokens": 2000
        }),
    );
    assert!(!err, "{mcp_ctx}");
    let mcp_scip_count = mcp_ctx["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["resolution_tier"] == "scip_resolved")
        .count();
    let mcp_tokens = trace::task_context::estimate_tokens(&serde_json::to_string(&mcp_ctx).unwrap());

    assert!(mcp_scip_count >= 1, "expected scip_resolved entry in MCP: {mcp_ctx}");
    assert_eq!(bench.recall_hits, bench.recall_total, "{bench:?}");
    assert_eq!(
        bench.rows[0].mcp_ctx_tokens, mcp_tokens,
        "trace bench and MCP get_task_context must produce identical SCIP-merged payloads"
    );
}
