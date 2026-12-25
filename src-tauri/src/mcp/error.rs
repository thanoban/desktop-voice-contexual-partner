use std::fmt;

/// Transport and protocol failures. Messages are bounded and never contain
/// request headers, tokens, or raw upstream bodies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpError {
    /// The request was never handed to the server (spawn failure, refused
    /// connection, transport already closed before writing).
    NotSent(String),
    Timeout,
    Oversized {
        limit: usize,
    },
    Malformed(String),
    ProtocolMismatch {
        requested: String,
        server: String,
    },
    /// JSON-RPC error object returned by the server.
    Rpc {
        code: i64,
        message: String,
    },
    TransportClosed(String),
    Http {
        status: u16,
    },
    AuthenticationRequired,
    SessionExpired,
    Unsupported(String),
}

impl McpError {
    /// The server explicitly rejected the request or it never left this process.
    /// Everything else may have executed remotely and must be treated as unknown.
    pub fn is_confirmed_failure(&self) -> bool {
        match self {
            Self::NotSent(_)
            | Self::Rpc { .. }
            | Self::AuthenticationRequired
            | Self::SessionExpired
            | Self::Unsupported(_) => true,
            Self::Http { status } => (400..500).contains(status),
            _ => false,
        }
    }

    /// The connection can no longer be trusted to stay framed or alive.
    pub fn poisons_connection(&self) -> bool {
        matches!(
            self,
            Self::TransportClosed(_) | Self::Oversized { .. } | Self::SessionExpired
        )
    }
}

impl fmt::Display for McpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotSent(reason) => write!(f, "Request was not sent: {}", bounded(reason)),
            Self::Timeout => write!(f, "The MCP server did not respond in time"),
            Self::Oversized { limit } => {
                write!(f, "MCP message exceeded the {limit}-byte limit")
            }
            Self::Malformed(reason) => write!(f, "Malformed MCP message: {}", bounded(reason)),
            Self::ProtocolMismatch { requested, server } => write!(
                f,
                "MCP protocol version {} is not supported (requested {requested})",
                bounded(server)
            ),
            Self::Rpc { code, message } => {
                write!(f, "MCP server error {code}: {}", bounded(message))
            }
            Self::TransportClosed(reason) => {
                write!(f, "MCP connection closed: {}", bounded(reason))
            }
            Self::Http { status } => write!(f, "MCP endpoint returned HTTP {status}"),
            Self::AuthenticationRequired => write!(f, "MCP endpoint requires authentication"),
            Self::SessionExpired => write!(f, "MCP session expired; reconnect the server"),
            Self::Unsupported(reason) => write!(f, "Unsupported: {}", bounded(reason)),
        }
    }
}

impl std::error::Error for McpError {}

pub(crate) fn bounded(text: &str) -> String {
    const LIMIT: usize = 300;
    let mut out: String = text
        .chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .take(LIMIT)
        .collect();
    if text.chars().count() > LIMIT {
        out.push('…');
    }
    out
}
