pub mod http;
pub mod stdio;

#[cfg(test)]
pub mod memory;

use futures_util::future::BoxFuture;
use serde_json::Value;

use super::error::McpError;

pub type TransportResult<'a, T> = BoxFuture<'a, Result<T, McpError>>;

/// One framed MCP connection. Implementations own their I/O resources, enforce
/// `max_message_bytes`, answer server pings, and refuse other server requests.
pub trait Transport: Send {
    /// Sends a request and resolves with the matching response's `result`, or
    /// `McpError::Rpc` for a JSON-RPC error object.
    fn request(&mut self, message: Value, id: u64) -> TransportResult<'_, Value>;

    fn notify(&mut self, message: Value) -> TransportResult<'_, ()>;

    /// Called after `initialize` succeeds (HTTP sends it as a header).
    fn set_protocol_version(&mut self, _version: &str) {}

    /// Closes the connection and releases owned resources (kills/reaps a child).
    fn shutdown(&mut self) -> BoxFuture<'_, ()>;

    /// Bounded diagnostic text such as a stdio server's recent stderr.
    fn diagnostics(&self) -> Option<String> {
        None
    }
}
