//! Activity ledger (D-008). Entries are written before dispatch and updated
//! with what was actually observed; a lost response stays `outcome_unknown`.

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::Serialize;

use super::{EffectClass, EXECUTOR_ID};
use crate::domain::execution::{ExecutionRun, RunState};
use crate::mcp::client::ToolCallResult;
use crate::mcp::error::McpError;
use crate::mcp::store::enum_text;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LedgerEntry {
    #[serde(flatten)]
    pub run: ExecutionRun,
    pub capability_id: String,
    pub connection_id: String,
    pub tool_name: String,
    pub effect: EffectClass,
    pub arguments_hash: String,
    pub grant_id: Option<String>,
    pub approval_id: Option<String>,
    pub dispatched_at: Option<i64>,
    pub completed_at: Option<i64>,
    pub summary: Option<String>,
    pub error: Option<String>,
}

pub struct NewRun<'a> {
    pub connection_id: &'a str,
    pub tool_name: &'a str,
    pub project_id: &'a str,
    pub arguments_hash: &'a str,
    pub effect: EffectClass,
    pub grant_id: Option<&'a str>,
}

const COLUMNS: &str = "id, request_id, executor_id, capability_id, connection_id, tool_name, \
     project_id, arguments_hash, approved_request_hash, grant_id, approval_id, effect, state, \
     sequence, created_at, updated_at, dispatched_at, completed_at, summary, error, \
     verification_state";

fn parse_state(text: &str) -> RunState {
    serde_json::from_value(serde_json::Value::String(text.into()))
        .unwrap_or(RunState::OutcomeUnknown)
}

fn from_row(row: &Row<'_>) -> rusqlite::Result<LedgerEntry> {
    let effect: String = row.get(11)?;
    let state: String = row.get(12)?;
    Ok(LedgerEntry {
        run: ExecutionRun {
            id: row.get(0)?,
            request_id: row.get(1)?,
            external_id: None,
            executor_id: row.get(2)?,
            project_id: row.get(6)?,
            approved_request_hash: row.get(8)?,
            state: parse_state(&state),
            sequence: row.get::<_, i64>(13)?.max(0) as u64,
            created_at: row.get(14)?,
            updated_at: row.get(15)?,
            verification_state: row.get(20)?,
            artifact_refs: vec![],
        },
        capability_id: row.get(3)?,
        connection_id: row.get(4)?,
        tool_name: row.get(5)?,
        effect: EffectClass::parse(&effect).unwrap_or(EffectClass::Irreversible),
        arguments_hash: row.get(7)?,
        grant_id: row.get(9)?,
        approval_id: row.get(10)?,
        dispatched_at: row.get(16)?,
        completed_at: row.get(17)?,
        summary: row.get(18)?,
        error: row.get(19)?,
    })
}

fn record_event(
    conn: &Connection,
    run_id: &str,
    sequence: i64,
    state: RunState,
    detail: Option<&str>,
    now: i64,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO execution_events (run_id, sequence, state, occurred_at, detail) \
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![run_id, sequence, enum_text(&state), now, detail],
    )?;
    Ok(())
}

pub fn create(conn: &Connection, new: &NewRun<'_>, now: i64) -> rusqlite::Result<LedgerEntry> {
    let id = uuid::Uuid::new_v4().to_string();
    let request_id = uuid::Uuid::new_v4().to_string();
    conn.execute(
        "INSERT INTO execution_runs (id, request_id, executor_id, capability_id, connection_id, \
         tool_name, project_id, arguments_hash, grant_id, effect, state, sequence, created_at, \
         updated_at, verification_state) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'queued', 1, ?11, ?11, 'unverified')",
        params![
            id,
            request_id,
            format!("{EXECUTOR_ID}:mcp:{}", new.connection_id),
            format!("mcp:{}/{}", new.connection_id, new.tool_name),
            new.connection_id,
            new.tool_name,
            new.project_id,
            new.arguments_hash,
            new.grant_id,
            new.effect.as_str(),
            now
        ],
    )?;
    record_event(conn, &id, 1, RunState::Queued, None, now)?;
    get(conn, &id).map(|entry| entry.expect("inserted ledger entry"))
}

pub fn get(conn: &Connection, id: &str) -> rusqlite::Result<Option<LedgerEntry>> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM execution_runs WHERE id = ?1"),
        params![id],
        from_row,
    )
    .optional()
}

pub fn list(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<LedgerEntry>> {
    let mut statement = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM execution_runs ORDER BY created_at DESC, rowid DESC LIMIT ?1"
    ))?;
    let rows = statement.query_map(params![limit.clamp(1, 500) as i64], from_row)?;
    rows.collect()
}

/// Compare-and-set state change validated against the shared run lifecycle.
pub fn transition(
    conn: &Connection,
    run_id: &str,
    from: RunState,
    to: RunState,
    detail: Option<&str>,
    now: i64,
) -> Result<(), String> {
    if !from.may_transition_to(to) {
        return Err(format!("Invalid run transition {from:?} -> {to:?}"));
    }
    let closes = to.is_terminal() || to == RunState::OutcomeUnknown;
    let records_error = matches!(
        to,
        RunState::Failed | RunState::Cancelled | RunState::OutcomeUnknown
    );
    let updated = conn
        .execute(
            "UPDATE execution_runs SET state = ?3, sequence = sequence + 1, updated_at = ?4, \
             completed_at = CASE WHEN ?5 THEN ?4 ELSE completed_at END, \
             error = CASE WHEN ?6 THEN ?7 ELSE error END \
             WHERE id = ?1 AND state = ?2",
            params![
                run_id,
                enum_text(&from),
                enum_text(&to),
                now,
                closes,
                records_error && detail.is_some(),
                detail
            ],
        )
        .map_err(|error| error.to_string())?;
    if updated != 1 {
        return Err("The run is no longer in the expected state".into());
    }
    let sequence: i64 = conn
        .query_row(
            "SELECT sequence FROM execution_runs WHERE id = ?1",
            params![run_id],
            |row| row.get(0),
        )
        .map_err(|error| error.to_string())?;
    record_event(conn, run_id, sequence, to, detail, now).map_err(|error| error.to_string())
}

pub fn attach_grant(
    conn: &Connection,
    run_id: &str,
    grant_id: &str,
    now: i64,
) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE execution_runs SET grant_id = ?2, updated_at = ?3 WHERE id = ?1",
        params![run_id, grant_id, now],
    )?;
    Ok(())
}

pub fn attach_approval(
    conn: &Connection,
    run_id: &str,
    approval_id: &str,
    approved_hash: Option<&str>,
) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE execution_runs SET approval_id = ?2, \
         approved_request_hash = COALESCE(?3, approved_request_hash) WHERE id = ?1",
        params![run_id, approval_id, approved_hash],
    )?;
    Ok(())
}

/// Written immediately before the request leaves this process.
pub fn mark_dispatched(conn: &Connection, run_id: &str, now: i64) -> Result<(), String> {
    transition(conn, run_id, RunState::Queued, RunState::Running, None, now)?;
    conn.execute(
        "UPDATE execution_runs SET dispatched_at = ?2 WHERE id = ?1",
        params![run_id, now],
    )
    .map_err(|error| error.to_string())?;
    Ok(())
}

pub fn record_not_dispatched(
    conn: &Connection,
    run_id: &str,
    reason: &str,
    now: i64,
) -> Result<LedgerEntry, String> {
    let detail = format!("Not dispatched: {reason}");
    transition(
        conn,
        run_id,
        RunState::Queued,
        RunState::Failed,
        Some(&detail),
        now,
    )?;
    get(conn, run_id)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "Run not found".into())
}

/// Maps what was observed to a run state. Only a server response with
/// `isError: false` counts as success; transport loss after dispatch is unknown.
pub fn record_outcome(
    conn: &Connection,
    run_id: &str,
    result: &Result<ToolCallResult, McpError>,
    now: i64,
) -> Result<LedgerEntry, String> {
    let (state, summary, error) = match result {
        Ok(call) if !call.is_error => (RunState::Succeeded, Some(call.summary.clone()), None),
        Ok(call) => (
            RunState::Failed,
            Some(call.summary.clone()),
            Some("The tool reported an error".to_string()),
        ),
        Err(error) if error.is_confirmed_failure() => {
            (RunState::Failed, None, Some(error.to_string()))
        }
        Err(error) => (
            RunState::OutcomeUnknown,
            None,
            Some(format!(
                "{error}. The server may have completed the action; check before retrying."
            )),
        ),
    };
    let transaction = conn
        .unchecked_transaction()
        .map_err(|error| error.to_string())?;
    transition(
        &transaction,
        run_id,
        RunState::Running,
        state,
        error.as_deref(),
        now,
    )?;
    transaction
        .execute(
            "UPDATE execution_runs SET summary = ?2, verification_state = ?3 WHERE id = ?1",
            params![
                run_id,
                summary,
                if result.is_ok() {
                    "reported_by_server"
                } else {
                    "unverified"
                }
            ],
        )
        .map_err(|error| error.to_string())?;
    transaction.commit().map_err(|error| error.to_string())?;
    get(conn, run_id)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "Run not found".into())
}

fn open_runs(
    conn: &Connection,
    sql: &str,
    value: &dyn rusqlite::ToSql,
) -> rusqlite::Result<Vec<(String, RunState)>> {
    let mut statement = conn.prepare(sql)?;
    let rows = statement.query_map(params![value], |row| {
        Ok((
            row.get::<_, String>(0)?,
            parse_state(&row.get::<_, String>(1)?),
        ))
    })?;
    rows.collect()
}

/// After a restart nothing from the previous process is still in flight:
/// dispatched runs become unknown, undispatched queued runs are cancelled.
pub fn reconcile_interrupted(
    conn: &Connection,
    process_started_at: i64,
    now: i64,
) -> rusqlite::Result<usize> {
    let runs = open_runs(
        conn,
        "SELECT id, state FROM execution_runs \
         WHERE state IN ('queued', 'running') AND updated_at < ?1",
        &process_started_at,
    )?;
    for (id, state) in &runs {
        let (to, detail) = if *state == RunState::Running {
            (
                RunState::OutcomeUnknown,
                "VoicePartner stopped before the outcome was observed",
            )
        } else {
            (RunState::Cancelled, "VoicePartner stopped before dispatch")
        };
        let _ = transition(conn, id, *state, to, Some(detail), now);
        conn.execute(
            "UPDATE approval_requests SET decision = 'expired', decided_at = ?2 \
             WHERE run_id = ?1 AND decision IN ('pending', 'approved')",
            params![id, now],
        )?;
    }
    Ok(runs.len())
}

pub fn cancel_open_for_connection(
    conn: &Connection,
    connection_id: &str,
    reason: &str,
    now: i64,
) -> rusqlite::Result<usize> {
    let runs = open_runs(
        conn,
        "SELECT id, state FROM execution_runs \
         WHERE connection_id = ?1 AND state IN ('queued', 'awaiting_approval')",
        &connection_id,
    )?;
    for (id, state) in &runs {
        let _ = transition(conn, id, *state, RunState::Cancelled, Some(reason), now);
    }
    Ok(runs.len())
}
