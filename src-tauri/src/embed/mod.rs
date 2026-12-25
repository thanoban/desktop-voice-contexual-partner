use anyhow::{anyhow, Result};
use serde::Deserialize;

use crate::llm::provider::{error_from_response, read_bounded, redact_transport_error};
use crate::llm::router::AuxiliaryRoute;

/// Default Ollama embedding model. Stored vectors record the model that
/// produced them so retrieval never compares vectors across models.
pub const DEFAULT_MODEL: &str = "nomic-embed-text";
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Deserialize)]
struct EmbedResponse {
    embedding: Vec<f32>,
}

/// Calls Ollama /api/embeddings and returns the embedding vector.
/// The route proves the destination was admitted by the routing profile.
pub async fn embed_text(route: &AuxiliaryRoute, model: &str, text: &str) -> Result<Vec<f32>> {
    route.admit_model(model).map_err(|e| anyhow!(e))?;
    let client = crate::llm::client::build_client()?;
    let resp = client
        .post(route.url("/api/embeddings"))
        .json(&serde_json::json!({ "model": model, "prompt": text }))
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| redact_transport_error("Embedding", e))?;

    if !resp.status().is_success() {
        return Err(error_from_response("Ollama embeddings", resp, None, text).await);
    }

    let body = read_bounded(resp, MAX_RESPONSE_BYTES).await?;
    let data: EmbedResponse =
        serde_json::from_slice(&body).map_err(|_| anyhow!("Embedding response was not valid"))?;
    if data.embedding.is_empty() {
        return Err(anyhow!("Empty embedding returned by model '{}'", model));
    }
    Ok(data.embedding)
}
