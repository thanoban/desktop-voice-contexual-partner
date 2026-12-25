use crate::AppState;
use crate::SharedContext;
use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

#[derive(Debug, Serialize, Clone)]
pub struct ContextStatus {
    pub sharing: bool,
    pub window_title: Option<String>,
    pub custom_note: Option<String>,
}

/// Reject context from a view of a workspace that is no longer selected. Called
/// with the context lock held, matching project switching (context, then db).
fn require_project(state: &AppState, project_id: &str) -> Result<(), String> {
    let conn = state.db.lock().map_err(|e| e.to_string())?;
    crate::db::require_selected_project(&conn, project_id)
}

/// Returns the current foreground window title without enabling sharing.
#[tauri::command]
pub fn get_window_title() -> Option<String> {
    crate::context::get_active_window_title()
}

/// Enables window context sharing: snaps the current window title
/// and injects it into every subsequent LLM prompt.
#[tauri::command]
pub fn start_sharing_context(
    state: State<'_, AppState>,
    app: AppHandle,
    project_id: String,
) -> Result<ContextStatus, String> {
    let title = crate::context::get_active_window_title();

    let status = {
        let mut ctx = state.context.lock().map_err(|e| e.to_string())?;
        require_project(&state, &project_id)?;
        ctx.sharing = true;
        ctx.window_title = title.clone();
        ContextStatus {
            sharing: true,
            window_title: ctx.window_title.clone(),
            custom_note: ctx.custom_note.clone(),
        }
    };

    let _ = app.emit("context:update", &status);
    Ok(status)
}

/// Disables all context sharing and clears stored context.
#[tauri::command]
pub fn stop_sharing_context(state: State<'_, AppState>, app: AppHandle) -> Result<(), String> {
    {
        let mut ctx = state.context.lock().map_err(|e| e.to_string())?;
        *ctx = SharedContext::default();
        let conn = state.db.lock().map_err(|e| e.to_string())?;
        super::settings::revoke_context_permission(&conn)?;
    }
    let _ = app.emit(
        "context:update",
        ContextStatus {
            sharing: false,
            window_title: None,
            custom_note: None,
        },
    );
    Ok(())
}

/// Adds a one-line note about what the user is doing right now.
/// This persists for the current sharing session.
#[tauri::command]
pub fn set_context_note(
    state: State<'_, AppState>,
    app: AppHandle,
    note: String,
    project_id: String,
) -> Result<ContextStatus, String> {
    let status = {
        let mut ctx = state.context.lock().map_err(|e| e.to_string())?;
        require_project(&state, &project_id)?;
        ctx.sharing = true;
        ctx.custom_note = if note.is_empty() { None } else { Some(note) };
        // Refresh window title when note is set
        ctx.window_title = crate::context::get_active_window_title();
        ContextStatus {
            sharing: ctx.sharing,
            window_title: ctx.window_title.clone(),
            custom_note: ctx.custom_note.clone(),
        }
    };
    let _ = app.emit("context:update", &status);
    Ok(status)
}
