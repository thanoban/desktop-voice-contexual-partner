//! Local permission boundary for integration tools. MCP standardises transport;
//! this module decides whether a call may run (D-006). Everything fails closed:
//! no grant, stale schema, unclassified effect or missing approval refuses.

pub mod approvals;
pub mod arguments;
pub mod grants;
pub mod ledger;

use std::path::Path;

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::domain::execution::RunState;
use crate::mcp::hash;
use crate::mcp::store::{self, ServerRecord, ToolRecord, TransportSpec};

/// Executor identity recorded in ledger ancestry; a request already carrying it
/// would be VoicePartner delegating to itself.
pub const EXECUTOR_ID: &str = "voicepartner";
pub const MAX_DELEGATION_DEPTH: usize = 3;

/// Ordered by consequence so `max` never lowers a classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectClass {
    Read,
    ReversibleWrite,
    ExternalSend,
    Irreversible,
}

impl EffectClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::ReversibleWrite => "reversible_write",
            Self::ExternalSend => "external_send",
            Self::Irreversible => "irreversible",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "read" => Some(Self::Read),
            "reversible_write" => Some(Self::ReversibleWrite),
            "external_send" => Some(Self::ExternalSend),
            "irreversible" => Some(Self::Irreversible),
            _ => None,
        }
    }

    /// Consequential effects need a one-use approval for every call, even with a grant.
    pub fn requires_fresh_approval(self) -> bool {
        matches!(self, Self::ExternalSend | Self::Irreversible)
    }
}

fn explicit_flag(annotations: Option<&Value>, key: &str) -> Option<bool> {
    annotations?.get(key)?.as_bool()
}

/// What the server suggests, using MCP's documented defaults (destructive and
/// open-world unless stated otherwise). Shown to the user; never trusted.
pub fn annotation_hint(annotations: Option<&Value>) -> Option<EffectClass> {
    annotations?;
    if explicit_flag(annotations, "readOnlyHint") == Some(true) {
        Some(EffectClass::Read)
    } else if explicit_flag(annotations, "destructiveHint").unwrap_or(true) {
        Some(EffectClass::Irreversible)
    } else if explicit_flag(annotations, "openWorldHint").unwrap_or(true) {
        Some(EffectClass::ExternalSend)
    } else {
        Some(EffectClass::ReversibleWrite)
    }
}

/// Annotations can only raise a classification, and only when stated explicitly.
/// `readOnlyHint` never lowers anything.
pub fn annotation_floor(annotations: Option<&Value>) -> Option<EffectClass> {
    let read_only = explicit_flag(annotations, "readOnlyHint") == Some(true);
    // Contradictory read-only + destructive claims stay irreversible.
    if explicit_flag(annotations, "destructiveHint") == Some(true) {
        Some(EffectClass::Irreversible)
    } else if !read_only && explicit_flag(annotations, "openWorldHint") == Some(true) {
        Some(EffectClass::ExternalSend)
    } else {
        None
    }
}

/// Unclassified tools are irreversible until the user reviews them.
pub fn effective_effect(user: Option<EffectClass>, annotations: Option<&Value>) -> EffectClass {
    let floor = annotation_floor(annotations);
    match user {
        None => EffectClass::Irreversible,
        Some(user) => floor.map_or(user, |floor| user.max(floor)),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Refusal {
    pub code: &'static str,
    pub message: String,
}

impl Refusal {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

fn db_refusal(error: rusqlite::Error) -> Refusal {
    tracing::warn!("policy database error: {error}");
    Refusal::new("storage_error", "Permission storage is unavailable")
}

pub fn check_ancestry(ancestry: &[String]) -> Result<(), Refusal> {
    if ancestry
        .iter()
        .any(|entry| entry.eq_ignore_ascii_case(EXECUTOR_ID))
    {
        return Err(Refusal::new(
            "recursive_delegation",
            "VoicePartner cannot delegate a request back to itself",
        ));
    }
    if ancestry.len() >= MAX_DELEGATION_DEPTH {
        return Err(Refusal::new(
            "delegation_depth_exceeded",
            format!("Delegation is limited to {MAX_DELEGATION_DEPTH} levels"),
        ));
    }
    Ok(())
}

/// A server that is VoicePartner itself (same executable, or announcing our
/// name) would let a tool call re-enter this app's own policy surface.
pub fn is_self_reference(server: &ServerRecord, own_executable: Option<&Path>) -> bool {
    if server
        .server_name
        .as_deref()
        .is_some_and(|name| name.trim().eq_ignore_ascii_case(EXECUTOR_ID))
    {
        return true;
    }
    match &server.transport {
        TransportSpec::Stdio { executable, .. } => is_own_executable(executable, own_executable),
        TransportSpec::Http { .. } => false,
    }
}

pub fn is_own_executable(executable: &str, own_executable: Option<&Path>) -> bool {
    let path = Path::new(executable.trim());
    if path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(|stem| stem.eq_ignore_ascii_case(EXECUTOR_ID))
    {
        return true;
    }
    match (own_executable, std::fs::canonicalize(path)) {
        (Some(own), Ok(candidate)) => std::fs::canonicalize(own).is_ok_and(|own| own == candidate),
        _ => false,
    }
}

pub struct ToolInvocation<'a> {
    pub connection_id: &'a str,
    pub tool_name: &'a str,
    pub project_id: &'a str,
    pub arguments: &'a Value,
    pub approval_id: Option<&'a str>,
    pub ancestry: &'a [String],
}

// Built once per call and immediately destructured, so variant size is irrelevant.
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum Authorization {
    /// A ledger entry exists in `queued`; the caller must mark it running before
    /// sending anything.
    Dispatch {
        run: ledger::LedgerEntry,
        tool: ToolRecord,
    },
    ApprovalRequired {
        approval: approvals::ApprovalView,
    },
}

struct Admitted {
    server: ServerRecord,
    tool: ToolRecord,
    grant: grants::Grant,
    arguments_hash: String,
}

fn admit(
    conn: &Connection,
    invocation: &ToolInvocation<'_>,
    own_executable: Option<&Path>,
    max_argument_bytes: usize,
    now: i64,
) -> Result<Admitted, Refusal> {
    check_ancestry(invocation.ancestry)?;
    let server = store::get_server(conn, invocation.connection_id)
        .map_err(db_refusal)?
        .ok_or_else(|| Refusal::new("unknown_server", "That integration is not configured"))?;
    if !server.connection.enabled {
        return Err(Refusal::new(
            "server_disabled",
            "That integration is disabled",
        ));
    }
    if is_self_reference(&server, own_executable) {
        return Err(Refusal::new(
            "recursive_delegation",
            "This server is VoicePartner itself and cannot be called",
        ));
    }
    let tool = store::get_tool(conn, invocation.connection_id, invocation.tool_name)
        .map_err(db_refusal)?
        .ok_or_else(|| Refusal::new("unknown_tool", "That tool has not been discovered"))?;
    if !tool.available {
        return Err(Refusal::new(
            "tool_unavailable",
            "The server no longer lists that tool",
        ));
    }
    arguments::validate(&tool.input_schema, invocation.arguments, max_argument_bytes)
        .map_err(|message| Refusal::new("invalid_arguments", message))?;
    let grant = grants::active_for(conn, &tool, invocation.project_id, now)
        .map_err(db_refusal)?
        .ok_or_else(|| {
            Refusal::new(
                "no_grant",
                "No active grant covers this tool in this workspace at its current schema and effect",
            )
        })?;
    Ok(Admitted {
        server,
        tool,
        grant,
        arguments_hash: hash::value_hash(invocation.arguments),
    })
}

pub fn operation_hash_for(tool: &ToolRecord, project_id: &str, arguments_hash: &str) -> String {
    approvals::operation_hash(
        &tool.connection_id,
        &tool.name,
        project_id,
        &tool.schema_hash,
        tool.effect,
        arguments_hash,
    )
}

/// Admits a call and writes its ledger entry before anything is dispatched.
pub fn authorize(
    conn: &Connection,
    invocation: &ToolInvocation<'_>,
    own_executable: Option<&Path>,
    max_argument_bytes: usize,
    now: i64,
) -> Result<Authorization, Refusal> {
    // Persist expiry outside the admission transaction, which a refusal rolls back.
    approvals::expire_stale(conn, now).map_err(db_refusal)?;
    let transaction = conn.unchecked_transaction().map_err(db_refusal)?;
    let admitted = admit(
        &transaction,
        invocation,
        own_executable,
        max_argument_bytes,
        now,
    )?;
    let Admitted {
        server,
        tool,
        grant,
        arguments_hash,
    } = admitted;

    let authorization = if tool.effect.requires_fresh_approval() {
        match invocation.approval_id {
            None => {
                let approval = create_approval(
                    &transaction,
                    &server,
                    &tool,
                    &grant,
                    invocation,
                    &arguments_hash,
                    now,
                )?;
                Authorization::ApprovalRequired { approval }
            }
            Some(approval_id) => {
                let expected = operation_hash_for(&tool, invocation.project_id, &arguments_hash);
                let run_id = approvals::consume(&transaction, approval_id, &expected, now)?;
                ledger::attach_grant(&transaction, &run_id, &grant.id, now).map_err(db_refusal)?;
                let run = ledger::get(&transaction, &run_id)
                    .map_err(db_refusal)?
                    .ok_or_else(|| Refusal::new("approval_invalid", "Approved run is missing"))?;
                Authorization::Dispatch { run, tool }
            }
        }
    } else {
        let run = ledger::create(
            &transaction,
            &ledger::NewRun {
                connection_id: &tool.connection_id,
                tool_name: &tool.name,
                project_id: invocation.project_id,
                arguments_hash: &arguments_hash,
                effect: tool.effect,
                grant_id: Some(&grant.id),
            },
            now,
        )
        .map_err(db_refusal)?;
        Authorization::Dispatch { run, tool }
    };
    transaction.commit().map_err(db_refusal)?;
    Ok(authorization)
}

/// Explicit review request for a consequential call; refuses for calls that
/// already run under their grant.
pub fn request_approval(
    conn: &Connection,
    invocation: &ToolInvocation<'_>,
    own_executable: Option<&Path>,
    max_argument_bytes: usize,
    now: i64,
) -> Result<approvals::ApprovalView, Refusal> {
    // Persist expiry outside the admission transaction, which a refusal rolls back.
    approvals::expire_stale(conn, now).map_err(db_refusal)?;
    let transaction = conn.unchecked_transaction().map_err(db_refusal)?;
    let admitted = admit(
        &transaction,
        invocation,
        own_executable,
        max_argument_bytes,
        now,
    )?;
    if !admitted.tool.effect.requires_fresh_approval() {
        return Err(Refusal::new(
            "approval_not_required",
            "This tool runs under its grant without a per-call approval",
        ));
    }
    let approval = create_approval(
        &transaction,
        &admitted.server,
        &admitted.tool,
        &admitted.grant,
        invocation,
        &admitted.arguments_hash,
        now,
    )?;
    transaction.commit().map_err(db_refusal)?;
    Ok(approval)
}

fn create_approval(
    conn: &Connection,
    server: &ServerRecord,
    tool: &ToolRecord,
    grant: &grants::Grant,
    invocation: &ToolInvocation<'_>,
    arguments_hash: &str,
    now: i64,
) -> Result<approvals::ApprovalView, Refusal> {
    let run = ledger::create(
        conn,
        &ledger::NewRun {
            connection_id: &tool.connection_id,
            tool_name: &tool.name,
            project_id: invocation.project_id,
            arguments_hash,
            effect: tool.effect,
            grant_id: Some(&grant.id),
        },
        now,
    )
    .map_err(db_refusal)?;
    ledger::transition(
        conn,
        &run.run.id,
        RunState::Queued,
        RunState::AwaitingApproval,
        None,
        now,
    )
    .map_err(|message| Refusal::new("storage_error", message))?;
    approvals::create(
        conn,
        server,
        tool,
        invocation.project_id,
        invocation.arguments,
        arguments_hash,
        &run.run.id,
        now,
    )
    .map_err(db_refusal)
}

#[cfg(test)]
pub(crate) mod tests;
