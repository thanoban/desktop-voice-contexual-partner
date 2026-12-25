use anyhow::{anyhow, Result};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tauri::AppHandle;

use super::VoiceConfig;

/// Speak one complete text. The engine is chosen by the voice prefix:
/// `sapi:` (Windows), `kokoro:` (Python) or a Piper voice.
pub async fn speak_at_epoch(
    app: &AppHandle,
    voice: VoiceConfig,
    text: &str,
    epoch: u64,
) -> Result<()> {
    let playback = super::playback::global();
    if playback.is_cancelled(epoch) {
        return Ok(());
    }
    let Some(text) = super::speakable::clean(text) else {
        return Ok(());
    };
    let _activity = super::SpeechActivity::begin(app)?;
    tokio::task::spawn_blocking(move || {
        if let Some(file) = voice.synthesize(&text, epoch)? {
            super::play_wav(&file.0, epoch)?;
        }
        Ok(())
    })
    .await
    .map_err(|_| anyhow!("Speech stopped unexpectedly"))?
}

pub(super) fn command(config: &VoiceConfig, out_file: &Path) -> Result<Command> {
    let mut command = Command::new(resolve_binary(&config.piper_binary)?);
    command
        .arg("--model")
        .arg(resolve_voice(&config.voice)?)
        .arg("--output_file")
        .arg(out_file)
        .args(["--length-scale", &format!("{:.3}", config.speed)])
        .args(["--noise-scale", &format!("{:.3}", config.expressiveness)])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(command)
}

/// Returns the names of all installed Windows SAPI voices.
/// Returns an empty list on non-Windows platforms.
#[tauri::command]
pub fn get_sapi_voices() -> Vec<String> {
    #[cfg(target_os = "windows")]
    {
        let output = crate::process::hide_window(Command::new("powershell").args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Add-Type -AssemblyName System.Speech; \
                 $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
                 $s.GetInstalledVoices() | ForEach-Object { $_.VoiceInfo.Name }",
        ]))
        .output();
        match output {
            Ok(o) => String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect(),
            Err(_) => vec![],
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        vec![]
    }
}

// ── SAPI speech ───────────────────────────────────────────────────────────────

/// SAPI rates run from -10 (a third of normal speed) to 10 (three times).
pub(super) fn sapi_rate(length_scale: f32) -> i32 {
    (-10.0 * length_scale.ln() / 3f32.ln())
        .round()
        .clamp(-10.0, 10.0) as i32
}

/// The script is constant. Voice name and path arrive as environment values and
/// the text as UTF-8 stdin, so none of them can be parsed as PowerShell.
#[cfg(target_os = "windows")]
pub(super) fn sapi_command(voice: &str, length_scale: f32, out_file: &Path) -> Result<Command> {
    const SCRIPT: &str = "$ErrorActionPreference = 'Stop'; \
        Add-Type -AssemblyName System.Speech; \
        $r = New-Object IO.StreamReader([Console]::OpenStandardInput(), [Text.Encoding]::UTF8); \
        $t = $r.ReadToEnd(); \
        $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
        $s.SelectVoice($env:VP_VOICE); $s.Rate = [int]$env:VP_RATE; \
        $s.SetOutputToWaveFile($env:VP_WAV); $s.Speak($t); $s.Dispose()";
    let mut command = Command::new("powershell");
    command
        .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
        .env("VP_VOICE", voice)
        .env("VP_RATE", sapi_rate(length_scale).to_string())
        .env("VP_WAV", out_file)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(command)
}

#[cfg(not(target_os = "windows"))]
pub(super) fn sapi_command(_voice: &str, _length_scale: f32, _out_file: &Path) -> Result<Command> {
    Err(anyhow!("Windows SAPI TTS is only available on Windows"))
}

// ── Piper helpers ─────────────────────────────────────────────────────────────

fn resolve_binary(configured: &str) -> Result<String> {
    if !configured.is_empty() {
        return Ok(configured.to_string());
    }
    which("piper").ok_or_else(|| {
        anyhow!(
            "Piper TTS binary not found. Configure the path in Settings > Voice, \
             or add piper to your PATH."
        )
    })
}

fn resolve_voice(voice_id: &str) -> Result<PathBuf> {
    let p = PathBuf::from(voice_id);
    if p.exists() {
        return Ok(p);
    }
    let voices_dir = voices_directory();
    let candidate = voices_dir.join(format!("{}.onnx", voice_id));
    if candidate.exists() {
        return Ok(candidate);
    }
    Err(anyhow!(
        "Piper voice model not found for '{}'. Download voices from \
         https://huggingface.co/rhasspy/piper-voices and place them in {:?}",
        voice_id,
        voices_dir
    ))
}

fn voices_directory() -> PathBuf {
    dirs_next::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("VoicePartner")
        .join("voices")
}

fn which(name: &str) -> Option<String> {
    let finder = if cfg!(target_os = "windows") {
        "where"
    } else {
        "which"
    };
    let output = crate::process::hide_window(Command::new(finder).arg(name))
        .output()
        .ok()?;
    // `where` lists every match, one per line.
    String::from_utf8(output.stdout)
        .ok()?
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
}
