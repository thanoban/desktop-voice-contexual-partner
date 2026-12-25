//! Opt-in check-in eligibility. Missed check-ins expire: only the current
//! moment is considered, so nothing accumulates.

use chrono::Timelike;
use rusqlite::Connection;

use crate::db;

/// No private content: notifications can be visible on a lock screen.
pub const MESSAGE: &str = "I'm here if you'd like a short break or a chat. No need to reply.";
pub const MIN_INTERVAL_MINUTES: i64 = 90;
const MAX_INTERVAL_MINUTES: i64 = 24 * 60;
const DEFAULT_QUIET: (u32, u32) = (20 * 60, 9 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckInSettings {
    pub enabled: bool,
    pub interval_minutes: i64,
    /// Local minutes of the day; the range may cross midnight.
    pub quiet: (u32, u32),
    pub paused_until: i64,
    pub focus_mode: bool,
}

/// `HH:MM` to minutes since midnight.
pub fn parse_time(value: &str) -> Option<u32> {
    let (hours, minutes) = value.split_once(':')?;
    if hours.len() != 2 || minutes.len() != 2 {
        return None;
    }
    let (hours, minutes): (u32, u32) = (hours.parse().ok()?, minutes.parse().ok()?);
    (hours < 24 && minutes < 60).then_some(hours * 60 + minutes)
}

pub fn validate(key: &str, value: &str) -> Result<(), String> {
    match key {
        "checkins_enabled" | "silent_mode" if !matches!(value, "true" | "false") => {
            Err("Choose on or off".into())
        }
        "checkin_interval_minutes"
            if !value
                .parse::<i64>()
                .is_ok_and(|v| (MIN_INTERVAL_MINUTES..=MAX_INTERVAL_MINUTES).contains(&v)) =>
        {
            Err(format!(
                "Check-ins can be {MIN_INTERVAL_MINUTES} to {MAX_INTERVAL_MINUTES} minutes apart"
            ))
        }
        "quiet_hours_start" | "quiet_hours_end" if parse_time(value).is_none() => {
            Err("Use a 24-hour time such as 20:00".into())
        }
        "checkins_paused_until" if value.parse::<i64>().is_err() => {
            Err("Invalid pause time".into())
        }
        _ => Ok(()),
    }
}

pub fn load(conn: &Connection) -> CheckInSettings {
    let get = |key: &str| db::get_setting(conn, key).unwrap_or_default();
    CheckInSettings {
        enabled: get("checkins_enabled") == "true",
        interval_minutes: get("checkin_interval_minutes")
            .parse()
            .unwrap_or(MIN_INTERVAL_MINUTES)
            .clamp(MIN_INTERVAL_MINUTES, MAX_INTERVAL_MINUTES),
        quiet: (
            parse_time(&get("quiet_hours_start")).unwrap_or(DEFAULT_QUIET.0),
            parse_time(&get("quiet_hours_end")).unwrap_or(DEFAULT_QUIET.1),
        ),
        paused_until: get("checkins_paused_until").parse().unwrap_or(0),
        focus_mode: get("partner_mode") == "focus",
    }
}

pub fn last_activity(conn: &Connection) -> i64 {
    conn.query_row("SELECT COALESCE(MAX(created_at), 0) FROM turns", [], |r| {
        r.get(0)
    })
    .unwrap_or(0)
}

pub fn local_minute() -> u32 {
    let now = chrono::Local::now();
    now.hour() * 60 + now.minute()
}

fn is_quiet((start, end): (u32, u32), minute: u32) -> bool {
    if start <= end {
        (start..end).contains(&minute)
    } else {
        minute >= start || minute < end
    }
}

pub fn is_due(settings: &CheckInSettings, now: i64, minute: u32, last_contact: i64) -> bool {
    settings.enabled
        && !settings.focus_mode
        && now >= settings.paused_until
        && !is_quiet(settings.quiet, minute)
        && now - last_contact >= settings.interval_minutes * 60_000
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOON: u32 = 12 * 60;
    const HOUR: i64 = 3_600_000;

    fn enabled() -> CheckInSettings {
        CheckInSettings {
            enabled: true,
            interval_minutes: 90,
            quiet: DEFAULT_QUIET,
            paused_until: 0,
            focus_mode: false,
        }
    }

    #[test]
    fn off_by_default_and_unreadable_values_use_safe_defaults() {
        let conn = Connection::open_in_memory().unwrap();
        db::migrations::run(&conn).unwrap();
        assert!(!load(&conn).enabled);
        db::set_setting(&conn, "checkin_interval_minutes", "1").unwrap();
        db::set_setting(&conn, "quiet_hours_start", "late").unwrap();
        let settings = load(&conn);
        assert_eq!(settings.interval_minutes, MIN_INTERVAL_MINUTES);
        assert_eq!(settings.quiet, DEFAULT_QUIET);
    }

    #[test]
    fn suppression_always_wins() {
        assert!(is_due(&enabled(), 10 * HOUR, NOON, 0));
        assert!(!is_due(&enabled(), 10 * HOUR, NOON, 9 * HOUR));
        for minute in [20 * 60, 23 * 60, 0, 8 * 60 + 59] {
            assert!(!is_due(&enabled(), 10 * HOUR, minute, 0));
        }
        assert!(is_due(&enabled(), 10 * HOUR, 9 * 60, 0));
        let off = CheckInSettings {
            enabled: false,
            ..enabled()
        };
        let focus = CheckInSettings {
            focus_mode: true,
            ..enabled()
        };
        let paused = CheckInSettings {
            paused_until: 11 * HOUR,
            ..enabled()
        };
        for settings in [off, focus, paused] {
            assert!(!is_due(&settings, 10 * HOUR, NOON, 0));
        }
    }

    #[test]
    fn settings_values_are_validated() {
        assert!(validate("quiet_hours_start", "20:00").is_ok());
        for bad in ["24:00", "8:00", "ab:cd", ""] {
            assert!(validate("quiet_hours_end", bad).is_err());
        }
        assert!(validate("checkin_interval_minutes", "30").is_err());
        assert!(validate("checkins_enabled", "yes").is_err());
        assert!(validate("companion_name", "anything").is_ok());
    }
}
