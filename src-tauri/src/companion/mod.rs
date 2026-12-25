//! Considerate background behaviour: opt-in check-ins and periodic retention.

pub mod checkins;

use std::time::Duration;

use tauri::{AppHandle, Manager};
use tauri_plugin_notification::NotificationExt;

use crate::AppState;

const TICK: Duration = Duration::from_secs(60);
const TICKS_PER_PURGE: u64 = 60;

/// One background loop for the life of the app.
pub fn start(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut tick: u64 = 0;
        let mut last_check_in = crate::domain::now_ms();
        loop {
            tokio::time::sleep(TICK).await;
            tick += 1;
            let state = app.state::<AppState>();
            if tick.is_multiple_of(TICKS_PER_PURGE) {
                if let Ok(conn) = state.db.lock() {
                    if let Err(error) =
                        crate::memory::retention::purge_expired(&conn, crate::domain::now_ms())
                    {
                        tracing::warn!("Retention purge failed: {error}");
                    }
                }
            }
            if let Some(name) = check_in_due(&state, last_check_in) {
                last_check_in = crate::domain::now_ms();
                let _ = app
                    .notification()
                    .builder()
                    .title(name)
                    .body(checkins::MESSAGE)
                    .show();
            }
        }
    });
}

fn check_in_due(state: &AppState, last_check_in: i64) -> Option<String> {
    // An active turn, recording or playback always wins.
    state
        .conversation
        .while_idle(|| {
            let conn = state.db.lock().map_err(|e| e.to_string())?;
            let settings = checkins::load(&conn);
            let now = crate::domain::now_ms();
            let due = checkins::is_due(
                &settings,
                now,
                checkins::local_minute(),
                last_check_in.max(checkins::last_activity(&conn)),
            );
            Ok(due.then(|| {
                crate::db::get_setting(&conn, "companion_name").unwrap_or_else(|| "Amy".into())
            }))
        })
        .ok()
        .flatten()
}
