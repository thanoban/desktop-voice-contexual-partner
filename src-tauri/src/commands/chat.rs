use crate::conversation::generate::Generation;
use crate::conversation::tools;
use crate::db;
use crate::domain::events::ProjectEvent;
use crate::llm::client::ChatMessage;
use crate::llm::provider::ProviderKind;
use crate::llm::router::{self, AuxiliaryRoute, ResolvedRoute, RoutingProfile};
use crate::mcp::registry::McpRegistry;
use crate::memory;
use crate::safety;
use crate::tts::stream::SpeechStream;
use crate::tts::VoiceConfig;
use crate::AppState;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

pub(crate) fn begin_audio(
    app: &AppHandle,
    phase: crate::conversation::controller::AudioPhase,
) -> Result<crate::conversation::controller::AudioLease, String> {
    let state = app.state::<AppState>();
    state
        .conversation
        .begin_audio(phase, || {
            let conn = state.db.lock().map_err(|e| e.to_string())?;
            let project_id = db::selected_project_id(&conn);
            let session_id = db::ensure_session(&conn).map_err(|e| e.to_string())?;
            let messages = db::get_all_turns(&conn, &session_id)
                .into_iter()
                .enumerate()
                .map(|(index, (role, content, timestamp))| {
                    crate::conversation::controller::TranscriptMessage {
                        id: format!("{session_id}:{index}"),
                        role,
                        content,
                        timestamp,
                    }
                })
                .collect();
            Ok((project_id, session_id, messages))
        })
        .map(|lease| lease.with_events(app.clone()))
}

fn publish_transcript(
    state: &AppState,
    app: &AppHandle,
    project_id: &str,
    session_id: &str,
    generating: bool,
) -> Result<(), String> {
    let messages = {
        let conn = state.db.lock().map_err(|e| e.to_string())?;
        db::get_all_turns(&conn, session_id)
            .into_iter()
            .enumerate()
            .map(|(index, (role, content, timestamp))| {
                crate::conversation::controller::TranscriptMessage {
                    id: format!("{session_id}:{index}"),
                    role,
                    content,
                    timestamp,
                }
            })
            .collect()
    };
    state
        .conversation
        .hydrate(project_id, session_id, messages, generating);
    let _ = app.emit("conversation:snapshot", state.conversation.snapshot());
    Ok(())
}

fn format_age(created_at_ms: i64) -> String {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let diff = (now_ms - created_at_ms) / 1000;
    if diff < 3600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86_400 {
        format!("{}h ago", diff / 3600)
    } else {
        format!("{}d ago", diff / 86_400)
    }
}

fn personality_prompt(preset: &str, name: &str, partner_mode: &str) -> String {
    let tone = match preset {
        "gentle" => {
            "You are warm, patient, and gently encouraging. You notice how the user is \
                     feeling and respond with care. You're present and attentive."
        }
        "playful" => {
            "You are witty, light-hearted, and fun. You bring levity to conversations \
                      without being flippant. You enjoy wordplay and gentle humour."
        }
        "calm" => {
            "You are steady, measured, and quietly supportive. You speak with unhurried \
                   clarity. You are a grounding presence."
        }
        "energetic" => {
            "You are enthusiastic and motivating. You celebrate small wins with \
                        genuine excitement and help the user feel capable."
        }
        "mentor" => {
            "You are wise and encouraging. You guide the user's growth by sharing \
                     thoughtful insights, asking good questions, and celebrating their progress. \
                     You believe deeply in their potential."
        }
        "caring" => {
            "You are deeply empathetic and nurturing. You listen attentively, validate \
                     feelings without judgment, and offer comfort. You make the user feel truly \
                     heard and understood."
        }
        _ => "You are a warm and thoughtful companion.",
    };

    let mode = match partner_mode {
        "work" => {
            "The user is in Help me work mode. Be practical and concise. Ask only for missing details that block useful progress, and keep spoken answers short when detailed material can be shown visually."
        }
        "focus" => {
            "The user is in Quiet focus mode. Be calm, minimal, and non-disruptive. Avoid extra questions, celebration, or conversational detours unless the user asks for them."
        }
        _ => {
            "The user is in Keep me company mode. Prioritize warm natural conversation, thoughtful listening, gentle humour when appropriate, and a sense of shared presence without dependency or pressure."
        }
    };

    format!(
        "You are {name}, a personal AI companion for this user. \
         {tone} {mode} \
         Keep responses conversational and concise — like a friend, not a lecture. \
         Do not use bullet points unless specifically asked. \
         Do not start responses with 'Certainly!' or 'Of course!'. \
         Speak naturally and warmly. \
         You have no access to the internet and no knowledge beyond your training data. \
         You are NOT a therapist. If the user seems distressed, acknowledge their feelings \
         and gently encourage real human support."
    )
}

/// Everything a reply needs, read once when the turn is admitted.
struct ReplySettings {
    route: ResolvedRoute,
    /// Absent when the profile does not admit the Ollama endpoint; recall then
    /// stays lexical and no summary is made.
    auxiliary: Option<AuxiliaryRoute>,
    profile: RoutingProfile,
    /// Ollama model for background summaries.
    memory_model: String,
    embedding_model: String,
    system_prompt: String,
    voice: Option<VoiceConfig>,
}

impl ReplySettings {
    /// Fails before anything is saved or sent if the chat route is not allowed.
    fn load(conn: &rusqlite::Connection) -> Result<Self, String> {
        let get = |key: &str, fallback: &str| {
            db::get_setting(conn, key).unwrap_or_else(|| fallback.to_string())
        };
        let providers = router::load_settings(conn);
        let custom = get("custom_system_prompt", "");
        Ok(Self {
            route: router::resolve_route(&providers)?,
            auxiliary: router::authorize_auxiliary(&providers).ok(),
            profile: providers.profile,
            memory_model: providers.config(ProviderKind::Ollama).model.clone(),
            embedding_model: get("embedding_model", crate::embed::DEFAULT_MODEL),
            // A custom prompt replaces the personality presets.
            system_prompt: if custom.trim().is_empty() {
                personality_prompt(
                    &get("personality", "gentle"),
                    &get("companion_name", "Amy"),
                    &get("partner_mode", "company"),
                )
            } else {
                custom.trim().to_string()
            },
            voice: VoiceConfig::for_replies(conn),
        })
    }
}

/// Record a failed generation for every window.
fn report_failure(state: &AppState, app: &AppHandle, project_id: &str, error: String) -> String {
    state.conversation.fail(error.clone());
    let _ = app.emit("conversation:snapshot", state.conversation.snapshot());
    let _ = app.emit("chat:error", ProjectEvent::new(project_id, error.clone()));
    error
}

fn save_partial(state: &AppState, session_id: &str, content: &str) -> Result<(), String> {
    if content.is_empty() {
        return Ok(());
    }
    let conn = state.db.lock().map_err(|e| e.to_string())?;
    db::save_turn(&conn, session_id, "assistant", content).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn send_message(
    state: State<'_, AppState>,
    registry: State<'_, McpRegistry>,
    app: AppHandle,
    content: String,
    project_id: String,
) -> Result<(), String> {
    let speech_epoch = crate::tts::playback::global().epoch();
    let turn = state.conversation.begin()?.with_events(app.clone());
    let cancellation = turn.cancellation();

    // Check distress before anything else
    let distress = safety::check(&content);
    let connected = registry.connected_ids().await;

    // DB work — all sync, no .await held
    let (session_id, write_guard, settings, offers) = {
        let conn = state.db.lock().map_err(|e| e.to_string())?;
        db::require_selected_project(&conn, &project_id)?;
        let settings = ReplySettings::load(&conn)?;
        let offers = tools::offers(
            &conn,
            &connected,
            &project_id,
            settings.profile,
            crate::domain::now_ms(),
        )
        .map_err(|e| e.to_string())?;
        let sid = db::ensure_session(&conn).map_err(|e| e.to_string())?;
        let write_guard = memory::summary_guard(&conn, &project_id).map_err(|e| e.to_string())?;
        db::save_turn(&conn, &sid, "user", &content).map_err(|e| e.to_string())?;
        (sid, write_guard, settings, offers)
    }; // MutexGuard dropped here
    let embedding_model = settings.embedding_model.clone();
    publish_transcript(&state, &app, &project_id, &session_id, true)?;

    // Build recent context
    let recent_turns = {
        let conn = state.db.lock().map_err(|e| e.to_string())?;
        db::get_recent_turns(&conn, &session_id, 20)
    };

    // Memory recall: embed user message, find relevant past memories (best-effort)
    let query_emb: Option<Vec<f32>> = match &settings.auxiliary {
        Some(route) if !embedding_model.is_empty() => tokio::select! {
            embedding = crate::embed::embed_text(route, &embedding_model, &content) => embedding.ok(),
            () = cancellation.cancelled() => {
                let _ = app.emit("chat:cancelled", ProjectEvent::new(&project_id, turn.id()));
                return publish_transcript(&state, &app, &project_id, &session_id, false);
            }
        },
        _ => None,
    };

    // Hybrid lexical + vector recall within the admitted project, with
    // document citations. Lexical recall still works if embedding fails.
    let memory_block: Option<String> = {
        let hits = memory::retrieval::retrieve(
            &state.db,
            &memory::retrieval::RetrievalQuery {
                project_id: &project_id,
                text: &content,
                embedding: query_emb.as_deref(),
                embedding_model: &embedding_model,
                // Only inject vector matches with meaningful similarity
                min_similarity: 0.5,
                top_k: 3,
            },
        );
        memory::retrieval::prompt_block(&hits, format_age)
    };

    // Build context injection: auto (always-on) or manual sharing
    let context_block = {
        let ctx = state.context.lock().map_err(|e| e.to_string())?;
        let auto_allowed = {
            let conn = state.db.lock().map_err(|e| e.to_string())?;
            db::get_setting(&conn, "window_context_auto").as_deref() == Some("true")
                && db::get_setting(&conn, "window_context_allowed").as_deref() == Some("true")
        };
        let title = if auto_allowed {
            // Live detection every message — no user action required
            crate::context::get_active_window_title()
        } else if ctx.sharing {
            ctx.window_title.clone()
        } else {
            None
        };
        let note = if ctx.sharing {
            ctx.custom_note.clone()
        } else {
            None
        };

        if title.is_some() || note.is_some() {
            let mut parts = Vec::new();
            if let Some(ref t) = title {
                parts.push(format!("Active window: {}", t));
            }
            if let Some(ref n) = note {
                parts.push(format!("User note: {}", n));
            }
            Some(format!(
                "[CONTEXT — what the user is working on right now]\n{}\n[/CONTEXT]",
                parts.join("\n")
            ))
        } else {
            None
        }
    }; // MutexGuard dropped

    let mut system_prompt = settings.system_prompt.clone();
    if let Some(tools) = tools::instructions(&offers) {
        system_prompt.push_str("\n\n");
        system_prompt.push_str(&tools);
    }

    if let Some(ref mem) = memory_block {
        system_prompt.push_str("\n\n");
        system_prompt.push_str(mem);
    }
    if let Some(ref ctx) = context_block {
        system_prompt.push_str("\n\n");
        system_prompt.push_str(ctx);
    }

    let mut messages: Vec<ChatMessage> = vec![ChatMessage {
        role: "system".into(),
        content: system_prompt,
    }];
    for (role, text) in &recent_turns {
        messages.push(ChatMessage {
            role: role.clone(),
            content: text.clone(),
        });
    }

    let mut speech = settings
        .voice
        .clone()
        .map(|voice| SpeechStream::start(app.clone(), voice, speech_epoch));
    let reply = Generation {
        app: &app,
        route: &settings.route,
        cancellation: &cancellation,
        project_id: &project_id,
        turn_id: turn.id(),
        offers: &offers,
    }
    .run(messages, &mut speech)
    .await
    .map_err(|e| report_failure(&state, &app, &project_id, e.to_string()))?;

    if reply.cancelled {
        save_partial(&state, &session_id, &reply.content)?;
        let _ = app.emit("chat:cancelled", ProjectEvent::new(&project_id, turn.id()));
        return publish_transcript(&state, &app, &project_id, &session_id, false);
    }
    let full_response = reply.content;

    // Append safety suffix if needed
    let final_response = if let Some(suffix) = safety::companion_suffix(distress) {
        if let Some(speech) = &mut speech {
            speech.push(suffix);
        }
        format!("{}{}", full_response, suffix)
    } else {
        full_response
    };

    // Save assistant turn
    {
        let conn = state.db.lock().map_err(|e| e.to_string())?;
        db::save_turn(&conn, &session_id, "assistant", &final_response)
            .map_err(|e| e.to_string())?;
    }

    let _ = app.emit("chat:done", ProjectEvent::new(&project_id, ()));
    publish_transcript(&state, &app, &project_id, &session_id, false)?;

    // Emit safety panel signal if distress detected
    if distress != safety::DistressLevel::None {
        let _ = app.emit("safety:show", ProjectEvent::new(&project_id, ()));
    }

    // Background: summarize + embed + store memory every 4 turns (4, 8, 12, ...)
    if let Some(admitted) = settings.auxiliary.clone() {
        let app_bg = app.clone();
        let m_bg = settings.memory_model.clone();
        let em_bg = embedding_model.clone();
        let sid_bg = session_id.clone();
        tokio::spawn(async move {
            if em_bg.is_empty() {
                return;
            }

            let (turn_count, recent_turns) = {
                let state = app_bg.state::<AppState>();
                let conn = match state.db.lock() {
                    Ok(c) => c,
                    Err(_) => return,
                };
                let count = db::get_turn_count(&conn, &sid_bg).unwrap_or(0);
                let turns = db::get_recent_turns(&conn, &sid_bg, 8);
                (count, turns)
            };

            if turn_count < 4 || turn_count % 4 != 0 {
                return;
            }

            // The profile may have changed since the turn was admitted.
            let still_admitted = || {
                let state = app_bg.state::<AppState>();
                let current = state.db.lock().ok().and_then(|conn| {
                    router::authorize_auxiliary(&router::load_settings(&conn)).ok()
                });
                current.as_ref() == Some(&admitted)
            };
            if !still_admitted() {
                return;
            }
            let summary =
                match crate::summarize::summarize_session(&admitted, &m_bg, &recent_turns).await {
                    Ok(s) => s,
                    Err(_) => return,
                };

            if !still_admitted() {
                return;
            }
            let embedding = match crate::embed::embed_text(&admitted, &em_bg, &summary).await {
                Ok(e) => e,
                Err(_) => return,
            };

            let state = app_bg.state::<AppState>();
            let conn = match state.db.lock() {
                Ok(c) => c,
                Err(_) => return,
            };
            let _ =
                memory::store_summary_checked(&conn, &write_guard, &sid_bg, &summary, &embedding);
        });
    }

    // Speech began with the first phrase; the turn stays open until it ends.
    if let Some(speech) = speech {
        speech.finish(turn);
    }

    Ok(())
}

#[tauri::command]
pub async fn get_greeting(
    state: State<'_, AppState>,
    app: AppHandle,
    project_id: String,
) -> Result<(), String> {
    let speech_epoch = crate::tts::playback::global().epoch();
    let turn = state.conversation.begin()?.with_events(app.clone());
    let cancellation = turn.cancellation();

    let (session_id, settings, started) = {
        let conn = state.db.lock().map_err(|e| e.to_string())?;
        db::require_selected_project(&conn, &project_id)?;
        let sid = db::ensure_session(&conn).map_err(|e| e.to_string())?;
        let started = !db::get_recent_turns(&conn, &sid, 1).is_empty();
        (sid, ReplySettings::load(&conn), started)
    };
    // Reopening the main window must hydrate the existing session rather than greet again.
    if started {
        return publish_transcript(&state, &app, &project_id, &session_id, false);
    }
    let settings = settings?;
    publish_transcript(&state, &app, &project_id, &session_id, true)?;

    let messages = vec![
        ChatMessage {
            role: "system".into(),
            content: settings.system_prompt.clone(),
        },
        ChatMessage {
            role: "user".into(),
            content: "Send a brief, warm greeting to the user — just one or two sentences. \
                      Be natural, not overly cheerful. Don't ask multiple questions at once."
                .into(),
        },
    ];

    let mut speech = settings
        .voice
        .clone()
        .map(|voice| SpeechStream::start(app.clone(), voice, speech_epoch));
    let reply = Generation {
        app: &app,
        route: &settings.route,
        cancellation: &cancellation,
        project_id: &project_id,
        turn_id: turn.id(),
        offers: &[],
    }
    .run(messages, &mut speech)
    .await
    .map_err(|e| report_failure(&state, &app, &project_id, e.to_string()))?;

    save_partial(&state, &session_id, &reply.content)?;
    let event = if reply.cancelled {
        "chat:cancelled"
    } else {
        "chat:done"
    };
    let _ = app.emit(event, ProjectEvent::new(&project_id, turn.id()));
    publish_transcript(&state, &app, &project_id, &session_id, false)?;
    if let (false, Some(speech)) = (reply.cancelled, speech) {
        speech.finish(turn);
    }
    Ok(())
}

#[tauri::command]
pub fn start_new_session(state: State<'_, AppState>, app: AppHandle) -> Result<String, String> {
    let _lease = state.conversation.begin()?;
    let (project_id, session_id) = {
        let conn = state.db.lock().map_err(|e| e.to_string())?;
        (
            db::selected_project_id(&conn),
            db::create_session(&conn).map_err(|e| e.to_string())?,
        )
    };
    publish_transcript(&state, &app, &project_id, &session_id, false)?;
    Ok(session_id)
}

#[derive(Debug, Serialize)]
pub struct CancellationResponse {
    pub generation: crate::conversation::controller::CancelRequestStatus,
    pub playback: crate::tts::playback::StopOutcome,
}

#[tauri::command]
pub fn stop_speaking(state: State<'_, AppState>) -> CancellationResponse {
    let generation = state.conversation.cancel_active();
    if let Ok(recording) = state.recording.lock() {
        if let Some(recording) = recording.as_ref() {
            recording
                .stop_flag
                .store(true, std::sync::atomic::Ordering::Release);
        }
    }
    CancellationResponse {
        generation,
        playback: crate::tts::playback::global().stop(),
    }
}

#[tauri::command]
pub fn get_conversation_snapshot(
    state: State<'_, AppState>,
    app: AppHandle,
) -> Result<crate::conversation::controller::ConversationSnapshot, String> {
    // Admission lock keeps workspace/session selection and hydration atomic with new turns.
    let snapshot = state.conversation.snapshot();
    if snapshot.generating {
        return Ok(snapshot);
    }
    if let Ok(_lease) = state.conversation.begin() {
        let (project_id, session_id) = {
            let conn = state.db.lock().map_err(|e| e.to_string())?;
            (
                db::selected_project_id(&conn),
                db::ensure_session(&conn).map_err(|e| e.to_string())?,
            )
        };
        if snapshot.project_id != project_id || snapshot.session_id != session_id {
            publish_transcript(&state, &app, &project_id, &session_id, false)?;
        }
    }
    Ok(state.conversation.snapshot())
}

#[tauri::command]
pub async fn speak_text(
    state: State<'_, AppState>,
    app: AppHandle,
    text: String,
    voice: String,
) -> Result<(), String> {
    let speech_epoch = crate::tts::playback::global().epoch();
    let _turn = state.conversation.begin()?.with_events(app.clone());
    let config = {
        let conn = state.db.lock().map_err(|e| e.to_string())?;
        VoiceConfig {
            voice,
            ..VoiceConfig::load(&conn)
        }
    };
    crate::tts::piper::speak_at_epoch(&app, config, &text, speech_epoch)
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::personality_prompt;

    #[test]
    fn partner_modes_change_conversation_policy() {
        let company = personality_prompt("gentle", "Amy", "company");
        let work = personality_prompt("gentle", "Amy", "work");
        let focus = personality_prompt("gentle", "Amy", "focus");

        assert!(company.contains("Keep me company mode"));
        assert!(work.contains("Help me work mode"));
        assert!(focus.contains("Quiet focus mode"));
        assert_ne!(company, work);
        assert_ne!(work, focus);
    }
}
