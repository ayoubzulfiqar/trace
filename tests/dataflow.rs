use serde_json::{json, Value};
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

#[test]
fn fastapi_sqlalchemy_postgres_dataflow_tracks_column_impact_and_risk() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("migrations")).unwrap();
    std::fs::create_dir_all(dir.path().join("app")).unwrap();

    std::fs::write(
        dir.path().join("migrations/001_users.sql"),
        "CREATE TABLE users (\n  id INT PRIMARY KEY,\n  email TEXT NOT NULL\n);\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("app/models.py"),
        "class User(Base):\n    __tablename__ = \"users\"\n    id = Column(Integer, primary_key=True)\n    email = Column(String)\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("app/routes.py"),
        "@router.post(\"/users\")\ndef create_user(payload):\n    user = User(email=payload.email)\n    db.add(user)\n    return user\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("app/mailer.py"),
        "def send_welcome(user):\n    addr = user.email\n    return addr\n",
    )
    .unwrap();

    let mut cfg = TraceConfig::default();
    cfg.infra.enabled = true;
    cfg.risk.enabled = true;
    cfg.save(dir.path()).unwrap();

    let server = Server::new(dir.path().to_path_buf());
    let mut session = init(&server);

    let (impact, err) = call_tool(
        &server,
        &mut session,
        "get_column_impact",
        json!({ "column": "users.email" }),
    );
    assert!(!err, "{impact}");
    assert_eq!(impact["defined_in"], json!(["migrations/001_users.sql"]), "{impact}");
    assert_eq!(impact["model_fields"][0]["model"], "User", "{impact}");
    assert_eq!(impact["model_fields"][0]["field"], "email", "{impact}");
    assert!(
        impact["handlers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["symbol"] == "create_user"),
        "expected FastAPI handler: {impact}"
    );
    assert!(
        impact["readers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["symbol"] == "send_welcome"),
        "expected downstream reader: {impact}"
    );

    let (risk, err) = call_tool(
        &server,
        &mut session,
        "assess_change_risk",
        json!({ "symbol_or_file": "create_user" }),
    );
    assert!(!err, "{risk}");
    assert!(
        risk["recommendations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r.as_str().unwrap_or("").contains("users.email")),
        "expected column write fan-out recommendation: {risk}"
    );
}
