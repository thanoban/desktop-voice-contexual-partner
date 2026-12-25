use crate::llm::router;
use crate::memory::{self, DocumentInfo};
use crate::AppState;
use serde::Serialize;
use std::path::PathBuf;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;

#[derive(Serialize, Clone)]
pub struct IngestProgress {
    pub project_id: String,
    pub source: String,
    pub current: usize,
    pub total: usize,
}

#[derive(Serialize, Clone)]
pub struct IngestResult {
    pub project_id: String,
    pub source: String,
    pub chunks: usize,
}

#[derive(Serialize, Clone)]
pub struct IngestError {
    pub project_id: String,
    pub message: String,
}

/// Opens a file picker and returns the selected path (or null if cancelled).
#[tauri::command]
pub fn pick_document(app: AppHandle) -> Option<String> {
    app.dialog()
        .file()
        .add_filter("Documents", &["txt", "md", "markdown", "pdf", "docx"])
        .blocking_pick_file()
        .and_then(|fp| match fp {
            tauri_plugin_dialog::FilePath::Path(p) => Some(p.to_string_lossy().to_string()),
            _ => None,
        })
}

/// Ingests a document: extracts text → chunks → embeds → stores a staged
/// revision, which replaces the active revision only once every chunk is stored.
/// Returns immediately; progress is emitted via `rag:progress` events.
/// Emits `rag:done` on success, `rag:error` on failure.
#[tauri::command]
pub async fn ingest_document(
    state: State<'_, AppState>,
    app: AppHandle,
    path: String,
    project_id: String,
) -> Result<String, String> {
    let (project_id, route) = {
        let conn = state.db.lock().map_err(|error| error.to_string())?;
        crate::db::require_selected_project(&conn, &project_id)?;
        (
            crate::db::selected_project_id(&conn),
            // Refuse before reading the file if its text could not be embedded
            // under the current privacy profile.
            router::authorize_auxiliary(&router::load_settings(&conn))?,
        )
    };
    let path_buf = PathBuf::from(&path);
    let source_file = path_buf
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("document")
        .to_string();

    let write_guard = {
        let conn = state.db.lock().map_err(|error| error.to_string())?;
        crate::db::require_selected_project(&conn, &project_id)?;
        memory::begin_document_import(&conn, &project_id, &source_file)
            .map_err(|error| error.to_string())?
    };
    // Embed with the model recorded in the guard so chunk provenance matches.
    let embedding_model = write_guard.embedding_model().to_string();
    let src = source_file.clone();
    let app_bg = app.clone();

    tokio::spawn(async move {
        let state = app_bg.state::<AppState>();
        let fail = |message: String| {
            // The previous active revision stays searchable; drop staged chunks.
            if let Ok(conn) = state.db.lock() {
                let _ = memory::abandon_document_import(&conn, &write_guard);
            }
            let _ = app_bg.emit(
                "rag:error",
                IngestError {
                    project_id: project_id.clone(),
                    message,
                },
            );
        };

        // Extract text (CPU-bound — spawn_blocking so we don't stall Tokio)
        let text =
            match tokio::task::spawn_blocking(move || crate::rag::extract_text(&path_buf)).await {
                Ok(Ok(t)) => t,
                Ok(Err(e)) => {
                    fail(e.to_string());
                    return;
                }
                Err(_) => {
                    fail("Text extraction task panicked".into());
                    return;
                }
            };

        let content_sha256 = crate::rag::content_sha256(&text);
        let chunks = crate::rag::chunk_text(&text, 450, 80);
        let total = chunks.len();

        if total == 0 {
            fail(format!("{}: no text found", src));
            return;
        }

        let _ = app_bg.emit(
            "rag:progress",
            IngestProgress {
                project_id: project_id.clone(),
                source: src.clone(),
                current: 0,
                total,
            },
        );

        let mut stored = 0usize;
        for (i, chunk) in chunks.iter().enumerate() {
            // Long imports re-check the profile, so switching to private mode
            // stops the remaining text from leaving.
            let current =
                state.db.lock().ok().and_then(|conn| {
                    router::authorize_auxiliary(&router::load_settings(&conn)).ok()
                });
            if current.as_ref() != Some(&route) {
                fail("Import stopped because the AI provider settings changed".into());
                return;
            }
            let emb = match crate::embed::embed_text(&route, &embedding_model, chunk).await {
                Ok(e) => e,
                Err(e) => {
                    fail(format!(
                        "Embedding failed — is '{}' available? Run: ollama pull {}. Error: {}",
                        embedding_model, embedding_model, e
                    ));
                    return;
                }
            };

            // Release the lock before `fail`, which locks again to clean up.
            let stored_chunk = state
                .db
                .lock()
                .map_err(|_| "Document storage lock failed".to_string())
                .and_then(|conn| {
                    memory::store_document_revision_chunk(&conn, &write_guard, i, chunk, &emb)
                        .map_err(|error| error.to_string())
                });
            match stored_chunk {
                Ok(true) => stored += 1,
                Ok(false) => {
                    fail("Import invalidated by deletion or a newer import".into());
                    return;
                }
                Err(message) => {
                    fail(message);
                    return;
                }
            }

            let _ = app_bg.emit(
                "rag:progress",
                IngestProgress {
                    project_id: project_id.clone(),
                    source: src.clone(),
                    current: i + 1,
                    total,
                },
            );
        }

        let activated = state
            .db
            .lock()
            .map_err(|_| "Document storage lock failed".to_string())
            .and_then(|conn| {
                memory::finish_document_import(&conn, &write_guard, Some(&content_sha256))
                    .map_err(|error| error.to_string())
            });
        match activated {
            Ok(true) => {}
            Ok(false) => {
                fail("Import invalidated by deletion or a newer import".into());
                return;
            }
            Err(message) => {
                fail(message);
                return;
            }
        }

        let _ = app_bg.emit(
            "rag:done",
            IngestResult {
                project_id,
                source: src,
                chunks: stored,
            },
        );
    });

    Ok(source_file)
}

#[tauri::command]
pub fn list_documents(state: State<'_, AppState>) -> Vec<DocumentInfo> {
    let conn = match state.db.lock() {
        Ok(c) => c,
        Err(_) => return vec![],
    };
    memory::list_documents(&conn)
}

#[tauri::command]
pub fn delete_document(
    state: State<'_, AppState>,
    source_file: String,
    project_id: String,
) -> Result<(), String> {
    let conn = state.db.lock().map_err(|e| e.to_string())?;
    crate::db::require_selected_project(&conn, &project_id)?;
    memory::delete_document(&conn, &source_file).map_err(|e| e.to_string())
}
