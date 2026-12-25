//! JSON-RPC 2.0 framing shared by every MCP transport.

use serde_json::{json, Value};

use super::error::McpError;

pub const VERSION: &str = "2.0";
pub const METHOD_NOT_FOUND: i64 = -32601;

pub fn request(id: u64, method: &str, params: Option<Value>) -> Value {
    let mut message = json!({ "jsonrpc": VERSION, "id": id, "method": method });
    if let Some(params) = params {
        message["params"] = params;
    }
    message
}

pub fn notification(method: &str, params: Option<Value>) -> Value {
    let mut message = json!({ "jsonrpc": VERSION, "method": method });
    if let Some(params) = params {
        message["params"] = params;
    }
    message
}

#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Response {
        id: Value,
        outcome: Result<Value, McpError>,
    },
    Request {
        id: Value,
        method: String,
    },
    Notification {
        method: String,
    },
}

impl Incoming {
    #[cfg(test)]
    pub fn response_for(&self, expected: u64) -> bool {
        matches!(self, Self::Response { id, .. } if id.as_u64() == Some(expected))
    }
}

/// Parses one frame, which may be a JSON-RPC batch array.
pub fn parse_frame(bytes: &[u8]) -> Result<Vec<Incoming>, McpError> {
    let value: Value =
        serde_json::from_slice(bytes).map_err(|error| McpError::Malformed(error.to_string()))?;
    match value {
        Value::Array(items) if items.is_empty() => Err(McpError::Malformed("empty batch".into())),
        Value::Array(items) => items.into_iter().map(parse_message).collect(),
        other => Ok(vec![parse_message(other)?]),
    }
}

pub fn parse_message(value: Value) -> Result<Incoming, McpError> {
    let Value::Object(mut object) = value else {
        return Err(McpError::Malformed("message is not an object".into()));
    };
    if object.get("jsonrpc").and_then(Value::as_str) != Some(VERSION) {
        return Err(McpError::Malformed("missing jsonrpc 2.0 marker".into()));
    }
    let method = object
        .get("method")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let id = object.remove("id");
    match (method, id) {
        (Some(method), Some(id)) if !id.is_null() => Ok(Incoming::Request { id, method }),
        (Some(method), _) => Ok(Incoming::Notification { method }),
        (None, Some(id)) => {
            if let Some(error) = object.remove("error") {
                let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error")
                    .to_owned();
                Ok(Incoming::Response {
                    id,
                    outcome: Err(McpError::Rpc { code, message }),
                })
            } else if let Some(result) = object.remove("result") {
                Ok(Incoming::Response {
                    id,
                    outcome: Ok(result),
                })
            } else {
                Err(McpError::Malformed(
                    "response has neither result nor error".into(),
                ))
            }
        }
        (None, None) => Err(McpError::Malformed("message has no method or id".into())),
    }
}

/// Reply to a server-initiated request. Sampling, roots and elicitation are
/// disabled initially, so everything except `ping` is refused.
pub fn reply_to_server_request(id: &Value, method: &str) -> Value {
    if method == "ping" {
        json!({ "jsonrpc": VERSION, "id": id, "result": {} })
    } else {
        json!({
            "jsonrpc": VERSION,
            "id": id,
            "error": { "code": METHOD_NOT_FOUND, "message": "Not supported by VoicePartner" }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_result_error_request_and_notification() {
        let frame = br#"[
            {"jsonrpc":"2.0","id":1,"result":{"ok":true}},
            {"jsonrpc":"2.0","id":2,"error":{"code":-32602,"message":"bad"}},
            {"jsonrpc":"2.0","id":"s1","method":"ping"},
            {"jsonrpc":"2.0","method":"notifications/progress","params":{}}
        ]"#;
        let messages = parse_frame(frame).expect("batch");
        assert!(messages[0].response_for(1));
        assert_eq!(
            messages[1],
            Incoming::Response {
                id: json!(2),
                outcome: Err(McpError::Rpc {
                    code: -32602,
                    message: "bad".into()
                })
            }
        );
        assert!(matches!(&messages[2], Incoming::Request { method, .. } if method == "ping"));
        assert!(matches!(&messages[3], Incoming::Notification { .. }));
    }

    #[test]
    fn rejects_non_jsonrpc_frames() {
        assert!(parse_frame(br#"{"id":1,"result":{}}"#).is_err());
        assert!(parse_frame(b"not json").is_err());
        assert!(parse_frame(b"[]").is_err());
    }

    #[test]
    fn string_ids_do_not_match_numeric_requests() {
        let messages = parse_frame(br#"{"jsonrpc":"2.0","id":"1","result":{}}"#).unwrap();
        assert!(!messages[0].response_for(1));
    }
}
