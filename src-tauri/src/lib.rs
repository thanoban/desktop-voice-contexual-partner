// VoicePartner — Local-first voice companion desktop application
// Copyright (C) 2026 thanoban
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the
// GNU Affero General Public License for more details.

mod audio;
mod commands;
mod companion;
mod context;
mod conversation;
mod db;
pub mod domain;
mod embed;
mod llm;
mod mcp;
mod memory;
mod policy;
mod process;
mod rag;
mod safety;
mod summarize;
pub mod telemetry;
mod tts;

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};

// ── App state ─────────────────────────────────────────────────────────────────

pub struct AppState {
    pub db: Mutex<rusqlite::Connection>,
    pub recording: Mutex<Option<ActiveRecording>>,
    pub context: Mutex<SharedContext>,
    pub conversation: Arc<conversation::controller::ConversationController>,
}

pub struct ActiveRecording {
    pub scope_lease: conversation::controller::TurnLease,
    pub stop_flag: Arc<AtomicBool>,
    pub wav_path: PathBuf,
    pub completed: tokio::sync::oneshot::Receiver<Result<(), String>>,
}

#[derive(Default)]
pub struct SharedContext {
    pub window_title: Option<String>,
    pub custom_note: Option<String>,
    pub sharing: bool,
}

// ── Helpers ───────────────────────────────────────────────────────────────────

fn toggle_named_window(app: &AppHandle, label: &str) {
    if let Some(win) = app.get_webview_window(label) {
        if win.is_visible().unwrap_or(false) {
            let _ = win.hide();
        } else {
            let _ = win.show();
            let _ = win.set_focus();
        }
    }
}

fn toggle_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        if win.is_visible().unwrap_or(false) {
            let _ = win.hide();
        } else {
            let _ = win.show();
            let _ = win.set_focus();
        }
    }
}

fn show_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        if !win.is_visible().unwrap_or(true) {
            let _ = win.show();
        }
        let _ = win.set_focus();
    }
}

// ── Entry point ───────────────────────────────────────────────────────────────

pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "voicepartner=info".into()),
        )
        .init();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_shell::init())
        .plugin(commands::integrations::lifecycle_plugin())
        .setup(|app| {
            // ── Database ──────────────────────────────────────────────────────
            let db_path = app
                .path()
                .app_data_dir()
                .expect("Cannot resolve app data dir")
                .join("voicepartner.db");

            if let Some(parent) = db_path.parent() {
                std::fs::create_dir_all(parent)?;
            }

            tracing::info!("Opening database at {:?}", db_path);

            let conn =
                rusqlite::Connection::open(&db_path).expect("Failed to open SQLite database");

            if let Some(copy) =
                db::backup::before_upgrade(&conn, &db_path, db::migrations::LATEST_VERSION)?
            {
                tracing::info!("Database backed up to {:?} before upgrading", copy);
            }
            db::migrations::run(&conn).expect("Database migration failed");
            if let Err(error) = memory::retention::purge_expired(&conn, domain::now_ms()) {
                tracing::warn!("Retention purge failed: {}", error);
            }

            app.manage(AppState {
                db: Mutex::new(conn),
                recording: Mutex::new(None),
                context: Mutex::new(SharedContext::default()),
                conversation: Arc::new(conversation::controller::ConversationController::default()),
            });
            companion::start(app.handle().clone());

            // ── Widget window ─────────────────────────────────────────────────
            tauri::WebviewWindowBuilder::new(
                app,
                "widget",
                tauri::WebviewUrl::App("?widget=1".into()),
            )
            .title("VoicePartner")
            .inner_size(400.0, 58.0)
            .always_on_top(true)
            .decorations(false)
            .transparent(true)
            .resizable(false)
            .skip_taskbar(true)
            .visible(false)
            .build()?;

            // ── System tray ───────────────────────────────────────────────────
            let tray_icon = app
                .default_window_icon()
                .cloned()
                .unwrap_or_else(|| tauri::image::Image::new_owned(vec![0, 0, 0, 0], 1, 1));

            let widget_item =
                MenuItem::with_id(app, "widget", "Show / Hide Widget", true, None::<&str>)?;
            let main_item =
                MenuItem::with_id(app, "main", "Open VoicePartner", true, None::<&str>)?;
            let sep = PredefinedMenuItem::separator(app)?;
            let quit_item =
                MenuItem::with_id(app, "quit", "Quit VoicePartner", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&widget_item, &main_item, &sep, &quit_item])?;

            let _tray = TrayIconBuilder::new()
                .icon(tray_icon)
                .menu(&menu)
                .tooltip("VoicePartner")
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        toggle_named_window(tray.app_handle(), "widget");
                    }
                })
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "widget" => toggle_named_window(app, "widget"),
                    "main" => toggle_window(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .build(app)?;

            // ── Close → hide to tray ──────────────────────────────────────────
            if let Some(window) = app.get_webview_window("main") {
                let win = window.clone();
                window.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        let _ = win.hide();
                    }
                });
            }

            // ── Global PTT shortcut: Alt+Space ────────────────────────────────
            let ptt = Shortcut::new(Some(Modifiers::ALT), Code::Space);
            app.global_shortcut()
                .on_shortcut(ptt, |app_handle, _shortcut, event| {
                    if event.state == ShortcutState::Pressed {
                        show_window(app_handle);
                        // The shortcut opens main; dispatch there once rather than
                        // making both main and the hidden widget toggle recording.
                        let _ = app_handle.emit_to("main", "shortcut:ptt:toggle", ());
                    }
                })?;

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            // Chat
            commands::chat::send_message,
            commands::chat::get_greeting,
            commands::chat::start_new_session,
            commands::chat::stop_speaking,
            commands::chat::get_conversation_snapshot,
            commands::chat::speak_text,
            // Voice (M1)
            commands::voice::start_listening,
            commands::voice::stop_listening,
            commands::voice::get_audio_devices,
            // Context sharing (M1)
            commands::context::get_window_title,
            commands::context::start_sharing_context,
            commands::context::stop_sharing_context,
            commands::context::set_context_note,
            // Memory (M2)
            commands::memory::get_memories,
            commands::memory::get_memory_count,
            commands::memory::delete_memory,
            commands::memory::forget_all,
            // RAG — document ingestion (M3)
            commands::rag::pick_document,
            commands::rag::ingest_document,
            commands::rag::list_documents,
            commands::rag::delete_document,
            // Settings
            commands::settings::get_settings,
            commands::settings::update_setting,
            // Setup / download (M6)
            commands::setup::check_setup,
            commands::setup::pick_file,
            commands::setup::download_tool,
            // Windows SAPI voices
            tts::piper::get_sapi_voices,
            // History
            commands::history::list_sessions,
            commands::history::get_session_turns,
            commands::projects::list_projects,
            commands::projects::create_project,
            commands::projects::select_project,
            // System
            commands::system::get_ollama_status,
            commands::system::get_chat_readiness,
            commands::system::list_models,
            commands::system::expand_to_main,
            commands::system::export_conversation,
            // Retrieval retention (S1.7 / S6.1)
            commands::memory::get_retention_settings,
            commands::memory::set_retention_settings,
            commands::memory::purge_expired_data,
            commands::history::delete_session_history,
            // Providers and routing (S3)
            commands::providers::get_provider_settings,
            commands::providers::set_routing_profile,
            commands::providers::set_active_provider,
            commands::providers::configure_provider,
            commands::providers::set_provider_key,
            commands::providers::clear_provider_key,
            commands::providers::has_provider_key,
            // Integrations: MCP, grants, approvals, activity ledger (S3.3–S3.4)
            commands::integrations::list_mcp_servers,
            commands::integrations::add_mcp_server,
            commands::integrations::remove_mcp_server,
            commands::integrations::connect_mcp_server,
            commands::integrations::disconnect_mcp_server,
            commands::integrations::list_mcp_tools,
            commands::integrations::set_mcp_tool_effect,
            commands::integrations::set_capability_grant,
            commands::integrations::revoke_capability_grant,
            commands::integrations::list_capability_grants,
            commands::integrations::request_tool_approval,
            commands::integrations::approve_tool_approval,
            commands::integrations::deny_tool_approval,
            commands::integrations::list_tool_approvals,
            commands::integrations::invoke_mcp_tool,
            commands::integrations::list_activity_ledger,
        ])
        .run(tauri::generate_context!())
        .expect("Error running VoicePartner");
}

#[allow(dead_code)]
pub fn get_setting_from_handle(app: &AppHandle, key: &str) -> Option<String> {
    let state = app.state::<AppState>();
    let conn = state.db.lock().ok()?;
    db::get_setting(&conn, key)
}
