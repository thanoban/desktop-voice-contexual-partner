//! Integration commands: MCP server setup, discovery, grants, approvals, tool
//! invocation through policy + ledger, and activity history.
//!
//! The command bodies delegate to plain functions over `Mutex<Connection>` and
//! `McpRegistry` so the full policy/ledger path is testable without Tauri.

use std::sync::{Mutex, MutexGuard};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{Manager, Runtime, State};

use crate::domain::integration::ConnectionHealth;
use crate::domain::now_ms;
use crate::mcp::client::{McpClient, ToolCallResult};
use crate::mcp::credentials;
use crate::mcp::error::{bounded, McpError};
use crate::mcp::registry::McpRegistry;
use crate::mcp::store::{self, ServerRecord, SyncReport, ToolRecord, TransportSpec};
use crate::mcp::transport::{http::HttpTransport, stdio::StdioTransport, Transport};
use crate::policy::{
    self, approvals, approvals::ApprovalView, grants, grants::Grant, ledger, ledger::LedgerEntry,
    Authorization, EffectClass, ToolInvocation,
};
use crate::AppState;

const MAX_DISPLAY_NAME_CHARS: usize = 80;
const DEFAULT_ACTIVITY_LIMIT: usize = 100;
const SELF_REFERENCE: &str = "This server identifies as VoicePartner and cannot be used";

/// Owns the live MCP registry and closes every owned server process when the
/// app exits (process exit would otherwise skip destructors).
pub fn lifecycle_plugin<R: Runtime>() -> tauri::plugin::TauriPlugin<R> {
    tauri::plugin::Builder::new("mcp-lifecycle")
        .setup(|app, _api| {
            app.manage(McpRegistry::default());
            Ok(())
        })
        .on_event(|app, event| {
            if let tauri::RunEvent::Exit = event {
                if let Some(registry) = app.try_state::<McpRegistry>() {
                    tauri::async_runtime::block_on(registry.shutdown_all());
                }
            }
        })
        .build()
}

#[derive(Debug, Clone, Serialize)]
pub struct ServerView {
    #[serde(flatten)]
    pub server: ServerRecord,
    pub connected: bool,
    pub tool_count: usize,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AddServerInput {
    pub display_name: String,
    pub transport: TransportSpec,
    #[serde(default)]
    pub bearer_token: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConnectReport {
    pub server: ServerView,
    pub discovery: SyncReport,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ToolCallInput {
    pub server_id: String,
    pub tool_name: String,
    pub project_id: String,
    #[serde(default = "empty_object")]
    pub arguments: Value,
    #[serde(default)]
    pub approval_id: Option<String>,
}

fn empty_object() -> Value {
    Value::Object(Default::default())
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum InvokeOutcome {
    /// Dispatched or definitively not dispatched; `run.state` is the observed outcome.
    Completed {
        run: LedgerEntry,
        result: Option<ToolCallResult>,
    },
    ApprovalRequired {
        approval: ApprovalView,
    },
    Refused {
        code: String,
        message: String,
    },
}

fn lock(db: &Mutex<Connection>) -> Result<MutexGuard<'_, Connection>, String> {
    db.lock().map_err(|_| "Database unavailable".to_string())
}

fn text_error(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn own_executable() -> Option<std::path::PathBuf> {
    std::env::current_exe().ok()
}

fn health_for(error: &McpError) -> ConnectionHealth {
    match error {
        McpError::AuthenticationRequired => ConnectionHealth::AuthenticationRequired,
        _ => ConnectionHealth::Unavailable,
    }
}

// ── Service functions ────────────────────────────────────────────────────────

pub async fn list_servers(
    db: &Mutex<Connection>,
    registry: &McpRegistry,
) -> Result<Vec<ServerView>, String> {
    let connected = registry.connected_ids().await;
    let conn = lock(db)?;
    let servers = store::list_servers(&conn).map_err(text_error)?;
    servers
        .into_iter()
        .map(|server| {
            let tool_count = store::list_tools(&conn, &server.connection.id)
                .map_err(text_error)?
                .iter()
                .filter(|tool| tool.available)
                .count();
            Ok(ServerView {
                connected: connected.contains(&server.connection.id),
                tool_count,
                server,
            })
        })
        .collect()
}

pub fn add_server(db: &Mutex<Connection>, input: AddServerInput) -> Result<ServerView, String> {
    let display_name = input.display_name.trim();
    if display_name.is_empty() || display_name.chars().count() > MAX_DISPLAY_NAME_CHARS {
        return Err(format!(
            "Name the integration (up to {MAX_DISPLAY_NAME_CHARS} characters)"
        ));
    }
    input.transport.validate()?;
    if let TransportSpec::Stdio { executable, .. } = &input.transport {
        if policy::is_own_executable(executable, own_executable().as_deref()) {
            return Err("VoicePartner cannot be added as its own MCP server".into());
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    let token = input
        .bearer_token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty());
    let credential_ref = match (token, &input.transport) {
        (None, _) => None,
        (Some(_), TransportSpec::Stdio { .. }) => {
            return Err("Bearer tokens apply only to HTTP servers".into())
        }
        (Some(token), TransportSpec::Http { .. }) => {
            let reference = credentials::reference_for_server(&id);
            credentials::store(&reference, token)?;
            Some(reference)
        }
    };
    let conn = lock(db)?;
    let inserted = store::insert_server(
        &conn,
        &id,
        display_name,
        &input.transport,
        credential_ref.as_deref(),
        now_ms(),
    );
    if let Err(error) = inserted {
        if let Some(reference) = &credential_ref {
            let _ = credentials::delete(reference);
        }
        return Err(error.to_string());
    }
    let server = store::get_server(&conn, &id)
        .map_err(text_error)?
        .ok_or("Integration was not saved")?;
    Ok(ServerView {
        server,
        connected: false,
        tool_count: 0,
    })
}

pub async fn remove_server(
    db: &Mutex<Connection>,
    registry: &McpRegistry,
    server_id: &str,
) -> Result<(), String> {
    registry.remove(server_id).await;
    let conn = lock(db)?;
    let server = store::get_server(&conn, server_id)
        .map_err(text_error)?
        .ok_or("Integration not found")?;
    store::delete_server(&conn, server_id).map_err(text_error)?;
    if let Some(reference) = &server.connection.credential_ref {
        credentials::delete(reference)?;
    }
    Ok(())
}

fn build_transport(
    server: &ServerRecord,
    registry: &McpRegistry,
) -> Result<Box<dyn Transport>, McpError> {
    let limits = registry.limits();
    match &server.transport {
        TransportSpec::Stdio { .. } => {
            let config = server
                .transport
                .stdio_config()
                .ok_or_else(|| McpError::NotSent("invalid stdio configuration".into()))?;
            Ok(Box::new(StdioTransport::spawn(
                &config,
                limits.max_message_bytes,
                limits.max_stderr_bytes,
            )?))
        }
        TransportSpec::Http { url } => {
            let token = match &server.connection.credential_ref {
                Some(reference) => credentials::load(reference).map_err(McpError::NotSent)?,
                None => None,
            };
            Ok(Box::new(HttpTransport::new(
                url,
                token,
                limits.max_message_bytes,
            )?))
        }
    }
}

/// Connects with a caller-supplied transport (real or fake), discovers tools and
/// refreshes the cache. Changed schemas lose their review, grants and approvals.
pub async fn connect_with_transport(
    db: &Mutex<Connection>,
    registry: &McpRegistry,
    server_id: &str,
    transport: Box<dyn Transport>,
) -> Result<ConnectReport, String> {
    let fail = |error: &McpError| -> String {
        if let Ok(conn) = lock(db) {
            let _ = store::record_failure(
                &conn,
                server_id,
                health_for(error),
                &error.to_string(),
                now_ms(),
            );
        }
        error.to_string()
    };
    let mut client = McpClient::connect(transport, registry.limits().clone())
        .await
        .map_err(|error| fail(&error))?;
    let identity = client.identity().clone();
    let tools = match client.list_tools().await {
        Ok(tools) => tools,
        Err(McpError::Unsupported(_)) if !identity.offers_tools => vec![],
        Err(error) => {
            client.shutdown().await;
            return Err(fail(&error));
        }
    };
    let checked = {
        let conn = lock(db)?;
        store::record_connected(&conn, server_id, &identity, now_ms()).map_err(text_error)?;
        let server = store::get_server(&conn, server_id)
            .map_err(text_error)?
            .ok_or("Integration not found")?;
        if policy::is_self_reference(&server, own_executable().as_deref()) {
            let _ = store::record_failure(
                &conn,
                server_id,
                ConnectionHealth::Unavailable,
                SELF_REFERENCE,
                now_ms(),
            );
            None
        } else {
            let discovery =
                store::sync_tools(&conn, server_id, &tools, now_ms()).map_err(text_error)?;
            Some((server, discovery))
        }
    };
    let Some((server, discovery)) = checked else {
        client.shutdown().await;
        return Err(SELF_REFERENCE.into());
    };
    registry.insert(server_id, client).await;
    Ok(ConnectReport {
        server: ServerView {
            server,
            connected: true,
            tool_count: tools.len(),
        },
        discovery,
    })
}

pub async fn connect_server(
    db: &Mutex<Connection>,
    registry: &McpRegistry,
    server_id: &str,
) -> Result<ConnectReport, String> {
    let server = {
        let conn = lock(db)?;
        store::get_server(&conn, server_id)
            .map_err(text_error)?
            .ok_or("Integration not found")?
    };
    if !server.connection.enabled {
        return Err("That integration is disabled".into());
    }
    if policy::is_self_reference(&server, own_executable().as_deref()) {
        return Err("VoicePartner cannot connect to itself".into());
    }
    registry.remove(server_id).await;
    let transport = match build_transport(&server, registry) {
        Ok(transport) => transport,
        Err(error) => {
            if let Ok(conn) = lock(db) {
                let _ = store::record_failure(
                    &conn,
                    server_id,
                    health_for(&error),
                    &error.to_string(),
                    now_ms(),
                );
            }
            return Err(error.to_string());
        }
    };
    connect_with_transport(db, registry, server_id, transport).await
}

/// The single dispatch path: policy admission and ledger entry first, then the
/// call, then the observed outcome. `ancestry` carries delegation provenance.
pub async fn invoke_tool(
    db: &Mutex<Connection>,
    registry: &McpRegistry,
    input: &ToolCallInput,
    ancestry: &[String],
) -> Result<InvokeOutcome, String> {
    let invocation = ToolInvocation {
        connection_id: &input.server_id,
        tool_name: &input.tool_name,
        project_id: &input.project_id,
        arguments: &input.arguments,
        approval_id: input.approval_id.as_deref(),
        ancestry,
    };
    let authorization = {
        let conn = lock(db)?;
        crate::db::require_selected_project(&conn, &input.project_id)?;
        let now = now_ms();
        ledger::reconcile_interrupted(&conn, registry.started_at(), now).map_err(text_error)?;
        policy::authorize(
            &conn,
            &invocation,
            own_executable().as_deref(),
            registry.limits().max_argument_bytes,
            now,
        )
    };
    let (run, tool) = match authorization {
        Err(refusal) => {
            return Ok(InvokeOutcome::Refused {
                code: refusal.code.into(),
                message: refusal.message,
            })
        }
        Ok(Authorization::ApprovalRequired { approval }) => {
            return Ok(InvokeOutcome::ApprovalRequired { approval })
        }
        Ok(Authorization::Dispatch { run, tool }) => (run, tool),
    };
    let not_dispatched = |reason: &str| -> Result<InvokeOutcome, String> {
        let conn = lock(db)?;
        let run = ledger::record_not_dispatched(&conn, &run.run.id, reason, now_ms())?;
        Ok(InvokeOutcome::Completed { run, result: None })
    };

    let Some(shared) = registry.get(&input.server_id).await else {
        return not_dispatched("the server is not connected");
    };
    let mut client = shared.lock().await;
    if client.live_schema_hash(&tool.name) != Some(tool.schema_hash.as_str()) {
        return not_dispatched("the live tool differs from the reviewed schema; reconnect");
    }
    {
        let conn = lock(db)?;
        ledger::mark_dispatched(&conn, &run.run.id, now_ms())?;
    }
    let result = client.call_tool(&tool.name, &input.arguments).await;
    let entry = {
        let conn = lock(db)?;
        let entry = ledger::record_outcome(&conn, &run.run.id, &result, now_ms())?;
        match &result {
            Ok(_) => {
                let _ = store::record_contact(&conn, &input.server_id, now_ms());
            }
            Err(error) if error.poisons_connection() => {
                let message = match client.diagnostics() {
                    Some(stderr) => format!("{error} (server stderr: {})", bounded(&stderr)),
                    None => error.to_string(),
                };
                let _ = store::record_failure(
                    &conn,
                    &input.server_id,
                    health_for(error),
                    &message,
                    now_ms(),
                );
            }
            Err(_) => {}
        }
        entry
    };
    drop(client);
    if result.as_ref().is_err_and(McpError::poisons_connection) {
        registry.remove(&input.server_id).await;
    }
    Ok(InvokeOutcome::Completed {
        run: entry,
        result: result.ok(),
    })
}

pub fn set_grant(
    db: &Mutex<Connection>,
    server_id: &str,
    tool_name: &str,
    project_id: &str,
    expires_in_minutes: Option<i64>,
) -> Result<Grant, String> {
    let conn = lock(db)?;
    crate::db::require_selected_project(&conn, project_id)?;
    let tool = store::get_tool(&conn, server_id, tool_name)
        .map_err(text_error)?
        .ok_or("That tool has not been discovered")?;
    let now = now_ms();
    let expires_at = match expires_in_minutes {
        None => None,
        Some(minutes) if minutes > 0 => Some(now + minutes.saturating_mul(60_000)),
        Some(_) => return Err("Grant expiry must be in the future".into()),
    };
    grants::create(&conn, &tool, project_id, expires_at, now)
}

pub fn request_approval(
    db: &Mutex<Connection>,
    registry: &McpRegistry,
    input: &ToolCallInput,
) -> Result<ApprovalView, String> {
    let conn = lock(db)?;
    crate::db::require_selected_project(&conn, &input.project_id)?;
    let invocation = ToolInvocation {
        connection_id: &input.server_id,
        tool_name: &input.tool_name,
        project_id: &input.project_id,
        arguments: &input.arguments,
        approval_id: None,
        ancestry: &[],
    };
    policy::request_approval(
        &conn,
        &invocation,
        own_executable().as_deref(),
        registry.limits().max_argument_bytes,
        now_ms(),
    )
    .map_err(|refusal| refusal.message)
}

// ── Tauri commands ───────────────────────────────────────────────────────────

#[tauri::command]
pub async fn list_mcp_servers(
    state: State<'_, AppState>,
    registry: State<'_, McpRegistry>,
) -> Result<Vec<ServerView>, String> {
    list_servers(&state.db, &registry).await
}

#[tauri::command]
pub fn add_mcp_server(
    state: State<'_, AppState>,
    input: AddServerInput,
) -> Result<ServerView, String> {
    add_server(&state.db, input)
}

#[tauri::command]
pub async fn remove_mcp_server(
    state: State<'_, AppState>,
    registry: State<'_, McpRegistry>,
    server_id: String,
) -> Result<(), String> {
    remove_server(&state.db, &registry, &server_id).await
}

#[tauri::command]
pub async fn connect_mcp_server(
    state: State<'_, AppState>,
    registry: State<'_, McpRegistry>,
    server_id: String,
) -> Result<ConnectReport, String> {
    connect_server(&state.db, &registry, &server_id).await
}

#[tauri::command]
pub async fn disconnect_mcp_server(
    registry: State<'_, McpRegistry>,
    server_id: String,
) -> Result<bool, String> {
    Ok(registry.remove(&server_id).await)
}

#[tauri::command]
pub fn list_mcp_tools(
    state: State<'_, AppState>,
    server_id: String,
) -> Result<Vec<ToolRecord>, String> {
    let conn = lock(&state.db)?;
    store::list_tools(&conn, &server_id).map_err(text_error)
}

/// Records the user's effect review for the exact schema hash they saw.
/// `effect: null` clears it (back to unclassified, treated as irreversible).
#[tauri::command]
pub fn set_mcp_tool_effect(
    state: State<'_, AppState>,
    server_id: String,
    tool_name: String,
    schema_hash: String,
    effect: Option<String>,
) -> Result<ToolRecord, String> {
    let effect = match effect.as_deref() {
        None | Some("") => None,
        Some(text) => Some(EffectClass::parse(text).ok_or("Unknown effect class")?),
    };
    let conn = lock(&state.db)?;
    store::set_user_effect(&conn, &server_id, &tool_name, &schema_hash, effect)
}

#[tauri::command]
pub fn set_capability_grant(
    state: State<'_, AppState>,
    server_id: String,
    tool_name: String,
    project_id: String,
    expires_in_minutes: Option<i64>,
) -> Result<Grant, String> {
    set_grant(
        &state.db,
        &server_id,
        &tool_name,
        &project_id,
        expires_in_minutes,
    )
}

#[tauri::command]
pub fn revoke_capability_grant(
    state: State<'_, AppState>,
    grant_id: String,
) -> Result<bool, String> {
    let conn = lock(&state.db)?;
    grants::revoke(&conn, &grant_id, "revoked_by_user", now_ms()).map_err(text_error)
}

#[tauri::command]
pub fn list_capability_grants(
    state: State<'_, AppState>,
    project_id: Option<String>,
) -> Result<Vec<Grant>, String> {
    let conn = lock(&state.db)?;
    grants::list(&conn, project_id.as_deref()).map_err(text_error)
}

#[tauri::command]
pub fn request_tool_approval(
    state: State<'_, AppState>,
    registry: State<'_, McpRegistry>,
    input: ToolCallInput,
) -> Result<ApprovalView, String> {
    request_approval(&state.db, &registry, &input)
}

#[tauri::command]
pub fn approve_tool_approval(
    state: State<'_, AppState>,
    approval_id: String,
) -> Result<ApprovalView, String> {
    let conn = lock(&state.db)?;
    approvals::approve(&conn, &approval_id, now_ms())
}

#[tauri::command]
pub fn deny_tool_approval(
    state: State<'_, AppState>,
    approval_id: String,
) -> Result<ApprovalView, String> {
    let conn = lock(&state.db)?;
    approvals::deny(&conn, &approval_id, now_ms())
}

#[tauri::command]
pub fn list_tool_approvals(
    state: State<'_, AppState>,
    pending_only: Option<bool>,
) -> Result<Vec<ApprovalView>, String> {
    let conn = lock(&state.db)?;
    approvals::expire_stale(&conn, now_ms()).map_err(text_error)?;
    approvals::list(&conn, pending_only.unwrap_or(true)).map_err(text_error)
}

// TODO(S3 conversation hookup): the LLM tool-calling loop should call
// `invoke_tool` with the turn's ancestry and surface `ApprovalRequired` as a
// native review card. Approval commands must stay user-only.
#[tauri::command]
pub async fn invoke_mcp_tool(
    state: State<'_, AppState>,
    registry: State<'_, McpRegistry>,
    input: ToolCallInput,
) -> Result<InvokeOutcome, String> {
    invoke_tool(&state.db, &registry, &input, &[]).await
}

#[tauri::command]
pub fn list_activity_ledger(
    state: State<'_, AppState>,
    registry: State<'_, McpRegistry>,
    limit: Option<usize>,
) -> Result<Vec<LedgerEntry>, String> {
    let conn = lock(&state.db)?;
    let now = now_ms();
    approvals::expire_stale(&conn, now).map_err(text_error)?;
    ledger::reconcile_interrupted(&conn, registry.started_at(), now).map_err(text_error)?;
    ledger::list(&conn, limit.unwrap_or(DEFAULT_ACTIVITY_LIMIT)).map_err(text_error)
}
