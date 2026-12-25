//! MCP lifecycle over any transport: version negotiation, bounded paginated
//! discovery, and tool calls with deadlines.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};

use super::error::McpError;
use super::hash;
use super::jsonrpc;
use super::transport::Transport;

/// Newest first; `initialize` offers the first entry and accepts any listed one.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
const MAX_TOOL_NAME_CHARS: usize = 128;
const MAX_DESCRIPTION_CHARS: usize = 4000;
const MAX_SUMMARY_CHARS: usize = 4000;
const CANCEL_NOTICE_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone)]
pub struct McpLimits {
    pub request_timeout: Duration,
    pub call_timeout: Duration,
    pub max_message_bytes: usize,
    pub max_stderr_bytes: usize,
    pub max_pages: usize,
    pub max_tools: usize,
    pub max_argument_bytes: usize,
}

impl Default for McpLimits {
    fn default() -> Self {
        Self {
            request_timeout: Duration::from_secs(20),
            call_timeout: Duration::from_secs(60),
            max_message_bytes: 1024 * 1024,
            max_stderr_bytes: 8 * 1024,
            max_pages: 50,
            max_tools: 500,
            max_argument_bytes: 64 * 1024,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServerIdentity {
    pub protocol_version: String,
    pub name: Option<String>,
    pub version: Option<String>,
    pub offers_tools: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DiscoveredTool {
    pub name: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub input_schema: Value,
    pub output_schema: Option<Value>,
    pub annotations: Option<Value>,
    pub schema_hash: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolCallResult {
    /// The server's own `isError` flag: the call ran and reported failure.
    pub is_error: bool,
    pub summary: String,
    pub structured_content: Option<Value>,
}

pub struct McpClient {
    transport: Box<dyn Transport>,
    next_id: u64,
    limits: McpLimits,
    identity: ServerIdentity,
    tool_hashes: HashMap<String, String>,
}

impl McpClient {
    pub async fn connect(
        mut transport: Box<dyn Transport>,
        limits: McpLimits,
    ) -> Result<Self, McpError> {
        let params = json!({
            "protocolVersion": SUPPORTED_PROTOCOL_VERSIONS[0],
            // No sampling, roots or elicitation: server-initiated model use is disabled.
            "capabilities": {},
            "clientInfo": { "name": "VoicePartner", "version": env!("CARGO_PKG_VERSION") },
        });
        let message = jsonrpc::request(1, "initialize", Some(params));
        let result =
            match tokio::time::timeout(limits.request_timeout, transport.request(message, 1)).await
            {
                Ok(Ok(result)) => result,
                Ok(Err(error)) => {
                    transport.shutdown().await;
                    return Err(error);
                }
                Err(_) => {
                    transport.shutdown().await;
                    return Err(McpError::Timeout);
                }
            };
        let identity = match parse_initialize(&result) {
            Ok(identity) => identity,
            Err(error) => {
                transport.shutdown().await;
                return Err(error);
            }
        };
        transport.set_protocol_version(&identity.protocol_version);
        let initialized = jsonrpc::notification("notifications/initialized", None);
        if let Err(error) = transport.notify(initialized).await {
            transport.shutdown().await;
            return Err(error);
        }
        Ok(Self {
            transport,
            next_id: 2,
            limits,
            identity,
            tool_hashes: HashMap::new(),
        })
    }

    pub fn identity(&self) -> &ServerIdentity {
        &self.identity
    }

    pub fn diagnostics(&self) -> Option<String> {
        self.transport.diagnostics()
    }

    /// Hash recorded by this connection's latest discovery, if the tool was listed.
    pub fn live_schema_hash(&self, tool: &str) -> Option<&str> {
        self.tool_hashes.get(tool).map(String::as_str)
    }

    async fn rpc(
        &mut self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<Value, McpError> {
        let id = self.next_id;
        self.next_id += 1;
        let message = jsonrpc::request(id, method, params);
        match tokio::time::timeout(timeout, self.transport.request(message, id)).await {
            Ok(result) => result,
            Err(_) => {
                // Advisory only: the server may already have acted.
                let notice = jsonrpc::notification(
                    "notifications/cancelled",
                    Some(json!({ "requestId": id, "reason": "client timeout" })),
                );
                let _ = tokio::time::timeout(CANCEL_NOTICE_TIMEOUT, self.transport.notify(notice))
                    .await;
                Err(McpError::Timeout)
            }
        }
    }

    pub async fn list_tools(&mut self) -> Result<Vec<DiscoveredTool>, McpError> {
        if !self.identity.offers_tools {
            return Err(McpError::Unsupported("server does not offer tools".into()));
        }
        let mut tools = Vec::new();
        let mut names = HashSet::new();
        let mut seen_cursors = HashSet::new();
        let mut cursor: Option<String> = None;
        for _ in 0..self.limits.max_pages {
            let params = cursor.as_ref().map(|cursor| json!({ "cursor": cursor }));
            let result = self
                .rpc("tools/list", params, self.limits.request_timeout)
                .await?;
            let page = result
                .get("tools")
                .and_then(Value::as_array)
                .ok_or_else(|| McpError::Malformed("tools/list result has no tools".into()))?;
            for raw in page {
                let tool = parse_tool(raw)?;
                if !names.insert(tool.name.clone()) {
                    return Err(McpError::Malformed(format!(
                        "duplicate tool name {}",
                        tool.name
                    )));
                }
                tools.push(tool);
                if tools.len() > self.limits.max_tools {
                    return Err(McpError::Unsupported(format!(
                        "server lists more than {} tools",
                        self.limits.max_tools
                    )));
                }
            }
            match result.get("nextCursor") {
                None | Some(Value::Null) => {
                    self.tool_hashes = tools
                        .iter()
                        .map(|tool| (tool.name.clone(), tool.schema_hash.clone()))
                        .collect();
                    return Ok(tools);
                }
                Some(Value::String(next)) => {
                    if !seen_cursors.insert(next.clone()) {
                        return Err(McpError::Malformed("pagination cursor repeated".into()));
                    }
                    cursor = Some(next.clone());
                }
                Some(_) => return Err(McpError::Malformed("nextCursor is not a string".into())),
            }
        }
        Err(McpError::Unsupported(format!(
            "tool discovery exceeded {} pages",
            self.limits.max_pages
        )))
    }

    pub async fn call_tool(
        &mut self,
        name: &str,
        arguments: &Value,
    ) -> Result<ToolCallResult, McpError> {
        let params = json!({ "name": name, "arguments": arguments });
        let result = self
            .rpc("tools/call", Some(params), self.limits.call_timeout)
            .await?;
        parse_call_result(&result)
    }

    pub async fn shutdown(&mut self) {
        self.transport.shutdown().await;
    }
}

fn parse_initialize(result: &Value) -> Result<ServerIdentity, McpError> {
    let version = result
        .get("protocolVersion")
        .and_then(Value::as_str)
        .ok_or_else(|| McpError::Malformed("initialize result has no protocolVersion".into()))?;
    if !SUPPORTED_PROTOCOL_VERSIONS.contains(&version) {
        return Err(McpError::ProtocolMismatch {
            requested: SUPPORTED_PROTOCOL_VERSIONS[0].into(),
            server: version.into(),
        });
    }
    let info = result.get("serverInfo");
    let text = |key: &str| {
        info.and_then(|info| info.get(key))
            .and_then(Value::as_str)
            .map(super::error::bounded)
    };
    Ok(ServerIdentity {
        protocol_version: version.into(),
        name: text("name"),
        version: text("version"),
        offers_tools: result
            .get("capabilities")
            .and_then(|capabilities| capabilities.get("tools"))
            .is_some_and(|tools| !tools.is_null()),
    })
}

fn parse_tool(raw: &Value) -> Result<DiscoveredTool, McpError> {
    let name = raw
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| McpError::Malformed("tool has no name".into()))?;
    if name.is_empty()
        || name.chars().count() > MAX_TOOL_NAME_CHARS
        || name.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(McpError::Malformed(
            "tool name is empty, too long, or has spaces".into(),
        ));
    }
    let input_schema = raw
        .get("inputSchema")
        .filter(|schema| schema.is_object())
        .cloned()
        .ok_or_else(|| McpError::Malformed(format!("tool {name} has no inputSchema object")))?;
    let text = |key: &str, limit: usize| {
        raw.get(key)
            .and_then(Value::as_str)
            .map(|value| value.chars().take(limit).collect::<String>())
    };
    let title = text("title", MAX_TOOL_NAME_CHARS);
    let description = text("description", MAX_DESCRIPTION_CHARS);
    let output_schema = raw.get("outputSchema").filter(|v| v.is_object()).cloned();
    let annotations = raw.get("annotations").filter(|v| v.is_object()).cloned();
    let schema_hash = hash::tool_schema_hash(
        name,
        title.as_deref(),
        description.as_deref(),
        &input_schema,
        output_schema.as_ref(),
        annotations.as_ref(),
    );
    Ok(DiscoveredTool {
        name: name.into(),
        title,
        description,
        input_schema,
        output_schema,
        annotations,
        schema_hash,
    })
}

fn parse_call_result(result: &Value) -> Result<ToolCallResult, McpError> {
    let content = result
        .get("content")
        .and_then(Value::as_array)
        .ok_or_else(|| McpError::Malformed("tools/call result has no content".into()))?;
    let mut summary = String::new();
    for item in content {
        let part = match item.get("type").and_then(Value::as_str) {
            Some("text") => item
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            Some(kind) => format!("[{kind} content]"),
            None => "[unknown content]".into(),
        };
        if !summary.is_empty() {
            summary.push('\n');
        }
        summary.push_str(&part);
        if summary.chars().count() > MAX_SUMMARY_CHARS {
            break;
        }
    }
    if summary.chars().count() > MAX_SUMMARY_CHARS {
        summary = summary.chars().take(MAX_SUMMARY_CHARS).collect();
        summary.push('…');
    }
    Ok(ToolCallResult {
        is_error: result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        summary,
        structured_content: result.get("structuredContent").cloned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::transport::memory::{MemoryTransport, Reply};

    fn initialize_reply(version: &str) -> Reply {
        Reply::Result(json!({
            "protocolVersion": version,
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "fake", "version": "1.0" }
        }))
    }

    fn tool(name: &str, description: &str) -> Value {
        json!({ "name": name, "description": description, "inputSchema": { "type": "object" } })
    }

    fn fast_limits() -> McpLimits {
        McpLimits {
            request_timeout: Duration::from_millis(200),
            call_timeout: Duration::from_millis(200),
            ..McpLimits::default()
        }
    }

    #[tokio::test]
    async fn negotiates_older_supported_version_and_sends_initialized() {
        let transport = MemoryTransport::new(|method, _| match method {
            "initialize" => initialize_reply("2025-03-26"),
            _ => Reply::Error(-32601, "nope".into()),
        });
        let log = transport.log.clone();
        let client = McpClient::connect(Box::new(transport), fast_limits())
            .await
            .expect("connect");
        assert_eq!(client.identity().protocol_version, "2025-03-26");
        let log = log.lock().unwrap();
        assert_eq!(log[0]["params"]["protocolVersion"], "2025-06-18");
        assert_eq!(log[1]["method"], "notifications/initialized");
        assert!(log[1].get("id").is_none());
    }

    #[tokio::test]
    async fn protocol_mismatch_refuses_and_closes() {
        let transport = MemoryTransport::new(|_, _| initialize_reply("1999-01-01"));
        let closed = transport.shut_down.clone();
        let error = McpClient::connect(Box::new(transport), fast_limits())
            .await
            .err()
            .expect("mismatch");
        assert!(
            matches!(error, McpError::ProtocolMismatch { ref server, .. } if server == "1999-01-01")
        );
        assert!(*closed.lock().unwrap());
    }

    #[tokio::test]
    async fn discovery_follows_cursors_and_hashes_each_tool() {
        let transport = MemoryTransport::new(|method, params| match method {
            "initialize" => initialize_reply("2025-06-18"),
            "tools/list" => match params.get("cursor").and_then(Value::as_str) {
                None => Reply::Result(json!({ "tools": [tool("a", "first")], "nextCursor": "p2" })),
                Some("p2") => {
                    Reply::Result(json!({ "tools": [tool("b", "second")], "nextCursor": "p3" }))
                }
                Some("p3") => Reply::Result(json!({ "tools": [tool("c", "third")] })),
                Some(_) => Reply::Error(-32602, "bad cursor".into()),
            },
            _ => Reply::Hang,
        });
        let mut client = McpClient::connect(Box::new(transport), fast_limits())
            .await
            .unwrap();
        let tools = client.list_tools().await.expect("tools");
        let names: Vec<_> = tools.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(names, ["a", "b", "c"]);
        assert_eq!(
            client.live_schema_hash("b"),
            Some(tools[1].schema_hash.as_str())
        );
        assert_ne!(tools[0].schema_hash, tools[1].schema_hash);
    }

    #[tokio::test]
    async fn discovery_rejects_cursor_loops_and_page_floods() {
        let transport = MemoryTransport::new(|method, _| match method {
            "initialize" => initialize_reply("2025-06-18"),
            _ => Reply::Result(json!({ "tools": [], "nextCursor": "same" })),
        });
        let mut client = McpClient::connect(Box::new(transport), fast_limits())
            .await
            .unwrap();
        assert!(matches!(
            client.list_tools().await,
            Err(McpError::Malformed(_))
        ));

        let mut page = 0;
        let transport = MemoryTransport::new(move |method, _| match method {
            "initialize" => initialize_reply("2025-06-18"),
            _ => {
                page += 1;
                Reply::Result(json!({ "tools": [], "nextCursor": format!("p{page}") }))
            }
        });
        let limits = McpLimits {
            max_pages: 3,
            ..fast_limits()
        };
        let mut client = McpClient::connect(Box::new(transport), limits)
            .await
            .unwrap();
        assert!(matches!(
            client.list_tools().await,
            Err(McpError::Unsupported(_))
        ));
    }

    #[tokio::test]
    async fn call_timeout_is_reported_and_cancellation_is_advised() {
        let transport = MemoryTransport::new(|method, _| match method {
            "initialize" => initialize_reply("2025-06-18"),
            _ => Reply::Hang,
        });
        let log = transport.log.clone();
        let mut client = McpClient::connect(Box::new(transport), fast_limits())
            .await
            .unwrap();
        let error = client.call_tool("slow", &json!({})).await.unwrap_err();
        assert_eq!(error, McpError::Timeout);
        assert!(!error.is_confirmed_failure());
        let log = log.lock().unwrap();
        assert_eq!(log.last().unwrap()["method"], "notifications/cancelled");
    }

    #[test]
    fn call_result_summary_is_bounded_and_flags_errors() {
        let long = "x".repeat(MAX_SUMMARY_CHARS * 2);
        let result = parse_call_result(&json!({
            "content": [{ "type": "text", "text": long }, { "type": "image", "data": "" }],
            "isError": true
        }))
        .unwrap();
        assert!(result.is_error);
        assert!(result.summary.chars().count() <= MAX_SUMMARY_CHARS + 1);
    }
}
