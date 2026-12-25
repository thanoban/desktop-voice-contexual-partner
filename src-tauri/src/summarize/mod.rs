use anyhow::{anyhow, Result};
use serde::Deserialize;

use crate::llm::provider::{error_from_response, read_bounded, redact_transport_error};
use crate::llm::router::AuxiliaryRoute;

const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

#[derive(Deserialize)]
struct OllamaResponse {
    message: OllamaMessage,
}

#[derive(Deserialize)]
struct OllamaMessage {
    content: String,
}

/// Asks Ollama (non-streaming) to produce a 2-3 sentence memory summary
/// of recent conversation turns.
pub async fn summarize_session(
    route: &AuxiliaryRoute,
    model: &str,
    turns: &[(String, String)],
) -> Result<String> {
    route.admit_model(model).map_err(|e| anyhow!(e))?;
    if turns.is_empty() {
        return Err(anyhow!("No turns to summarize"));
    }

    let transcript = turns
        .iter()
        .map(|(role, content)| format!("{}: {}", role, content))
        .collect::<Vec<_>>()
        .join("\n");

    let user_prompt = format!(
        "Summarize this conversation in 2-3 sentences. Capture:\n\
         - What the user was working on or thinking about\n\
         - Any important personal facts, preferences, or decisions shared\n\
         - Their emotional state if it was notable\n\
         Write in third person about \"the user\". Be specific.\n\n\
         Conversation:\n{}",
        transcript
    );

    let client = crate::llm::client::build_client()?;

    let resp = client
        .post(route.url("/api/chat"))
        .json(&serde_json::json!({
            "model": model,
            "stream": false,
            "messages": [
                {
                    "role": "system",
                    "content": "You extract precise, factual memory summaries from conversations. \
                                Never invent details not present in the transcript."
                },
                { "role": "user", "content": user_prompt }
            ]
        }))
        .timeout(std::time::Duration::from_secs(60))
        .send()
        .await
        .map_err(|e| redact_transport_error("Summary", e))?;

    if !resp.status().is_success() {
        return Err(error_from_response("Ollama summary", resp, None, &transcript).await);
    }

    let body = read_bounded(resp, MAX_RESPONSE_BYTES).await?;
    let data: OllamaResponse =
        serde_json::from_slice(&body).map_err(|_| anyhow!("Summary response was not valid"))?;

    let summary = data.message.content.trim().to_string();
    if summary.is_empty() {
        return Err(anyhow!("Empty summary returned"));
    }

    Ok(summary)
}
