//! MCP Streamable HTTP: every client message is a POST; the server answers with
//! `application/json` or a `text/event-stream` that eventually carries the response.

use std::net::IpAddr;
use std::time::Duration;

use futures_util::future::BoxFuture;
use futures_util::FutureExt;
use reqwest::header::{ACCEPT, CONTENT_LENGTH, CONTENT_TYPE};
use reqwest::Url;
use serde_json::Value;

use super::{Transport, TransportResult};
use crate::mcp::error::McpError;
use crate::mcp::jsonrpc::{self, Incoming};

const SESSION_HEADER: &str = "Mcp-Session-Id";
const PROTOCOL_HEADER: &str = "MCP-Protocol-Version";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// An event stream may carry progress notifications before the response.
const STREAM_BUDGET_FACTOR: usize = 8;
const SENSITIVE_QUERY_KEYS: &[&str] = &[
    "token",
    "key",
    "secret",
    "auth",
    "password",
    "sig",
    "signature",
    "credential",
];

/// HTTPS only, except plain HTTP to loopback for local development. Embedded
/// credentials and secret-looking query parameters are refused: tokens belong
/// in the credential store and are sent as a bearer header.
pub fn validate_endpoint(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw.trim()).map_err(|_| "Enter a valid http(s) URL".to_string())?;
    match url.scheme() {
        "https" => {}
        "http" if is_loopback(&url) => {}
        "http" => return Err("Remote MCP endpoints must use https".into()),
        _ => return Err("MCP endpoints must use http(s)".into()),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Remove credentials from the URL and use a bearer token instead".into());
    }
    if url.fragment().is_some() {
        return Err("MCP endpoint URLs cannot contain a fragment".into());
    }
    if url.query_pairs().any(|(key, _)| {
        let key = key.to_ascii_lowercase();
        SENSITIVE_QUERY_KEYS
            .iter()
            .any(|needle| key.contains(needle))
    }) {
        return Err("Move secrets out of the URL query and use a bearer token instead".into());
    }
    if url.host_str().is_none() {
        return Err("MCP endpoint URL needs a host".into());
    }
    Ok(url)
}

pub fn is_loopback(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<IpAddr>()
            .map(|address| address.is_loopback())
            .unwrap_or(false)
}

/// Endpoint as shown to the user: no query string.
pub fn display_endpoint(url: &Url) -> String {
    let mut shown = url.clone();
    shown.set_query(None);
    shown.to_string()
}

pub struct HttpTransport {
    client: reqwest::Client,
    url: Url,
    bearer_token: Option<String>,
    session_id: Option<String>,
    protocol_version: Option<String>,
    max_message_bytes: usize,
}

impl HttpTransport {
    pub fn new(
        endpoint: &str,
        bearer_token: Option<String>,
        max_message_bytes: usize,
    ) -> Result<Self, McpError> {
        let url = validate_endpoint(endpoint).map_err(McpError::NotSent)?;
        let client = reqwest::Client::builder()
            // Never forward the bearer token to a redirect target.
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .map_err(|_| McpError::NotSent("could not build HTTP client".into()))?;
        Ok(Self {
            client,
            url,
            bearer_token: bearer_token.filter(|token| !token.trim().is_empty()),
            session_id: None,
            protocol_version: None,
            max_message_bytes,
        })
    }

    #[cfg(test)]
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    fn with_headers(&self, mut request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if let Some(session) = &self.session_id {
            request = request.header(SESSION_HEADER, session);
        }
        if let Some(version) = &self.protocol_version {
            request = request.header(PROTOCOL_HEADER, version);
        }
        if let Some(token) = &self.bearer_token {
            request = request.bearer_auth(token);
        }
        request
    }

    async fn send(&mut self, message: &Value) -> Result<reqwest::Response, McpError> {
        let body =
            serde_json::to_vec(message).map_err(|error| McpError::NotSent(error.to_string()))?;
        let request = self
            .client
            .post(self.url.clone())
            .header(ACCEPT, "application/json, text/event-stream")
            .header(CONTENT_TYPE, "application/json")
            .body(body);
        let response = self
            .with_headers(request)
            .send()
            .await
            .map_err(map_send_error)?;
        match response.status().as_u16() {
            200..=299 => {}
            401 | 403 => return Err(McpError::AuthenticationRequired),
            404 if self.session_id.is_some() => {
                self.session_id = None;
                return Err(McpError::SessionExpired);
            }
            status => return Err(McpError::Http { status }),
        }
        if self.session_id.is_none() {
            if let Some(session) = response
                .headers()
                .get(SESSION_HEADER)
                .and_then(|value| value.to_str().ok())
                .filter(|value| valid_session_id(value))
            {
                self.session_id = Some(session.to_owned());
            }
        }
        Ok(response)
    }

    async fn read_json(&mut self, response: reqwest::Response, id: u64) -> Result<Value, McpError> {
        let body = read_bounded(response, self.max_message_bytes).await?;
        let mut found = None;
        for incoming in jsonrpc::parse_frame(&body)? {
            match incoming {
                Incoming::Response {
                    id: response_id,
                    outcome,
                } if response_id.as_u64() == Some(id) => found = Some(outcome),
                Incoming::Request {
                    id: request_id,
                    method,
                } => self.reply(&request_id, &method).await,
                _ => {}
            }
        }
        found.unwrap_or_else(|| {
            Err(McpError::Malformed(
                "response body did not answer the request".into(),
            ))
        })
    }

    async fn read_event_stream(
        &mut self,
        mut response: reqwest::Response,
        id: u64,
    ) -> Result<Value, McpError> {
        let limit = self.max_message_bytes;
        let budget = limit.saturating_mul(STREAM_BUDGET_FACTOR);
        let mut buffer: Vec<u8> = Vec::new();
        let mut data: Vec<u8> = Vec::new();
        let mut total = 0usize;
        loop {
            while let Some(position) = buffer.iter().position(|byte| *byte == b'\n') {
                let mut line: Vec<u8> = buffer.drain(..=position).collect();
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                if line.is_empty() {
                    if !data.is_empty() {
                        let frame = std::mem::take(&mut data);
                        if let Some(outcome) = self.handle_event(&frame, id).await {
                            return outcome;
                        }
                    }
                    continue;
                }
                if line.starts_with(b":") {
                    continue;
                }
                let (field, value) = match line.iter().position(|byte| *byte == b':') {
                    Some(colon) => {
                        let value = &line[colon + 1..];
                        (&line[..colon], value.strip_prefix(b" ").unwrap_or(value))
                    }
                    None => (&line[..], &[][..]),
                };
                // `event`, `id` and `retry` fields are not needed for one POST stream.
                if field == b"data" {
                    if !data.is_empty() {
                        data.push(b'\n');
                    }
                    data.extend_from_slice(value);
                    if data.len() > limit {
                        return Err(McpError::Oversized { limit });
                    }
                }
            }
            if buffer.len() > limit {
                return Err(McpError::Oversized { limit });
            }
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    total += chunk.len();
                    if total > budget {
                        return Err(McpError::Oversized { limit: budget });
                    }
                    buffer.extend_from_slice(&chunk);
                }
                Ok(None) => {
                    if !data.is_empty() {
                        let frame = std::mem::take(&mut data);
                        if let Some(outcome) = self.handle_event(&frame, id).await {
                            return outcome;
                        }
                    }
                    return Err(McpError::TransportClosed(
                        "event stream ended before the response".into(),
                    ));
                }
                Err(error) if error.is_timeout() => return Err(McpError::Timeout),
                Err(_) => return Err(McpError::TransportClosed("event stream interrupted".into())),
            }
        }
    }

    async fn handle_event(&mut self, frame: &[u8], id: u64) -> Option<Result<Value, McpError>> {
        // Non-JSON-RPC events (keep-alives, priming events) are ignored.
        let messages = jsonrpc::parse_frame(frame).ok()?;
        let mut found = None;
        for incoming in messages {
            match incoming {
                Incoming::Response {
                    id: response_id,
                    outcome,
                } if response_id.as_u64() == Some(id) => found = Some(outcome),
                Incoming::Request {
                    id: request_id,
                    method,
                } => self.reply(&request_id, &method).await,
                _ => {}
            }
        }
        found
    }

    async fn reply(&mut self, request_id: &Value, method: &str) {
        let reply = jsonrpc::reply_to_server_request(request_id, method);
        let _ = self.send(&reply).await;
    }
}

impl Transport for HttpTransport {
    fn request(&mut self, message: Value, id: u64) -> TransportResult<'_, Value> {
        async move {
            let response = self.send(&message).await?;
            let content_type = response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_ascii_lowercase();
            if content_type.starts_with("text/event-stream") {
                self.read_event_stream(response, id).await
            } else if content_type.starts_with("application/json") {
                self.read_json(response, id).await
            } else {
                Err(McpError::Malformed(
                    "unexpected response content type".into(),
                ))
            }
        }
        .boxed()
    }

    fn notify(&mut self, message: Value) -> TransportResult<'_, ()> {
        async move {
            self.send(&message).await?;
            Ok(())
        }
        .boxed()
    }

    fn set_protocol_version(&mut self, version: &str) {
        self.protocol_version = Some(version.to_owned());
    }

    fn shutdown(&mut self) -> BoxFuture<'_, ()> {
        async move {
            if self.session_id.is_some() {
                let request = self.with_headers(self.client.delete(self.url.clone()));
                let _ = tokio::time::timeout(CLOSE_TIMEOUT, request.send()).await;
            }
            self.session_id = None;
        }
        .boxed()
    }
}

fn valid_session_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && value.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

fn map_send_error(error: reqwest::Error) -> McpError {
    if error.is_connect() || error.is_builder() {
        McpError::NotSent("could not connect to the MCP endpoint".into())
    } else if error.is_timeout() {
        McpError::Timeout
    } else {
        McpError::TransportClosed("HTTP request failed".into())
    }
}

async fn read_bounded(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>, McpError> {
    let declared = response
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok());
    if declared.is_some_and(|length| length > limit) {
        return Err(McpError::Oversized { limit });
    }
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if body.len() + chunk.len() > limit {
                    return Err(McpError::Oversized { limit });
                }
                body.extend_from_slice(&chunk);
            }
            Ok(None) => return Ok(body),
            Err(error) if error.is_timeout() => return Err(McpError::Timeout),
            Err(_) => {
                return Err(McpError::TransportClosed(
                    "response body interrupted".into(),
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_validation_is_fail_closed() {
        assert!(validate_endpoint("https://tools.example.com/mcp").is_ok());
        assert!(validate_endpoint("http://127.0.0.1:5678/mcp").is_ok());
        assert!(validate_endpoint("http://localhost/mcp").is_ok());
        assert!(validate_endpoint("http://[::1]:3000/mcp").is_ok());
        assert!(validate_endpoint("http://tools.example.com/mcp").is_err());
        assert!(validate_endpoint("https://user:pw@tools.example.com/mcp").is_err());
        assert!(validate_endpoint("https://tools.example.com/mcp?api_key=1").is_err());
        assert!(validate_endpoint("file:///C:/server").is_err());
    }

    #[test]
    fn display_endpoint_drops_query() {
        let url = validate_endpoint("https://tools.example.com/mcp?workspace=a").unwrap();
        assert_eq!(display_endpoint(&url), "https://tools.example.com/mcp");
    }
}
