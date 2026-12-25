//! Generic MCP client (S3.3): JSON-RPC framing, stdio and Streamable HTTP
//! transports, protocol negotiation, bounded discovery and the discovery cache.
//! Whether a call may run is decided by `crate::policy`, never here.

pub mod client;
pub mod credentials;
pub mod error;
pub mod hash;
pub mod jsonrpc;
pub mod registry;
pub mod store;
pub mod transport;

#[cfg(test)]
mod tests;
