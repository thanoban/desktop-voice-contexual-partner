//! One-use approvals bound to the exact connection, tool, schema, effect,
//! project and normalised argument hash. Any difference invalidates them.

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::Serialize;
use serde_json::Value;

use super::{ledger, EffectClass, Refusal};
use crate::domain::execution::{ApprovalDecision, ApprovalRequest, RunState};
use crate::mcp::hash;
use crate::mcp::store::{ServerRecord, ToolRecord};

pub const DEFAULT_APPROVAL_TTL_MS: i64 = 10 * 60 * 1000;
const MAX_PREVIEW_CHARS: usize = 2000;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ApprovalView {
    #[serde(flatten)]
    pub request: ApprovalRequest,
    pub connection_id: String,
    pub tool_name: String,
    pub project_id: String,
    pub effect: EffectClass,
    pub arguments_hash: String,
    /// `pending`, `approved`, `denied`, `expired` or `consumed`.
    pub state: String,
    pub created_at: i64,
    pub decided_at: Option<i64>,
    pub consumed_at: Option<i64>,
}

pub fn operation_hash(
    connection_id: &str,
    tool_name: &str,
    project_id: &str,
    schema_hash: &str,
    effect: EffectClass,
    arguments_hash: &str,
) -> String {
    hash::value_hash(&serde_json::json!({
        "connection_id": connection_id,
        "tool_name": tool_name,
        "project_id": project_id,
        "schema_hash": schema_hash,
        "effect": effect.as_str(),
        "arguments_hash": arguments_hash,
    }))
}

const COLUMNS: &str = "id, run_id, connection_id, tool_name, project_id, effect, arguments_hash, \
     operation_hash, target, change_preview, data_destination, decision, created_at, expires_at, \
     decided_at, consumed_at";

fn from_row(row: &Row<'_>) -> rusqlite::Result<ApprovalView> {
    let effect: String = row.get(5)?;
    let state: String = row.get(11)?;
    let decision = match state.as_str() {
        "pending" => ApprovalDecision::Pending,
        "approved" | "consumed" => ApprovalDecision::Approved,
        "denied" => ApprovalDecision::Denied,
        _ => ApprovalDecision::Expired,
    };
    let tool_name: String = row.get(3)?;
    let destination: String = row.get(10)?;
    Ok(ApprovalView {
        request: ApprovalRequest {
            id: row.get(0)?,
            run_id: row.get(1)?,
            operation_hash: row.get(7)?,
            target: row.get(8)?,
            action: tool_name.clone(),
            change_preview: row.get(9)?,
            data_destinations: vec![destination],
            expires_at: row.get(13)?,
            downstream_approval_ref: None,
            decision,
        },
        connection_id: row.get(2)?,
        tool_name,
        project_id: row.get(4)?,
        effect: EffectClass::parse(&effect).unwrap_or(EffectClass::Irreversible),
        arguments_hash: row.get(6)?,
        state,
        created_at: row.get(12)?,
        decided_at: row.get(14)?,
        consumed_at: row.get(15)?,
    })
}

fn preview(arguments: &Value) -> String {
    let text = serde_json::to_string_pretty(arguments).unwrap_or_default();
    if text.chars().count() <= MAX_PREVIEW_CHARS {
        return text;
    }
    let mut short: String = text.chars().take(MAX_PREVIEW_CHARS).collect();
    short.push_str("\n… (truncated; the full arguments are bound by hash)");
    short
}

#[allow(clippy::too_many_arguments)]
pub fn create(
    conn: &Connection,
    server: &ServerRecord,
    tool: &ToolRecord,
    project_id: &str,
    arguments: &Value,
    arguments_hash: &str,
    run_id: &str,
    now: i64,
) -> rusqlite::Result<ApprovalView> {
    let id = uuid::Uuid::new_v4().to_string();
    let operation = operation_hash(
        &tool.connection_id,
        &tool.name,
        project_id,
        &tool.schema_hash,
        tool.effect,
        arguments_hash,
    );
    let target = format!("{} / {}", server.connection.display_name, tool.name);
    conn.execute(
        &format!(
            "INSERT INTO approval_requests ({COLUMNS}) VALUES \
             (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'pending', ?12, ?13, NULL, NULL)"
        ),
        params![
            id,
            run_id,
            tool.connection_id,
            tool.name,
            project_id,
            tool.effect.as_str(),
            arguments_hash,
            operation,
            target,
            preview(arguments),
            server.transport.destination(),
            now,
            now + DEFAULT_APPROVAL_TTL_MS
        ],
    )?;
    ledger::attach_approval(conn, run_id, &id, None)?;
    get(conn, &id).map(|approval| approval.expect("inserted approval"))
}

pub fn get(conn: &Connection, id: &str) -> rusqlite::Result<Option<ApprovalView>> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM approval_requests WHERE id = ?1"),
        params![id],
        from_row,
    )
    .optional()
}

pub fn list(conn: &Connection, pending_only: bool) -> rusqlite::Result<Vec<ApprovalView>> {
    let mut statement = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM approval_requests \
         WHERE (?1 = 0 OR decision IN ('pending', 'approved')) \
         ORDER BY created_at DESC LIMIT 100"
    ))?;
    let rows = statement.query_map(params![pending_only as i64], from_row)?;
    rows.collect()
}

fn close_run(conn: &Connection, run_id: &str, reason: &str, now: i64) {
    for from in [RunState::AwaitingApproval, RunState::Queued] {
        if ledger::transition(conn, run_id, from, RunState::Cancelled, Some(reason), now).is_ok() {
            return;
        }
    }
}

/// Undecided or unused approvals past expiry become `expired`; their runs are cancelled.
pub fn expire_stale(conn: &Connection, now: i64) -> rusqlite::Result<usize> {
    let stale: Vec<(String, String)> = {
        let mut statement = conn.prepare(
            "SELECT id, run_id FROM approval_requests \
             WHERE decision IN ('pending', 'approved') AND expires_at <= ?1",
        )?;
        let rows = statement.query_map(params![now], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    if stale.is_empty() {
        return Ok(0);
    }
    // Own transaction when called standalone; join the caller's otherwise.
    let transaction = if conn.is_autocommit() {
        Some(conn.unchecked_transaction()?)
    } else {
        None
    };
    for (id, run_id) in &stale {
        conn.execute(
            "UPDATE approval_requests SET decision = 'expired', decided_at = ?2 WHERE id = ?1",
            params![id, now],
        )?;
        close_run(conn, run_id, "Approval expired", now);
    }
    if let Some(transaction) = transaction {
        transaction.commit()?;
    }
    Ok(stale.len())
}

pub fn invalidate_tool(
    conn: &Connection,
    connection_id: &str,
    tool_name: &str,
    now: i64,
) -> rusqlite::Result<usize> {
    let open: Vec<(String, String)> = {
        let mut statement = conn.prepare(
            "SELECT id, run_id FROM approval_requests WHERE connection_id = ?1 \
             AND tool_name = ?2 AND decision IN ('pending', 'approved')",
        )?;
        let rows = statement.query_map(params![connection_id, tool_name], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (id, run_id) in &open {
        conn.execute(
            "UPDATE approval_requests SET decision = 'expired', decided_at = ?2 WHERE id = ?1",
            params![id, now],
        )?;
        close_run(conn, run_id, "Tool schema changed after review", now);
    }
    Ok(open.len())
}

fn decide(conn: &Connection, id: &str, approve: bool, now: i64) -> Result<ApprovalView, String> {
    // Expiry is persisted even when this decision is then refused.
    expire_stale(conn, now).map_err(|error| error.to_string())?;
    let transaction = conn
        .unchecked_transaction()
        .map_err(|error| error.to_string())?;
    let approval = get(&transaction, id)
        .map_err(|error| error.to_string())?
        .ok_or("Approval request not found")?;
    if approval.state != "pending" {
        return Err(format!("This approval is already {}", approval.state));
    }
    let decision = if approve { "approved" } else { "denied" };
    transaction
        .execute(
            "UPDATE approval_requests SET decision = ?2, decided_at = ?3 \
             WHERE id = ?1 AND decision = 'pending'",
            params![id, decision, now],
        )
        .map_err(|error| error.to_string())?;
    let run_id = &approval.request.run_id;
    if approve {
        ledger::transition(
            &transaction,
            run_id,
            RunState::AwaitingApproval,
            RunState::Queued,
            None,
            now,
        )?;
    } else {
        ledger::transition(
            &transaction,
            run_id,
            RunState::AwaitingApproval,
            RunState::Cancelled,
            Some("Approval denied"),
            now,
        )?;
    }
    let updated = get(&transaction, id)
        .map_err(|error| error.to_string())?
        .ok_or("Approval request not found")?;
    transaction.commit().map_err(|error| error.to_string())?;
    Ok(updated)
}

pub fn approve(conn: &Connection, id: &str, now: i64) -> Result<ApprovalView, String> {
    decide(conn, id, true, now)
}

pub fn deny(conn: &Connection, id: &str, now: i64) -> Result<ApprovalView, String> {
    decide(conn, id, false, now)
}

/// Marks an approved request used, provided it matches the operation about to
/// run. Must be called inside the transaction that admits the dispatch.
pub fn consume(
    conn: &Connection,
    id: &str,
    expected_operation_hash: &str,
    now: i64,
) -> Result<String, Refusal> {
    let invalid = |message: &str| Refusal::new("approval_invalid", message);
    let approval = get(conn, id)
        .map_err(|_| invalid("Approval storage unavailable"))?
        .ok_or_else(|| invalid("Approval request not found"))?;
    match approval.state.as_str() {
        "approved" => {}
        "pending" => return Err(invalid("This action has not been approved yet")),
        "consumed" => return Err(invalid("This approval was already used")),
        other => return Err(invalid(&format!("This approval is {other}"))),
    }
    if approval.request.expires_at <= now {
        return Err(invalid("This approval has expired"));
    }
    if approval.request.operation_hash != expected_operation_hash {
        return Err(invalid(
            "The tool, arguments, schema or workspace differ from what was approved",
        ));
    }
    let updated = conn
        .execute(
            "UPDATE approval_requests SET decision = 'consumed', consumed_at = ?2 \
             WHERE id = ?1 AND decision = 'approved'",
            params![id, now],
        )
        .map_err(|_| invalid("Approval storage unavailable"))?;
    if updated != 1 {
        return Err(invalid("This approval was already used"));
    }
    super::ledger::attach_approval(
        conn,
        &approval.request.run_id,
        id,
        Some(expected_operation_hash),
    )
    .map_err(|_| invalid("Approval storage unavailable"))?;
    Ok(approval.request.run_id)
}
