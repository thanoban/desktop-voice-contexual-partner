//! In-process transport for unit tests: a closure plays the server.

use futures_util::future::BoxFuture;
use futures_util::FutureExt;
use serde_json::Value;
use std::sync::{Arc, Mutex};

use super::{Transport, TransportResult};
use crate::mcp::error::McpError;

pub enum Reply {
    Result(Value),
    Error(i64, String),
    /// Never answer, so the caller's timeout fires.
    Hang,
    /// Simulate the connection dropping after the request was written.
    Drop,
    Fail(McpError),
}

type Handler = Box<dyn FnMut(&str, &Value) -> Reply + Send>;

pub struct MemoryTransport {
    handler: Handler,
    pub log: Arc<Mutex<Vec<Value>>>,
    pub shut_down: Arc<Mutex<bool>>,
}

impl MemoryTransport {
    pub fn new(handler: impl FnMut(&str, &Value) -> Reply + Send + 'static) -> Self {
        Self {
            handler: Box::new(handler),
            log: Arc::default(),
            shut_down: Arc::default(),
        }
    }
}

impl Transport for MemoryTransport {
    fn request(&mut self, message: Value, _id: u64) -> TransportResult<'_, Value> {
        self.log.lock().unwrap().push(message.clone());
        let method = message["method"].as_str().unwrap_or_default().to_owned();
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let reply = (self.handler)(&method, &params);
        async move {
            match reply {
                Reply::Result(value) => Ok(value),
                Reply::Error(code, message) => Err(McpError::Rpc { code, message }),
                Reply::Hang => futures_util::future::pending().await,
                Reply::Drop => Err(McpError::TransportClosed("peer dropped".into())),
                Reply::Fail(error) => Err(error),
            }
        }
        .boxed()
    }

    fn notify(&mut self, message: Value) -> TransportResult<'_, ()> {
        self.log.lock().unwrap().push(message);
        async { Ok(()) }.boxed()
    }

    fn shutdown(&mut self) -> BoxFuture<'_, ()> {
        *self.shut_down.lock().unwrap() = true;
        async {}.boxed()
    }
}
