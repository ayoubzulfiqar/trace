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
fn infra_tools_link_dockerfile_k8s_and_python_route_handler() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("handlers")).unwrap();
    std::fs::create_dir_all(dir.path().join("k8s")).unwrap();

    std::fs::write(
        dir.path().join("handlers/users.py"),
        "from fastapi import FastAPI\napp = FastAPI()\n@app.get('/users/{id}')\ndef get_user(id: str):\n    return {'id': id}\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("Dockerfile"),
        "FROM python:3.12-slim\nCOPY handlers/users.py /app/handlers/users.py\nEXPOSE 8000\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("k8s/users.yaml"),
        r#"apiVersion: apps/v1
kind: Deployment
metadata:
  name: users-api
  namespace: prod
spec:
  template:
    spec:
      containers:
        - name: api
          image: ghcr.io/acme/users:latest
---
apiVersion: v1
kind: Service
metadata:
  name: users-service
spec:
  selector:
    app: users-api
"#,
    )
    .unwrap();

    let mut cfg = TraceConfig::default();
    cfg.infra.enabled = true;
    cfg.save(dir.path()).unwrap();

    let server = Server::new(dir.path().to_path_buf());
    let mut session = init(&server);

    let (all, err) = call_tool(&server, &mut session, "list_infra", json!({}));
    assert!(!err, "{all}");
    assert!(!all["nodes"].as_array().unwrap().is_empty());

    let (impact, err) = call_tool(
        &server,
        &mut session,
        "get_infra_impact",
        json!({ "file": "handlers/users.py" }),
    );
    assert!(!err, "{impact}");
    let node_names: Vec<&str> = impact["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["name"].as_str())
        .collect();
    assert!(node_names.contains(&"users-api"), "nodes: {node_names:?}");
    assert!(node_names.contains(&"users-service"), "nodes: {node_names:?}");
    assert!(
        node_names.iter().any(|n| n.contains("/users/{id}")),
        "nodes: {node_names:?}"
    );

    let (ep, err) = call_tool(
        &server,
        &mut session,
        "find_service_endpoint",
        json!({ "path": "/users/{id}" }),
    );
    assert!(!err, "{ep}");
    assert_eq!(ep["endpoints"][0]["service"], "users-service", "{ep}");
    assert_eq!(ep["endpoints"][0]["file"], "handlers/users.py", "{ep}");
    assert!(ep["endpoints"][0]["line"].as_u64().unwrap() >= 1);
}
