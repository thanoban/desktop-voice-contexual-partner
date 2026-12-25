//! Transport and end-to-end tests against local fakes only: the Node stdio
//! fixture in `scripts/fixtures/` and an in-process HTTP listener on 127.0.0.1.
//! Passing these does not qualify any real MCP server.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::client::{McpClient, McpLimits};
use super::error::McpError;
use super::jsonrpc;
use super::registry::McpRegistry;
use super::store::{self, TransportSpec};
use super::transport::http::HttpTransport;
use super::transport::memory::{MemoryTransport, Reply as MemoryReply};
use super::transport::stdio::{StdioConfig, StdioTransport};
use super::transport::Transport;
use crate::commands::integrations::{self, InvokeOutcome, ToolCallInput};
use crate::domain::execution::RunState;
use crate::policy::tests::{test_db, SERVER};
use crate::policy::{approvals, grants, EffectClass};

fn fixture() -> String {
    concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../scripts/fixtures/fake-mcp-server.mjs"
    )
    .into()
}

fn node_config(extra: &[&str]) -> StdioConfig {
    let mut args = vec![fixture()];
    args.extend(extra.iter().map(|arg| arg.to_string()));
    StdioConfig {
        executable: "node".into(),
        args,
        cwd: None,
    }
}

fn limits() -> McpLimits {
    McpLimits {
        request_timeout: Duration::from_secs(10),
        call_timeout: Duration::from_secs(10),
        ..McpLimits::default()
    }
}

fn spawn(extra: &[&str], limits: &McpLimits) -> StdioTransport {
    StdioTransport::spawn(
        &node_config(extra),
        limits.max_message_bytes,
        limits.max_stderr_bytes,
    )
    .expect("the stdio tests need `node` on PATH")
}

async fn stdio_client(extra: &[&str], limits: McpLimits) -> McpClient {
    let transport = spawn(extra, &limits);
    McpClient::connect(Box::new(transport), limits)
        .await
        .expect("connect to fake server")
}

// ── stdio ────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn stdio_roundtrip_paginates_and_answers_server_requests() {
    let mut client = stdio_client(&["--stderr-flood"], limits()).await;
    assert_eq!(client.identity().protocol_version, "2025-06-18");
    assert_eq!(client.identity().name.as_deref(), Some("fake-mcp"));

    let tools = client.list_tools().await.expect("tools");
    let names: Vec<_> = tools.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(
        names,
        ["echo", "write_note", "send_message", "slow", "big", "crash"]
    );

    // The server pings us and sends a notification before answering.
    let result = client
        .call_tool("echo", &json!({ "message": "hello" }))
        .await
        .expect("echo");
    assert_eq!(result.summary, "hello");
    assert!(!result.is_error);

    if let Some(stderr) = client.diagnostics() {
        assert!(stderr.len() <= McpLimits::default().max_stderr_bytes);
    }
    client.shutdown().await;
}

#[tokio::test]
async fn stdio_protocol_mismatch_is_refused() {
    let transport = spawn(&["--protocol", "1999-01-01"], &limits());
    let error = McpClient::connect(Box::new(transport), limits())
        .await
        .err()
        .expect("mismatch");
    assert!(
        matches!(error, McpError::ProtocolMismatch { ref server, .. } if server == "1999-01-01")
    );
}

#[tokio::test]
async fn stdio_oversized_output_is_bounded_and_poisons_the_connection() {
    let mut client = stdio_client(&[], limits()).await;
    let error = client.call_tool("big", &json!({})).await.unwrap_err();
    assert_eq!(
        error,
        McpError::Oversized {
            limit: McpLimits::default().max_message_bytes
        }
    );
    assert!(!error.is_confirmed_failure());
    let next = client
        .call_tool("echo", &json!({ "message": "x" }))
        .await
        .unwrap_err();
    assert!(matches!(next, McpError::NotSent(_)));
    client.shutdown().await;
}

#[tokio::test]
async fn stdio_timeout_leaves_connection_usable() {
    let limits = McpLimits {
        call_timeout: Duration::from_millis(300),
        ..limits()
    };
    let mut client = stdio_client(&[], limits).await;
    assert_eq!(
        client.call_tool("slow", &json!({})).await.unwrap_err(),
        McpError::Timeout
    );
    let result = client
        .call_tool("echo", &json!({ "message": "after" }))
        .await
        .expect("connection still framed");
    assert_eq!(result.summary, "after");
    client.shutdown().await;
}

#[tokio::test]
async fn stdio_server_exit_mid_call_is_transport_loss() {
    let mut client = stdio_client(&[], limits()).await;
    let error = client.call_tool("crash", &json!({})).await.unwrap_err();
    assert!(matches!(error, McpError::TransportClosed(_)), "{error:?}");
    assert!(!error.is_confirmed_failure());
    assert!(error.poisons_connection());
}

#[tokio::test]
async fn stdio_child_is_reaped_on_shutdown_and_killed_on_drop() {
    let mut transport = spawn(&[], &limits());
    transport
        .request(
            jsonrpc::request(
                1,
                "initialize",
                Some(json!({ "protocolVersion": "2025-06-18" })),
            ),
            1,
        )
        .await
        .expect("initialize");
    transport.shutdown().await;
    assert!(transport.has_exited());

    let transport = spawn(&[], &limits());
    let pid = transport.pid().expect("pid");
    assert!(process_alive(pid));
    drop(transport);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while process_alive(pid) {
        assert!(
            std::time::Instant::now() < deadline,
            "child {pid} survived drop"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(windows)]
fn process_alive(pid: u32) -> bool {
    let output = std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
        .output()
        .expect("tasklist");
    String::from_utf8_lossy(&output.stdout).contains(&format!("\"{pid}\""))
}

#[cfg(not(windows))]
fn process_alive(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

// ── Streamable HTTP ──────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct Seen {
    method: String,
    headers: HashMap<String, String>,
    body: Value,
}

impl Seen {
    fn rpc_method(&self) -> &str {
        self.body["method"].as_str().unwrap_or_default()
    }
}

enum HttpReply {
    Json(u16, Vec<(&'static str, &'static str)>, String),
    /// Raw SSE event blocks, each followed by a blank line.
    Sse(Vec<String>),
    Status(u16),
}

type Handler = Arc<dyn Fn(&Seen) -> HttpReply + Send + Sync>;

async fn fake_http(
    handler: impl Fn(&Seen) -> HttpReply + Send + Sync + 'static,
) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let handler: Handler = Arc::new(handler);
    let log = Arc::clone(&seen);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let handler = Arc::clone(&handler);
            let log = Arc::clone(&log);
            tokio::spawn(async move {
                let Some(request) = read_request(&mut socket).await else {
                    return;
                };
                log.lock().unwrap().push(request.clone());
                let _ = write_reply(&mut socket, handler(&request)).await;
            });
        }
    });
    (url, seen)
}

async fn read_request(socket: &mut TcpStream) -> Option<Seen> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break position;
        }
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).to_string();
    let mut lines = head.split("\r\n");
    let method = lines.next()?.split(' ').next()?.to_string();
    let headers: HashMap<String, String> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(key, value)| (key.trim().to_ascii_lowercase(), value.trim().to_string()))
        .collect();
    let length: usize = headers
        .get("content-length")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let mut body = buffer[header_end + 4..].to_vec();
    while body.len() < length {
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    Some(Seen {
        method,
        headers,
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    })
}

async fn write_reply(socket: &mut TcpStream, reply: HttpReply) -> std::io::Result<()> {
    match reply {
        HttpReply::Json(status, headers, body) => {
            let extra: String = headers
                .iter()
                .map(|(key, value)| format!("{key}: {value}\r\n"))
                .collect();
            let head = format!(
                "HTTP/1.1 {status} Fake\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n",
                body.len()
            );
            socket.write_all(head.as_bytes()).await?;
            socket.write_all(body.as_bytes()).await?;
        }
        HttpReply::Sse(events) => {
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
                )
                .await?;
            for event in events {
                // Separate writes so the client sees events split across chunks.
                socket.write_all(event.as_bytes()).await?;
                socket.flush().await?;
                tokio::time::sleep(Duration::from_millis(10)).await;
                socket.write_all(b"\n\n").await?;
            }
        }
        HttpReply::Status(status) => {
            let head = format!(
                "HTTP/1.1 {status} Fake\r\nContent-Length: 0\r\nLocation: http://127.0.0.1:1/elsewhere\r\nConnection: close\r\n\r\n"
            );
            socket.write_all(head.as_bytes()).await?;
        }
    }
    socket.shutdown().await
}

fn rpc_result(id: &Value, result: Value) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string()
}

fn initialize_json(id: &Value) -> HttpReply {
    HttpReply::Json(
        200,
        vec![("Mcp-Session-Id", "sess-123")],
        rpc_result(
            id,
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "fake-http", "version": "1" }
            }),
        ),
    )
}

fn http_tool(name: &str) -> Value {
    json!({ "name": name, "inputSchema": { "type": "object" } })
}

#[tokio::test]
async fn http_handles_json_and_sse_responses_with_session() {
    let (url, seen) = fake_http(|request| {
        if request.method == "DELETE" {
            return HttpReply::Status(200);
        }
        let id = request.body["id"].clone();
        match request.rpc_method() {
            "initialize" => initialize_json(&id),
            "notifications/initialized" => HttpReply::Status(202),
            "tools/list" if request.body["params"]["cursor"].is_null() => HttpReply::Sse(vec![
                ": keep-alive comment".into(),
                "event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{}}".into(),
                format!(
                    "id: 1\ndata: {}",
                    rpc_result(&id, json!({ "tools": [http_tool("one")], "nextCursor": "c2" }))
                ),
            ]),
            "tools/list" => HttpReply::Json(
                200,
                vec![],
                rpc_result(&id, json!({ "tools": [http_tool("two")] })),
            ),
            "tools/call" => HttpReply::Sse(vec![
                "data: {\"jsonrpc\":\"2.0\",\"id\":\"srv-1\",\"method\":\"ping\"}".into(),
                // One JSON message split over two data lines.
                format!(
                    "data: {{\"jsonrpc\":\"2.0\",\"id\":{id},\ndata: \"result\":{{\"content\":[{{\"type\":\"text\",\"text\":\"pong\"}}]}}}}"
                ),
            ]),
            // Our reply to the server's ping.
            "" if request.body.get("result").is_some() => HttpReply::Status(202),
            _ => HttpReply::Status(400),
        }
    })
    .await;

    let transport = HttpTransport::new(&url, Some("test-token".into()), 1024 * 1024).unwrap();
    let mut client = McpClient::connect(Box::new(transport), limits())
        .await
        .expect("connect");
    assert_eq!(client.identity().protocol_version, "2025-03-26");
    let tools = client.list_tools().await.expect("tools");
    assert_eq!(tools.len(), 2);
    let result = client.call_tool("one", &json!({})).await.expect("call");
    assert_eq!(result.summary, "pong");
    client.shutdown().await;

    let seen = seen.lock().unwrap();
    let initialize = &seen[0];
    assert_eq!(initialize.rpc_method(), "initialize");
    assert!(!initialize.headers.contains_key("mcp-session-id"));
    assert!(initialize.headers["accept"].contains("text/event-stream"));
    for request in seen.iter().skip(1) {
        assert_eq!(request.headers["mcp-session-id"], "sess-123", "{request:?}");
        assert_eq!(request.headers["mcp-protocol-version"], "2025-03-26");
        assert_eq!(request.headers["authorization"], "Bearer test-token");
    }
    assert!(seen
        .iter()
        .any(|request| request.body["id"] == "srv-1" && request.body["result"] == json!({})));
    assert_eq!(seen.last().unwrap().method, "DELETE");
}

#[tokio::test]
async fn http_rejects_oversized_bodies_and_events() {
    let big = "y".repeat(4096);
    let (url, _) = fake_http(move |request| {
        let id = request.body["id"].clone();
        match request.rpc_method() {
            "initialize" => initialize_json(&id),
            "notifications/initialized" => HttpReply::Status(202),
            "tools/list" => HttpReply::Json(200, vec![], rpc_result(&id, json!({ "pad": big }))),
            _ => HttpReply::Sse(vec![format!(
                "data: {}",
                rpc_result(&id, json!({ "pad": "z".repeat(4096) }))
            )]),
        }
    })
    .await;
    let limits = McpLimits {
        max_message_bytes: 1024,
        ..limits()
    };
    let transport = HttpTransport::new(&url, None, limits.max_message_bytes).unwrap();
    let mut client = McpClient::connect(Box::new(transport), limits)
        .await
        .unwrap();
    assert_eq!(
        client.list_tools().await.unwrap_err(),
        McpError::Oversized { limit: 1024 }
    );
    assert_eq!(
        client.call_tool("t", &json!({})).await.unwrap_err(),
        McpError::Oversized { limit: 1024 }
    );
}

#[tokio::test]
async fn http_auth_failure_redirect_and_session_expiry() {
    let (url, _) = fake_http(|_| HttpReply::Status(401)).await;
    let transport = HttpTransport::new(&url, None, 1024).unwrap();
    assert_eq!(
        McpClient::connect(Box::new(transport), limits())
            .await
            .err(),
        Some(McpError::AuthenticationRequired)
    );

    // Redirects are not followed, so a token can never be forwarded.
    let (url, seen) = fake_http(|_| HttpReply::Status(307)).await;
    let transport = HttpTransport::new(&url, Some("secret".into()), 1024).unwrap();
    assert_eq!(
        McpClient::connect(Box::new(transport), limits())
            .await
            .err(),
        Some(McpError::Http { status: 307 })
    );
    assert_eq!(seen.lock().unwrap().len(), 1);

    let (url, _) = fake_http(|request| {
        let id = request.body["id"].clone();
        match request.rpc_method() {
            "initialize" => initialize_json(&id),
            "notifications/initialized" => HttpReply::Status(202),
            _ => HttpReply::Status(404),
        }
    })
    .await;
    let mut transport = HttpTransport::new(&url, None, 1024 * 1024).unwrap();
    transport
        .request(jsonrpc::request(1, "initialize", None), 1)
        .await
        .unwrap();
    assert_eq!(transport.session_id(), Some("sess-123"));
    let error = transport
        .request(jsonrpc::request(2, "tools/list", None), 2)
        .await
        .unwrap_err();
    assert_eq!(error, McpError::SessionExpired);
    assert_eq!(transport.session_id(), None);
}

// ── End to end through policy and ledger ─────────────────────────────────────

fn seed_stdio_server(conn: &rusqlite::Connection, extra: &[&str]) {
    let config = node_config(extra);
    store::insert_server(
        conn,
        SERVER,
        "Fake stdio",
        &TransportSpec::Stdio {
            executable: config.executable,
            args: config.args,
            cwd: None,
        },
        None,
        1,
    )
    .unwrap();
}

fn review_and_grant(db: &Mutex<rusqlite::Connection>, tool: &str, effect: EffectClass) {
    let conn = db.lock().unwrap();
    let record = store::get_tool(&conn, SERVER, tool).unwrap().unwrap();
    let record =
        store::set_user_effect(&conn, SERVER, tool, &record.schema_hash, Some(effect)).unwrap();
    grants::create(&conn, &record, "personal", None, crate::domain::now_ms()).unwrap();
}

fn call(tool: &str, arguments: Value, approval_id: Option<String>) -> ToolCallInput {
    ToolCallInput {
        server_id: SERVER.into(),
        tool_name: tool.into(),
        project_id: "personal".into(),
        arguments,
        approval_id,
    }
}

fn completed(outcome: InvokeOutcome) -> (crate::policy::ledger::LedgerEntry, Option<String>) {
    match outcome {
        InvokeOutcome::Completed { run, result } => (run, result.map(|result| result.summary)),
        other => panic!("expected completed run, got {other:?}"),
    }
}

#[tokio::test]
async fn stdio_end_to_end_through_policy_and_ledger() {
    let db = Mutex::new(test_db());
    seed_stdio_server(&db.lock().unwrap(), &[]);
    let registry = McpRegistry::new(limits());

    let report = integrations::connect_server(&db, &registry, SERVER)
        .await
        .expect("connect");
    assert_eq!(report.discovery.added.len(), 6);

    // Discovered but not granted: refused, nothing dispatched.
    let outcome = integrations::invoke_tool(
        &db,
        &registry,
        &call("echo", json!({ "message": "hi" }), None),
        &[],
    )
    .await
    .unwrap();
    assert!(matches!(outcome, InvokeOutcome::Refused { ref code, .. } if code == "no_grant"));

    review_and_grant(&db, "echo", EffectClass::Read);
    let (run, summary) = completed(
        integrations::invoke_tool(
            &db,
            &registry,
            &call("echo", json!({ "message": "hi" }), None),
            &[],
        )
        .await
        .unwrap(),
    );
    assert_eq!(run.run.state, RunState::Succeeded);
    assert_eq!(run.summary.as_deref(), Some("hi"));
    assert_eq!(summary.as_deref(), Some("hi"));

    // openWorldHint raises a user "read" review to external_send: approval required.
    review_and_grant(&db, "send_message", EffectClass::Read);
    let InvokeOutcome::ApprovalRequired { approval } = integrations::invoke_tool(
        &db,
        &registry,
        &call("send_message", json!({ "to": "a@example.com" }), None),
        &[],
    )
    .await
    .unwrap() else {
        panic!("external send must require approval");
    };
    assert_eq!(approval.effect, EffectClass::ExternalSend);
    approvals::approve(
        &db.lock().unwrap(),
        &approval.request.id,
        crate::domain::now_ms(),
    )
    .unwrap();
    let (run, _) = completed(
        integrations::invoke_tool(
            &db,
            &registry,
            &call(
                "send_message",
                json!({ "to": "a@example.com" }),
                Some(approval.request.id.clone()),
            ),
            &[],
        )
        .await
        .unwrap(),
    );
    assert_eq!(run.run.state, RunState::Succeeded);
    assert_eq!(run.run.id, approval.request.run_id);

    // The server dies mid-call: the outcome is unknown, never success or failure.
    review_and_grant(&db, "crash", EffectClass::Read);
    let (run, summary) = completed(
        integrations::invoke_tool(&db, &registry, &call("crash", json!({}), None), &[])
            .await
            .unwrap(),
    );
    assert_eq!(run.run.state, RunState::OutcomeUnknown);
    assert!(run.dispatched_at.is_some());
    assert!(summary.is_none());
    let servers = integrations::list_servers(&db, &registry).await.unwrap();
    assert!(!servers[0].connected, "poisoned connection is dropped");

    // Not connected: definitively not dispatched.
    let (run, _) = completed(
        integrations::invoke_tool(
            &db,
            &registry,
            &call("echo", json!({ "message": "x" }), None),
            &[],
        )
        .await
        .unwrap(),
    );
    assert_eq!(run.run.state, RunState::Failed);
    assert!(run.dispatched_at.is_none());

    // Reconnecting to a server whose tool description changed revokes its grant.
    let changed = spawn(&["--variant", "v2"], &limits());
    let report = integrations::connect_with_transport(&db, &registry, SERVER, Box::new(changed))
        .await
        .unwrap();
    assert_eq!(report.discovery.changed, vec!["echo".to_string()]);
    let outcome = integrations::invoke_tool(
        &db,
        &registry,
        &call("echo", json!({ "message": "hi" }), None),
        &[],
    )
    .await
    .unwrap();
    assert!(matches!(outcome, InvokeOutcome::Refused { ref code, .. } if code == "no_grant"));

    let entries = crate::policy::ledger::list(&db.lock().unwrap(), 50).unwrap();
    assert_eq!(entries.len(), 4);
    registry.shutdown_all().await;
}

#[tokio::test]
async fn transport_loss_after_dispatch_is_recorded_as_unknown() {
    let db = Mutex::new(test_db());
    seed_stdio_server(&db.lock().unwrap(), &[]);
    let registry = McpRegistry::new(limits());
    let transport = MemoryTransport::new(|method, _| match method {
        "initialize" => MemoryReply::Result(json!({
            "protocolVersion": "2025-06-18",
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "memory" }
        })),
        "tools/list" => MemoryReply::Result(json!({
            "tools": [{ "name": "lookup", "inputSchema": { "type": "object" } },
                      { "name": "refuse", "inputSchema": { "type": "object" } }]
        })),
        "tools/call" => MemoryReply::Drop,
        _ => MemoryReply::Fail(McpError::NotSent("unexpected".into())),
    });
    integrations::connect_with_transport(&db, &registry, SERVER, Box::new(transport))
        .await
        .unwrap();
    review_and_grant(&db, "lookup", EffectClass::Read);
    let (run, _) = completed(
        integrations::invoke_tool(&db, &registry, &call("lookup", json!({}), None), &[])
            .await
            .unwrap(),
    );
    assert_eq!(run.run.state, RunState::OutcomeUnknown);
    assert!(run.error.unwrap().contains("check before retrying"));
    let server = store::get_server(&db.lock().unwrap(), SERVER)
        .unwrap()
        .unwrap();
    assert_eq!(
        server.connection.health,
        crate::domain::integration::ConnectionHealth::Unavailable
    );
}
