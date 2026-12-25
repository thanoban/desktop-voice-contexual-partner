//! Persistence for configured MCP servers and the discovery cache
//! (`integration_connections`, `capability_snapshots`, schema v8).

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::client::{DiscoveredTool, ServerIdentity};
use super::transport::{http, stdio::StdioConfig};
use crate::domain::integration::{
    ConnectionHealth, ConnectionLocality, DownstreamDataPolicy, IntegrationConnection,
};
use crate::policy::{self, EffectClass};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TransportSpec {
    Stdio {
        executable: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        cwd: Option<String>,
    },
    Http {
        url: String,
    },
}

impl TransportSpec {
    pub fn adapter_id(&self) -> &'static str {
        match self {
            Self::Stdio { .. } => "mcp_stdio",
            Self::Http { .. } => "mcp_http",
        }
    }

    pub fn stdio_config(&self) -> Option<StdioConfig> {
        match self {
            Self::Stdio {
                executable,
                args,
                cwd,
            } => Some(StdioConfig {
                executable: executable.clone(),
                args: args.clone(),
                cwd: cwd.clone().filter(|cwd| !cwd.trim().is_empty()),
            }),
            Self::Http { .. } => None,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Stdio { .. } => self
                .stdio_config()
                .map_or(Ok(()), |config| config.validate()),
            Self::Http { url } => http::validate_endpoint(url).map(|_| ()),
        }
    }

    /// Where the connection terminates. Loopback HTTP is local, but what that
    /// service does downstream stays unknown.
    pub fn locality(&self) -> ConnectionLocality {
        match self {
            Self::Stdio { .. } => ConnectionLocality::LocalProcess,
            Self::Http { url } => match http::validate_endpoint(url) {
                Ok(url) if http::is_loopback(&url) => ConnectionLocality::LocalNetwork,
                Ok(_) => ConnectionLocality::Remote,
                Err(_) => ConnectionLocality::Unknown,
            },
        }
    }

    pub fn destination(&self) -> String {
        match self {
            Self::Stdio { executable, .. } => format!("local process {executable}"),
            Self::Http { url } => http::validate_endpoint(url)
                .map(|url| http::display_endpoint(&url))
                .unwrap_or_else(|_| "invalid endpoint".into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ServerRecord {
    #[serde(flatten)]
    pub connection: IntegrationConnection,
    pub transport: TransportSpec,
    pub server_name: Option<String>,
    pub server_version: Option<String>,
    pub last_contact_at: Option<i64>,
    pub last_error: Option<String>,
    pub created_at: i64,
}

pub(crate) fn enum_text<T: Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn enum_parse<T: for<'de> Deserialize<'de>>(text: &str, fallback: T) -> T {
    serde_json::from_value(Value::String(text.into())).unwrap_or(fallback)
}

const SERVER_COLUMNS: &str =
    "id, adapter_id, display_name, transport_json, credential_ref, enabled, \
     locality, downstream_data_policy, health, protocol_version, server_name, server_version, \
     last_contact_at, last_error, created_at";

fn server_from_row(row: &Row<'_>) -> rusqlite::Result<ServerRecord> {
    let transport_json: String = row.get(3)?;
    let transport: TransportSpec = serde_json::from_str(&transport_json).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(error))
    })?;
    let locality: String = row.get(6)?;
    let downstream: String = row.get(7)?;
    let health: String = row.get(8)?;
    Ok(ServerRecord {
        connection: IntegrationConnection {
            id: row.get(0)?,
            adapter_id: row.get(1)?,
            display_name: row.get(2)?,
            endpoint: Some(transport.destination()),
            credential_ref: row.get(4)?,
            enabled: row.get::<_, i64>(5)? != 0,
            locality: enum_parse(&locality, ConnectionLocality::Unknown),
            downstream_data_policy: enum_parse(&downstream, DownstreamDataPolicy::Unknown),
            health: enum_parse(&health, ConnectionHealth::Unknown),
            supported_version: row.get(9)?,
            tested_version: None,
        },
        transport,
        server_name: row.get(10)?,
        server_version: row.get(11)?,
        last_contact_at: row.get(12)?,
        last_error: row.get(13)?,
        created_at: row.get(14)?,
    })
}

pub fn insert_server(
    conn: &Connection,
    id: &str,
    display_name: &str,
    transport: &TransportSpec,
    credential_ref: Option<&str>,
    now: i64,
) -> rusqlite::Result<()> {
    let transport_json = serde_json::to_string(transport).unwrap_or_default();
    conn.execute(
        "INSERT INTO integration_connections (id, adapter_id, display_name, transport_json, \
         credential_ref, enabled, locality, downstream_data_policy, health, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, 'unknown', 'unknown', ?7, ?7)",
        params![
            id,
            transport.adapter_id(),
            display_name,
            transport_json,
            credential_ref,
            enum_text(&transport.locality()),
            now
        ],
    )?;
    Ok(())
}

pub fn list_servers(conn: &Connection) -> rusqlite::Result<Vec<ServerRecord>> {
    let mut statement = conn.prepare(&format!(
        "SELECT {SERVER_COLUMNS} FROM integration_connections ORDER BY created_at, id"
    ))?;
    let rows = statement.query_map([], server_from_row)?;
    rows.collect()
}

pub fn get_server(conn: &Connection, id: &str) -> rusqlite::Result<Option<ServerRecord>> {
    conn.query_row(
        &format!("SELECT {SERVER_COLUMNS} FROM integration_connections WHERE id = ?1"),
        params![id],
        server_from_row,
    )
    .optional()
}

/// Removes configuration, discovery cache, grants and approvals. Ledger rows
/// are history and intentionally survive.
pub fn delete_server(conn: &Connection, id: &str) -> rusqlite::Result<bool> {
    let transaction = conn.unchecked_transaction()?;
    policy::ledger::cancel_open_for_connection(
        &transaction,
        id,
        "Integration removed before dispatch",
        crate::domain::now_ms(),
    )?;
    let removed = transaction.execute(
        "DELETE FROM integration_connections WHERE id = ?1",
        params![id],
    )?;
    transaction.commit()?;
    Ok(removed > 0)
}

pub fn record_connected(
    conn: &Connection,
    id: &str,
    identity: &ServerIdentity,
    now: i64,
) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE integration_connections SET health = 'healthy', protocol_version = ?2, \
         server_name = ?3, server_version = ?4, last_contact_at = ?5, last_error = NULL, \
         updated_at = ?5 WHERE id = ?1",
        params![
            id,
            identity.protocol_version,
            identity.name,
            identity.version,
            now
        ],
    )?;
    Ok(())
}

pub fn record_failure(
    conn: &Connection,
    id: &str,
    health: ConnectionHealth,
    message: &str,
    now: i64,
) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE integration_connections SET health = ?2, last_error = ?3, updated_at = ?4 \
         WHERE id = ?1",
        params![id, enum_text(&health), message, now],
    )?;
    Ok(())
}

pub fn record_contact(conn: &Connection, id: &str, now: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE integration_connections SET last_contact_at = ?2, updated_at = ?2 WHERE id = ?1",
        params![id, now],
    )?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolRecord {
    pub connection_id: String,
    pub name: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub input_schema: Value,
    pub output_schema: Option<Value>,
    pub annotations: Option<Value>,
    pub schema_hash: String,
    /// The server's own claim, for display only.
    pub annotation_hint: Option<EffectClass>,
    /// The user's review for this exact schema hash; `None` means unclassified.
    pub user_effect: Option<EffectClass>,
    /// Final local classification used by policy.
    pub effect: EffectClass,
    pub available: bool,
    pub first_seen_at: i64,
    pub discovered_at: i64,
}

const TOOL_COLUMNS: &str = "connection_id, tool_name, title, description, input_schema_json, \
     output_schema_json, annotations_json, schema_hash, user_effect, available, first_seen_at, \
     discovered_at";

fn json_column(text: Option<String>) -> Option<Value> {
    text.and_then(|text| serde_json::from_str(&text).ok())
}

fn tool_from_row(row: &Row<'_>) -> rusqlite::Result<ToolRecord> {
    let annotations = json_column(row.get(6)?);
    let user_effect = row
        .get::<_, Option<String>>(8)?
        .and_then(|text| EffectClass::parse(&text));
    Ok(ToolRecord {
        connection_id: row.get(0)?,
        name: row.get(1)?,
        title: row.get(2)?,
        description: row.get(3)?,
        input_schema: json_column(row.get(4)?).unwrap_or(Value::Null),
        output_schema: json_column(row.get(5)?),
        annotation_hint: policy::annotation_hint(annotations.as_ref()),
        effect: policy::effective_effect(user_effect, annotations.as_ref()),
        annotations,
        schema_hash: row.get(7)?,
        user_effect,
        available: row.get::<_, i64>(9)? != 0,
        first_seen_at: row.get(10)?,
        discovered_at: row.get(11)?,
    })
}

pub fn list_tools(conn: &Connection, connection_id: &str) -> rusqlite::Result<Vec<ToolRecord>> {
    let mut statement = conn.prepare(&format!(
        "SELECT {TOOL_COLUMNS} FROM capability_snapshots WHERE connection_id = ?1 \
         ORDER BY available DESC, tool_name"
    ))?;
    let rows = statement.query_map(params![connection_id], tool_from_row)?;
    rows.collect()
}

pub fn get_tool(
    conn: &Connection,
    connection_id: &str,
    name: &str,
) -> rusqlite::Result<Option<ToolRecord>> {
    conn.query_row(
        &format!(
            "SELECT {TOOL_COLUMNS} FROM capability_snapshots \
             WHERE connection_id = ?1 AND tool_name = ?2"
        ),
        params![connection_id, name],
        tool_from_row,
    )
    .optional()
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SyncReport {
    pub added: Vec<String>,
    /// Tools whose schema hash changed: their review, grants and approvals were invalidated.
    pub changed: Vec<String>,
    pub removed: Vec<String>,
}

pub fn sync_tools(
    conn: &Connection,
    connection_id: &str,
    tools: &[DiscoveredTool],
    now: i64,
) -> rusqlite::Result<SyncReport> {
    let transaction = conn.unchecked_transaction()?;
    let mut report = SyncReport::default();
    let existing: Vec<(String, String, bool)> = {
        let mut statement = transaction.prepare(
            "SELECT tool_name, schema_hash, available FROM capability_snapshots \
             WHERE connection_id = ?1",
        )?;
        let rows = statement.query_map(params![connection_id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get::<_, i64>(2)? != 0))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let to_text = |value: Option<&Value>| value.map(|value| value.to_string());

    for tool in tools {
        let previous = existing.iter().find(|(name, ..)| name == &tool.name);
        match previous {
            Some((_, hash, _)) if hash == &tool.schema_hash => {
                transaction.execute(
                    "UPDATE capability_snapshots SET available = 1, discovered_at = ?3 \
                     WHERE connection_id = ?1 AND tool_name = ?2",
                    params![connection_id, tool.name, now],
                )?;
            }
            Some(_) => {
                transaction.execute(
                    "UPDATE capability_snapshots SET title = ?3, description = ?4, \
                     input_schema_json = ?5, output_schema_json = ?6, annotations_json = ?7, \
                     schema_hash = ?8, user_effect = NULL, available = 1, discovered_at = ?9 \
                     WHERE connection_id = ?1 AND tool_name = ?2",
                    params![
                        connection_id,
                        tool.name,
                        tool.title,
                        tool.description,
                        tool.input_schema.to_string(),
                        to_text(tool.output_schema.as_ref()),
                        to_text(tool.annotations.as_ref()),
                        tool.schema_hash,
                        now
                    ],
                )?;
                policy::grants::invalidate_tool(
                    &transaction,
                    connection_id,
                    &tool.name,
                    "schema_changed",
                    now,
                )?;
                policy::approvals::invalidate_tool(&transaction, connection_id, &tool.name, now)?;
                report.changed.push(tool.name.clone());
            }
            None => {
                transaction.execute(
                    "INSERT INTO capability_snapshots (connection_id, tool_name, title, \
                     description, input_schema_json, output_schema_json, annotations_json, \
                     schema_hash, user_effect, available, first_seen_at, discovered_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, 1, ?9, ?9)",
                    params![
                        connection_id,
                        tool.name,
                        tool.title,
                        tool.description,
                        tool.input_schema.to_string(),
                        to_text(tool.output_schema.as_ref()),
                        to_text(tool.annotations.as_ref()),
                        tool.schema_hash,
                        now
                    ],
                )?;
                report.added.push(tool.name.clone());
            }
        }
    }
    for (name, _, available) in &existing {
        if *available && !tools.iter().any(|tool| &tool.name == name) {
            transaction.execute(
                "UPDATE capability_snapshots SET available = 0 \
                 WHERE connection_id = ?1 AND tool_name = ?2",
                params![connection_id, name],
            )?;
            report.removed.push(name.clone());
        }
    }
    transaction.commit()?;
    Ok(report)
}

/// Records the user's review for the schema they actually saw. A stale hash
/// (the server changed the tool meanwhile) is refused.
pub fn set_user_effect(
    conn: &Connection,
    connection_id: &str,
    name: &str,
    schema_hash: &str,
    effect: Option<EffectClass>,
) -> Result<ToolRecord, String> {
    let updated = conn
        .execute(
            "UPDATE capability_snapshots SET user_effect = ?4 \
             WHERE connection_id = ?1 AND tool_name = ?2 AND schema_hash = ?3",
            params![
                connection_id,
                name,
                schema_hash,
                effect.map(EffectClass::as_str)
            ],
        )
        .map_err(|error| error.to_string())?;
    if updated == 0 {
        return Err("The tool changed since it was reviewed; refresh and review again".into());
    }
    get_tool(conn, connection_id, name)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "Tool not found".into())
}
