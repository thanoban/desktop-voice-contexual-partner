//! Standing capability grants per server/tool/project, bound to the schema hash
//! and effect class the user saw when granting.

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::Serialize;

use super::EffectClass;
use crate::mcp::store::ToolRecord;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Grant {
    pub id: String,
    pub connection_id: String,
    pub tool_name: String,
    pub project_id: String,
    pub schema_hash: String,
    pub effect: EffectClass,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub revoked_at: Option<i64>,
    pub revoke_reason: Option<String>,
}

impl Grant {
    /// Valid only for the exact schema and no more than the granted effect.
    pub fn covers(&self, tool: &ToolRecord, project_id: &str, now: i64) -> bool {
        self.revoked_at.is_none()
            && self.expires_at.is_none_or(|expires_at| expires_at > now)
            && self.connection_id == tool.connection_id
            && self.tool_name == tool.name
            && self.project_id == project_id
            && self.schema_hash == tool.schema_hash
            && tool.effect <= self.effect
    }
}

const COLUMNS: &str = "id, connection_id, tool_name, project_id, schema_hash, effect, created_at, \
     expires_at, revoked_at, revoke_reason";

fn from_row(row: &Row<'_>) -> rusqlite::Result<Grant> {
    let effect: String = row.get(5)?;
    Ok(Grant {
        id: row.get(0)?,
        connection_id: row.get(1)?,
        tool_name: row.get(2)?,
        project_id: row.get(3)?,
        schema_hash: row.get(4)?,
        // An unreadable effect must not widen anything.
        effect: EffectClass::parse(&effect).unwrap_or(EffectClass::Read),
        created_at: row.get(6)?,
        expires_at: row.get(7)?,
        revoked_at: row.get(8)?,
        revoke_reason: row.get(9)?,
    })
}

/// Grants the tool at its current schema and effect, superseding older grants
/// for the same tool and project.
pub fn create(
    conn: &Connection,
    tool: &ToolRecord,
    project_id: &str,
    expires_at: Option<i64>,
    now: i64,
) -> Result<Grant, String> {
    if !tool.available {
        return Err("The server no longer lists that tool".into());
    }
    if expires_at.is_some_and(|expires_at| expires_at <= now) {
        return Err("Grant expiry must be in the future".into());
    }
    let transaction = conn
        .unchecked_transaction()
        .map_err(|error| error.to_string())?;
    transaction
        .execute(
            "UPDATE permission_grants SET revoked_at = ?4, revoke_reason = 'superseded' \
             WHERE connection_id = ?1 AND tool_name = ?2 AND project_id = ?3 \
             AND revoked_at IS NULL",
            params![tool.connection_id, tool.name, project_id, now],
        )
        .map_err(|error| error.to_string())?;
    let grant = Grant {
        id: uuid::Uuid::new_v4().to_string(),
        connection_id: tool.connection_id.clone(),
        tool_name: tool.name.clone(),
        project_id: project_id.into(),
        schema_hash: tool.schema_hash.clone(),
        effect: tool.effect,
        created_at: now,
        expires_at,
        revoked_at: None,
        revoke_reason: None,
    };
    transaction
        .execute(
            &format!("INSERT INTO permission_grants ({COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, NULL)"),
            params![
                grant.id,
                grant.connection_id,
                grant.tool_name,
                grant.project_id,
                grant.schema_hash,
                grant.effect.as_str(),
                grant.created_at,
                grant.expires_at
            ],
        )
        .map_err(|error| error.to_string())?;
    transaction.commit().map_err(|error| error.to_string())?;
    Ok(grant)
}

pub fn revoke(conn: &Connection, grant_id: &str, reason: &str, now: i64) -> rusqlite::Result<bool> {
    let updated = conn.execute(
        "UPDATE permission_grants SET revoked_at = ?2, revoke_reason = ?3 \
         WHERE id = ?1 AND revoked_at IS NULL",
        params![grant_id, now, reason],
    )?;
    Ok(updated > 0)
}

pub fn invalidate_tool(
    conn: &Connection,
    connection_id: &str,
    tool_name: &str,
    reason: &str,
    now: i64,
) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE permission_grants SET revoked_at = ?3, revoke_reason = ?4 \
         WHERE connection_id = ?1 AND tool_name = ?2 AND revoked_at IS NULL",
        params![connection_id, tool_name, now, reason],
    )
}

pub fn active_for(
    conn: &Connection,
    tool: &ToolRecord,
    project_id: &str,
    now: i64,
) -> rusqlite::Result<Option<Grant>> {
    let grant = conn
        .query_row(
            &format!(
                "SELECT {COLUMNS} FROM permission_grants \
                 WHERE connection_id = ?1 AND tool_name = ?2 AND project_id = ?3 \
                 AND revoked_at IS NULL ORDER BY created_at DESC LIMIT 1"
            ),
            params![tool.connection_id, tool.name, project_id],
            from_row,
        )
        .optional()?;
    Ok(grant.filter(|grant| grant.covers(tool, project_id, now)))
}

/// Active (unrevoked) grants; expired ones are kept for display until revoked.
pub fn list(conn: &Connection, project_id: Option<&str>) -> rusqlite::Result<Vec<Grant>> {
    let mut statement = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM permission_grants \
         WHERE revoked_at IS NULL AND (?1 IS NULL OR project_id = ?1) \
         ORDER BY created_at DESC"
    ))?;
    let rows = statement.query_map(params![project_id], from_row)?;
    rows.collect()
}
