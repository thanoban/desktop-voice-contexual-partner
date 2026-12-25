use anyhow::{anyhow, Result};
use std::path::Path;
use std::process::Command;

use super::VoiceConfig;

// Inline Python script executed via `python -c`. Uses only stdlib + kokoro_onnx + numpy.
// The text to speak is read from stdin.
const KOKORO_SCRIPT: &str = r#"
import sys, wave
try:
    from kokoro_onnx import Kokoro
except ImportError:
    print("ERROR: kokoro_onnx not installed. Run: pip install kokoro-onnx", file=sys.stderr)
    sys.exit(1)
import numpy as np
model_path, voices_path, voice, speed, out_path = sys.argv[1], sys.argv[2], sys.argv[3], float(sys.argv[4]), sys.argv[5]
text = sys.stdin.buffer.read().decode("utf-8")
kok = Kokoro(model_path, voices_path)
samples, sr = kok.create(text, voice=voice, speed=speed, lang="en-us")
samples_i16 = (np.clip(samples, -1.0, 1.0) * 32767).astype(np.int16)
with wave.open(out_path, "wb") as wf:
    wf.setnchannels(1); wf.setsampwidth(2); wf.setframerate(int(sr)); wf.writeframes(samples_i16.tobytes())
"#;

/// Requires `python` on PATH and `pip install kokoro-onnx`.
pub(super) fn command(config: &VoiceConfig, voice: &str, out_file: &Path) -> Result<Command> {
    if config.kokoro_model.is_empty() || config.kokoro_voices.is_empty() {
        return Err(anyhow!(
            "Kokoro model not configured. Download kokoro-v1.0.onnx and voices.bin \
             in Settings › Voice › Kokoro."
        ));
    }
    let mut command = Command::new("python");
    command
        .args(["-c", KOKORO_SCRIPT])
        .args([&config.kokoro_model, &config.kokoro_voices])
        .arg(voice)
        // Kokoro's speed is a rate; ours is a length scale.
        .arg(format!("{:.2}", 1.0 / config.speed))
        .arg(out_file);
    Ok(command)
}

/// Check whether Python and kokoro_onnx are available on this system.
/// Returns `(python_ok, kokoro_ok)`.
pub fn check_kokoro_available() -> (bool, bool) {
    let python_ok =
        crate::process::hide_window(Command::new("python").args(["-c", "import sys; sys.exit(0)"]))
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

    if !python_ok {
        return (false, false);
    }

    let kokoro_ok =
        crate::process::hide_window(Command::new("python").args(["-c", "import kokoro_onnx"]))
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

    (python_ok, kokoro_ok)
}

/// The 10 Kokoro voice IDs shipped with kokoro-onnx v1.0.
#[allow(dead_code)]
pub const KOKORO_VOICE_IDS: &[&str] = &[
    "af_bella",
    "af_sarah",
    "af_sky",
    "af_nicole",
    "am_adam",
    "am_michael",
    "bf_emma",
    "bf_isabella",
    "bm_george",
    "bm_lewis",
];
