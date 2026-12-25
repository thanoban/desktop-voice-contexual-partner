pub mod kokoro;
pub mod piper;
pub mod playback;
pub mod speakable;
pub mod stream;

use anyhow::Result;
use std::path::{Path, PathBuf};
use std::process::Command;
use tauri::Emitter;

/// Voice settings captured when a turn is admitted.
#[derive(Debug, Clone)]
pub struct VoiceConfig {
    pub voice: String,
    pub piper_binary: String,
    pub kokoro_model: String,
    pub kokoro_voices: String,
    /// Length scale: above 1.0 is slower, matching the Settings slider.
    pub speed: f32,
    pub expressiveness: f32,
}

impl VoiceConfig {
    pub fn load(conn: &rusqlite::Connection) -> Self {
        let get = |key: &str| crate::db::get_setting(conn, key);
        let number = |key: &str, fallback: f32| {
            get(key)
                .and_then(|value| value.parse::<f32>().ok())
                .filter(|value| value.is_finite())
                .unwrap_or(fallback)
        };
        Self {
            voice: get("piper_voice").unwrap_or_else(|| "en_US-amy-medium".into()),
            piper_binary: get("piper_binary").unwrap_or_default(),
            kokoro_model: get("kokoro_model").unwrap_or_default(),
            kokoro_voices: get("kokoro_voices").unwrap_or_default(),
            speed: number("voice_speed", 1.0).clamp(0.5, 2.0),
            expressiveness: number("voice_expressiveness", 0.667).clamp(0.0, 1.0),
        }
    }

    /// Voice for automatic replies; `None` in silent mode or with no voice.
    pub fn for_replies(conn: &rusqlite::Connection) -> Option<Self> {
        let silent = crate::db::get_setting(conn, "silent_mode").as_deref() == Some("true");
        let config = Self::load(conn);
        (!silent && !config.voice.is_empty()).then_some(config)
    }

    /// Blocking. Returns `Ok(None)` when speech was cancelled.
    pub(crate) fn synthesize(&self, text: &str, epoch: u64) -> Result<Option<SpeechFile>> {
        let file = SpeechFile(temp_wav_path());
        let command = if let Some(name) = self.voice.strip_prefix("sapi:") {
            piper::sapi_command(name, self.speed, &file.0)?
        } else if let Some(id) = self.voice.strip_prefix("kokoro:") {
            kokoro::command(self, id, &file.0)?
        } else {
            piper::command(self, &file.0)?
        };
        // Text always travels through stdin, never through a command line.
        Ok(run_synthesis(command, Some(text.as_bytes()), epoch)?.map(|_| file))
    }
}

pub(crate) struct SpeechActivity {
    _audio: crate::conversation::controller::AudioLease,
    app: tauri::AppHandle,
    timer: Option<crate::telemetry::timing::StageTimer>,
}

impl SpeechActivity {
    pub fn begin(app: &tauri::AppHandle) -> Result<Self> {
        let audio = crate::commands::chat::begin_audio(
            app,
            crate::conversation::controller::AudioPhase::Speaking,
        )
        .map_err(anyhow::Error::msg)?;
        let _ = app.emit("tts:start", ());
        Ok(Self {
            _audio: audio,
            app: app.clone(),
            timer: Some(crate::telemetry::timing::StageTimer::start(
                "speech_activity",
            )),
        })
    }
}

impl Drop for SpeechActivity {
    fn drop(&mut self) {
        if let Some(timer) = self.timer.take() {
            let timing = timer.finish();
            tracing::info!(
                stage = timing.stage.as_str(),
                duration_ms = timing.duration_ms,
                "voice stage ended"
            );
        }
        let _ = self.app.emit("tts:end", ());
    }
}

pub(crate) struct SpeechFile(pub PathBuf);
impl Drop for SpeechFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

// ── Shared audio helpers (used by both piper and kokoro) ─────────────────────

/// Plays a WAV through a tracked subprocess. Returns `Ok(false)` when playback was cancelled.
pub(crate) fn play_wav(path: &Path, epoch: u64) -> Result<bool> {
    let command = playback_command(path);
    match playback::global().run_tracked(command, None, epoch)? {
        playback::RunOutcome::Completed(status) if status.success() => Ok(true),
        playback::RunOutcome::Completed(status) => Err(anyhow::anyhow!(
            "Speech playback failed with status {status}"
        )),
        playback::RunOutcome::Cancelled => Ok(false),
    }
}

/// Runs a synthesis subprocess under cancellation tracking. Returns `Ok(None)` if cancelled.
pub(crate) fn run_synthesis(
    command: Command,
    stdin: Option<&[u8]>,
    epoch: u64,
) -> Result<Option<std::process::ExitStatus>> {
    match playback::global().run_tracked(command, stdin, epoch)? {
        playback::RunOutcome::Completed(status) if status.success() => Ok(Some(status)),
        playback::RunOutcome::Completed(status) => Err(anyhow::anyhow!(
            "Speech synthesis failed with status {status}"
        )),
        playback::RunOutcome::Cancelled => Ok(None),
    }
}

fn playback_command(path: &Path) -> Command {
    #[cfg(target_os = "windows")]
    {
        let mut command = Command::new("powershell");
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "$ErrorActionPreference = 'Stop'; (New-Object Media.SoundPlayer $env:VP_WAV).PlaySync()",
        ]);
        command.env("VP_WAV", path);
        command
    }
    #[cfg(target_os = "macos")]
    {
        let mut command = Command::new("afplay");
        command.arg(path);
        command
    }
    #[cfg(target_os = "linux")]
    {
        let mut command = Command::new("aplay");
        command.arg(path);
        command
    }
}

pub(crate) fn temp_wav_path() -> PathBuf {
    std::env::temp_dir().join(format!("vp_tts_{}.wav", uuid::Uuid::new_v4()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn failed_synthesis_does_not_advance_to_playback() {
        #[cfg(target_os = "windows")]
        let mut command = std::process::Command::new("cmd");
        #[cfg(target_os = "windows")]
        command.args(["/C", "exit 23"]);
        #[cfg(not(target_os = "windows"))]
        let mut command = std::process::Command::new("sh");
        #[cfg(not(target_os = "windows"))]
        command.args(["-c", "exit 23"]);
        let epoch = super::playback::global().epoch();
        let error = super::run_synthesis(command, None, epoch).unwrap_err();
        assert!(error.to_string().contains("Speech synthesis failed"));
    }

    /// PowerShell also treats typographic apostrophes as quotes, so reply text
    /// must never become part of the script.
    #[cfg(target_os = "windows")]
    #[test]
    fn windows_speech_script_never_contains_text_or_names() {
        let hostile = "x\u{2019}); Start-Process calc; (\u{2019}";
        let out = std::path::Path::new("C:/Users/O'Brien/a.wav");
        let command = super::piper::sapi_command(hostile, 1.0, out).unwrap();
        for argument in command.get_args() {
            let argument = argument.to_string_lossy();
            assert!(!argument.contains("calc") && !argument.contains("Brien"));
        }
        let play = super::playback_command(out);
        assert!(play
            .get_args()
            .all(|argument| !argument.to_string_lossy().contains("Brien")));
    }

    #[test]
    fn speed_slider_means_slower_for_every_engine() {
        assert_eq!(super::piper::sapi_rate(1.0), 0);
        assert!(super::piper::sapi_rate(2.0) < 0);
        assert!(super::piper::sapi_rate(0.5) > 0);
    }
}
