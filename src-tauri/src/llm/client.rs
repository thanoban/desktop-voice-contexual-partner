use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Deserialize)]
pub struct OllamaModel {
    pub name: String,
    pub size: Option<u64>,
    pub modified_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OllamaTagsResponse {
    models: Vec<OllamaModel>,
}

pub async fn list_models(endpoint: &str) -> Result<Vec<OllamaModel>> {
    let client = build_client()?;
    let url = format!("{}/api/tags", endpoint.trim_end_matches('/'));
    let resp = client
        .get(&url)
        .timeout(std::time::Duration::from_secs(5))
        .send()
        .await
        .map_err(|e| anyhow!("Cannot reach Ollama at {}: {}", endpoint, e))?;

    if !resp.status().is_success() {
        return Err(anyhow!("Ollama returned HTTP {}", resp.status()));
    }
    let body = super::provider::read_bounded(resp, 4 * 1024 * 1024).await?;
    let tags: OllamaTagsResponse =
        serde_json::from_slice(&body).map_err(|_| anyhow!("Ollama model list was not valid"))?;
    Ok(tags.models)
}

/// Client for the Ollama endpoint. Redirects are refused so a server cannot
/// forward private text to another destination, and system proxies are ignored
/// because they would receive the plaintext request.
pub(crate) fn build_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .map_err(|e| anyhow!("HTTP client build failed: {}", e))
}
