use crate::llm::client::{self, OllamaModel};
use crate::llm::credentials::SystemCredentialStore;
use crate::llm::provider::{Locality, ProviderKind};
use crate::llm::router;
use crate::AppState;
use serde::Serialize;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;

#[derive(Debug, Serialize)]
pub struct OllamaStatus {
    pub connected: bool,
    pub models: Vec<OllamaStatusModel>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct OllamaStatusModel {
    pub name: String,
    pub size: u64,
    pub modified_at: String,
}

impl From<OllamaModel> for OllamaStatusModel {
    fn from(m: OllamaModel) -> Self {
        Self {
            name: m.name,
            size: m.size.unwrap_or(0),
            modified_at: m.modified_at.unwrap_or_default(),
        }
    }
}

type Admission = Result<router::AuxiliaryRoute, String>;

fn ollama_route(state: &AppState) -> Result<Admission, String> {
    let conn = state.db.lock().map_err(|e| e.to_string())?;
    Ok(router::authorize_auxiliary(&router::load_settings(&conn)))
}

/// Whether the selected chat provider can take a message now.
#[derive(Debug, Serialize)]
pub struct ChatReadiness {
    pub ready: bool,
    pub provider: Option<ProviderKind>,
    pub provider_label: String,
    pub model: String,
    pub host: String,
    pub locality: Option<Locality>,
    /// What to do when not ready.
    pub message: Option<String>,
}

fn readiness_problem(model: &str, installed: anyhow::Result<Vec<OllamaModel>>) -> Option<String> {
    let latest = format!("{model}:latest");
    match installed {
        Err(_) => Some("Ollama is not running. Start it and it will connect automatically.".into()),
        Ok(models) if models.iter().any(|m| m.name == model || m.name == latest) => None,
        Ok(_) => Some(format!(
            "Ollama does not have the model '{model}'. Choose another in Settings or run: ollama pull {model}"
        )),
    }
}

/// Remote providers are only checked for configuration: probing them every few
/// seconds would contact a third party without the user having sent anything.
#[tauri::command]
pub async fn get_chat_readiness(state: State<'_, AppState>) -> Result<ChatReadiness, String> {
    let resolved = {
        let conn = state.db.lock().map_err(|e| e.to_string())?;
        let settings = router::load_settings(&conn);
        router::resolve_route(&settings).map_err(|message| (settings.active, message))
    };
    let route = match resolved {
        Ok(route) => route,
        Err((provider, message)) => {
            return Ok(ChatReadiness {
                ready: false,
                provider,
                provider_label: provider.map(ProviderKind::label).unwrap_or("AI").into(),
                model: String::new(),
                host: String::new(),
                locality: None,
                message: Some(message),
            })
        }
    };
    let message = match route.kind {
        ProviderKind::Ollama => {
            readiness_problem(&route.model, client::list_models(&route.base_url).await)
        }
        _ => router::load_api_key(&route, &SystemCredentialStore).err(),
    };
    Ok(ChatReadiness {
        ready: message.is_none(),
        provider: Some(route.kind),
        provider_label: route.kind.label().into(),
        model: route.model,
        host: route.destination.host,
        locality: Some(route.destination.locality),
        message,
    })
}

#[tauri::command]
pub async fn get_ollama_status(state: State<'_, AppState>) -> Result<OllamaStatus, String> {
    let route = ollama_route(&state)?;
    let listed = match &route {
        Ok(route) => client::list_models(&route.url("")).await,
        // The routing profile also covers status checks.
        Err(blocked) => Err(anyhow::anyhow!(blocked.clone())),
    };

    match listed {
        Ok(models) => Ok(OllamaStatus {
            connected: true,
            models: models.into_iter().map(Into::into).collect(),
            error: None,
        }),
        Err(e) => Ok(OllamaStatus {
            connected: false,
            models: vec![],
            error: Some(e.to_string()),
        }),
    }
}

#[tauri::command]
pub async fn list_models(state: State<'_, AppState>) -> Result<Vec<OllamaStatusModel>, String> {
    client::list_models(&ollama_route(&state)??.url(""))
        .await
        .map(|v| v.into_iter().map(Into::into).collect())
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn expand_to_main(app: AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.set_focus();
    }
}

/// Show a save-file dialog and write `content` to the chosen path.
/// Returns silently if the user cancels.
#[tauri::command]
pub fn export_conversation(
    app: AppHandle,
    content: String,
    filename: String,
) -> Result<(), String> {
    let result = app
        .dialog()
        .file()
        .set_file_name(&filename)
        .blocking_save_file();

    match result {
        Some(tauri_plugin_dialog::FilePath::Path(p)) => {
            std::fs::write(&p, content).map_err(|e| e.to_string())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readiness_requires_a_running_server_with_the_chosen_model() {
        let installed = |name: &str| {
            Ok(vec![OllamaModel {
                name: name.into(),
                size: None,
                modified_at: None,
            }])
        };
        assert!(readiness_problem("llama3.2", installed("llama3.2:latest")).is_none());
        assert!(readiness_problem("a:7b", installed("a:7b")).is_none());
        assert!(readiness_problem("a:7b", installed("b:7b"))
            .unwrap()
            .contains("ollama pull a:7b"));
        assert!(readiness_problem("a", Err(anyhow::anyhow!("refused")))
            .unwrap()
            .contains("not running"));
    }
}
