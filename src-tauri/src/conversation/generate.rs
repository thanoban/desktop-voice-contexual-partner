//! Generates one reply: streams visible text to the conversation and to speech,
//! and runs any tool the model proposes through the permission policy.

use tauri::{AppHandle, Emitter, Manager};

use super::controller::CancellationToken;
use super::tools::{self, ApprovalPrompt, ToolGate, ToolOffer};
use crate::commands::integrations::{self, InvokeOutcome, ToolCallInput};
use crate::domain::events::ProjectEvent;
use crate::llm::client::ChatMessage;
use crate::llm::provider::StreamChatResult;
use crate::llm::router::{self, ResolvedRoute};
use crate::mcp::registry::McpRegistry;
use crate::tts::stream::SpeechStream;
use crate::AppState;

pub struct Generation<'a> {
    pub app: &'a AppHandle,
    pub route: &'a ResolvedRoute,
    pub cancellation: &'a CancellationToken,
    pub project_id: &'a str,
    pub turn_id: &'a str,
    pub offers: &'a [ToolOffer],
}

impl Generation<'_> {
    pub async fn run(
        &self,
        mut messages: Vec<ChatMessage>,
        speech: &mut Option<SpeechStream>,
    ) -> anyhow::Result<StreamChatResult> {
        let timer = crate::telemetry::timing::StageTimer::start("generation");
        let result = self.rounds(&mut messages, speech).await;
        let timing = timer.finish();
        tracing::info!(
            stage = timing.stage.as_str(),
            duration_ms = timing.duration_ms,
            outcome = match &result {
                Err(_) => "failed",
                Ok(reply) if reply.cancelled => "cancelled",
                Ok(_) => "completed",
            },
            "voice stage elapsed"
        );
        result
    }

    async fn rounds(
        &self,
        messages: &mut Vec<ChatMessage>,
        speech: &mut Option<SpeechStream>,
    ) -> anyhow::Result<StreamChatResult> {
        let mut visible = String::new();
        for round in 0..=tools::MAX_ROUNDS {
            let mut gate = ToolGate::new(!self.offers.is_empty());
            let reply = router::stream_chat(
                self.route,
                messages,
                self.cancellation,
                &mut |token: &str| self.show(&gate.push(token), &mut visible, speech),
            )
            .await?;
            let (rest, call) = gate.finish();
            self.show(&rest, &mut visible, speech);
            if reply.cancelled {
                return Ok(StreamChatResult::cancelled(visible));
            }
            let Some(call) = call else {
                return Ok(StreamChatResult::completed(visible));
            };
            if round == tools::MAX_ROUNDS {
                self.show(
                    "\n\nI stopped there because I reached the tool limit for one reply.",
                    &mut visible,
                    speech,
                );
                break;
            }
            let outcome = match tools::parse_call(&call, self.offers, self.project_id) {
                Ok(input) => tokio::select! {
                    outcome = self.invoke(input) => outcome,
                    () = self.cancellation.cancelled() => {
                        return Ok(StreamChatResult::cancelled(visible));
                    }
                },
                Err(message) => Err(message),
            };
            messages.push(ChatMessage {
                role: "assistant".into(),
                content: reply.content,
            });
            messages.push(ChatMessage {
                role: "user".into(),
                content: tools::describe(&outcome),
            });
            if !visible.is_empty() && !visible.ends_with('\n') {
                self.show("\n\n", &mut visible, speech);
            }
        }
        Ok(StreamChatResult::completed(visible))
    }

    fn show(&self, text: &str, visible: &mut String, speech: &mut Option<SpeechStream>) {
        if text.is_empty() {
            return;
        }
        visible.push_str(text);
        let state = self.app.state::<AppState>();
        state.conversation.append(self.turn_id, text);
        let _ = self
            .app
            .emit("conversation:snapshot", state.conversation.snapshot());
        let _ = self
            .app
            .emit("chat:token", ProjectEvent::new(self.project_id, text));
        if let Some(speech) = speech {
            speech.push(text);
        }
    }

    async fn invoke(&self, input: ToolCallInput) -> Result<InvokeOutcome, String> {
        let app = self.app.clone();
        let call = input.clone();
        // A dispatched call runs to its observed outcome even if the reply is
        // cancelled, so the ledger and the connection stay truthful.
        let outcome = tokio::spawn(async move {
            let state = app.state::<AppState>();
            let registry = app.state::<McpRegistry>();
            integrations::invoke_tool(&state.db, &registry, &call, &[]).await
        })
        .await
        .map_err(|_| "The tool call ended unexpectedly".to_string())?;
        if let Ok(InvokeOutcome::ApprovalRequired { approval }) = &outcome {
            let prompt = ApprovalPrompt {
                approval: approval.clone(),
                request: input,
            };
            let _ = self.app.emit_to(
                "main",
                "tool:approval",
                ProjectEvent::new(self.project_id, prompt),
            );
        }
        outcome
    }
}
