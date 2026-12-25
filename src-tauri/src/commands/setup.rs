use crate::{db, AppState};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;

// ── Download manifest ─────────────────────────────────────────────────────────

/// Pinned inventory of every artifact setup can fetch (S0.4): exact URL,
/// version, size, SHA-256, license and install location. Documented in
/// docs/model-inventory.md and shaped by contracts/schema/download-manifest.schema.json.
const MANIFEST_JSON: &str = include_str!("../../resources/download-manifest.json");

/// Tool IDs `download_tool` accepts. Each must have manifest entries.
const DOWNLOAD_TOOLS: &[&str] = &[
    "piper_windows",
    "piper_voice_amy",
    "piper_voice_lessac",
    "piper_voice_ryan",
    "piper_voice_alan",
    "piper_voice_priyamvada",
    "piper_voice_pratham",
    "whisper_model_base_en",
    "kokoro_model",
    "kokoro_voices",
];

// Voice IDs that this app knows how to download
const KNOWN_VOICE_IDS: &[&str] = &[
    "en_US-amy-medium",
    "en_US-lessac-medium",
    "en_US-ryan-medium",
    "en_GB-alan-medium",
    "hi_IN-priyamvada-medium",
    "hi_IN-pratham-medium",
];

/// Stored per artifact under this prefix; `_internal.*` keys cannot be written
/// through the public settings command, so the UI cannot forge a verification.
const INTEGRITY_KEY_PREFIX: &str = "_internal.download_integrity.";

/// Emit progress at most once per this many bytes (plus the final chunk).
const PROGRESS_STEP_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DownloadManifest {
    pub schema_version: u32,
    pub updated: String,
    pub artifacts: Vec<ArtifactSpec>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ArtifactKind {
    Archive,
    Model,
    VoiceModel,
    VoiceConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Acquisition {
    /// Fetched by `download_tool`.
    Download,
    /// Recommended build the user obtains and selects themselves.
    Manual,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactSpec {
    pub id: String,
    pub tool: String,
    pub label: String,
    pub kind: ArtifactKind,
    pub acquisition: Acquisition,
    pub url: String,
    pub version: String,
    pub revision: Option<String>,
    pub size_bytes: u64,
    /// Lowercase hex SHA-256, or null when upstream publishes none.
    pub sha256: Option<String>,
    pub sha256_source: Option<String>,
    /// Required when `sha256` is null: why no hash is pinned.
    pub sha256_note: Option<String>,
    pub license: String,
    pub license_url: String,
    pub platforms: Vec<String>,
    pub prerequisites: Vec<String>,
    /// Relative to the app's tools directory. Archives name a directory.
    pub install_path: Option<String>,
    pub archive: Option<ArchiveSpec>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveSpec {
    pub max_entries: usize,
    pub max_uncompressed_bytes: u64,
    /// File that must exist after extraction, relative to the install directory.
    pub entrypoint: String,
}

fn parse_manifest(json: &str) -> Result<DownloadManifest, String> {
    let manifest: DownloadManifest =
        serde_json::from_str(json).map_err(|e| format!("Invalid download manifest: {e}"))?;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

fn validate_manifest(manifest: &DownloadManifest) -> Result<(), String> {
    if manifest.schema_version != 1 {
        return Err(format!(
            "Unsupported download manifest version {}",
            manifest.schema_version
        ));
    }
    if manifest.updated.trim().is_empty() {
        return Err("Download manifest needs an updated date".into());
    }
    let mut ids = HashSet::new();
    for a in &manifest.artifacts {
        let fail = |why: &str| Err(format!("Manifest artifact {}: {why}", a.id));
        if !ids.insert(a.id.as_str()) {
            return fail("duplicate id");
        }
        if !a.url.starts_with("https://") {
            return fail("URL must use https");
        }
        if a.url.contains("/latest/") || a.url.contains("/resolve/main/") {
            return fail("URL must be pinned to a tag or revision");
        }
        if a.size_bytes == 0 {
            return fail("size_bytes must be positive");
        }
        match &a.sha256 {
            Some(hash) if !is_sha256_hex(hash) => return fail("sha256 must be 64 lowercase hex"),
            Some(_) if a.sha256_source.is_none() => return fail("pinned sha256 needs a source"),
            None if a.sha256_note.as_deref().is_none_or(|n| n.trim().is_empty()) => {
                return fail("null sha256 needs a reason in sha256_note")
            }
            _ => {}
        }
        if a.license.trim().is_empty() || a.license_url.trim().is_empty() {
            return fail("license and license_url are required");
        }
        if a.acquisition == Acquisition::Download {
            let Some(path) = a.install_path.as_deref() else {
                return fail("downloadable artifacts need an install_path");
            };
            safe_relative_path(path).map_err(|e| format!("Manifest artifact {}: {e}", a.id))?;
            match (&a.archive, a.kind) {
                (Some(spec), ArtifactKind::Archive) => {
                    safe_relative_path(&spec.entrypoint)
                        .map_err(|e| format!("Manifest artifact {}: {e}", a.id))?;
                    if spec.max_entries == 0 || spec.max_uncompressed_bytes == 0 {
                        return fail("archive limits must be positive");
                    }
                }
                (None, ArtifactKind::Archive) => return fail("archives need archive limits"),
                (Some(_), _) => return fail("only archives may declare archive limits"),
                (None, _) => {}
            }
        }
    }
    Ok(())
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn manifest() -> Result<&'static DownloadManifest, String> {
    static MANIFEST: OnceLock<Result<DownloadManifest, String>> = OnceLock::new();
    MANIFEST
        .get_or_init(|| parse_manifest(MANIFEST_JSON))
        .as_ref()
        .map_err(Clone::clone)
}

/// Downloadable artifacts for `tool`. Voice configs come first so a failed
/// model download never leaves a model that looks installed without its config.
fn tool_artifacts<'a>(manifest: &'a DownloadManifest, tool: &str) -> Vec<&'a ArtifactSpec> {
    let mut specs: Vec<_> = manifest
        .artifacts
        .iter()
        .filter(|a| a.tool == tool && a.acquisition == Acquisition::Download)
        .collect();
    specs.sort_by_key(|a| a.kind != ArtifactKind::VoiceConfig);
    specs
}

/// Converts an untrusted `/`- or `\`-separated relative path into one that can
/// only name something beneath the directory it is later joined to. Rejects
/// absolute, UNC and drive paths, `..`, NTFS stream syntax and NULs.
fn safe_relative_path(raw: &str) -> Result<PathBuf, String> {
    let normalized = raw.replace('\\', "/");
    if normalized.is_empty() || normalized.starts_with('/') {
        return Err(format!("Absolute or empty path rejected: {raw}"));
    }
    let mut out = PathBuf::new();
    for part in normalized.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err(format!("Path traversal rejected: {raw}")),
            p if p.contains(':') || p.contains('\0') => {
                return Err(format!("Drive or stream path rejected: {raw}"))
            }
            p => out.push(p),
        }
    }
    if out.as_os_str().is_empty() || !out.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(format!("Unsafe path rejected: {raw}"));
    }
    Ok(out)
}

// ── Integrity records ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrityStatus {
    /// Computed SHA-256 matched the pinned manifest hash.
    Verified,
    /// No pinned hash exists; the computed hash is recorded for inspection.
    Unverified,
    /// Computed hash differed from the pinned hash; the download was discarded.
    Mismatch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrityRecord {
    pub artifact_id: String,
    pub status: IntegrityStatus,
    pub expected_sha256: Option<String>,
    pub actual_sha256: String,
    pub size_bytes: u64,
    pub version: String,
    pub recorded_at_ms: i64,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn store_record(conn: &rusqlite::Connection, record: &IntegrityRecord) {
    if let Ok(json) = serde_json::to_string(record) {
        let key = format!("{INTEGRITY_KEY_PREFIX}{}", record.artifact_id);
        let _ = db::set_setting(conn, &key, &json);
    }
}

fn load_record(conn: &rusqlite::Connection, artifact_id: &str) -> Option<IntegrityRecord> {
    let key = format!("{INTEGRITY_KEY_PREFIX}{artifact_id}");
    serde_json::from_str(&db::get_setting(conn, &key)?).ok()
}

/// What the setup UI shows for one artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrityState {
    Verified,
    Unverified,
    Mismatch,
    /// Present on disk but not installed by a recorded download (legacy or user-picked).
    NotRecorded,
    Missing,
    /// Not fetched by the app; the manifest only recommends a build.
    Manual,
}

fn integrity_state(
    record: Option<&IntegrityRecord>,
    installed_len: Option<u64>,
    is_archive: bool,
) -> IntegrityState {
    match (record, installed_len) {
        (Some(r), _) if r.status == IntegrityStatus::Mismatch => IntegrityState::Mismatch,
        (Some(r), Some(len)) if is_archive || len == r.size_bytes => match r.status {
            IntegrityStatus::Verified => IntegrityState::Verified,
            _ => IntegrityState::Unverified,
        },
        (_, Some(_)) => IntegrityState::NotRecorded,
        (_, None) => IntegrityState::Missing,
    }
}

#[derive(Serialize, Clone)]
pub struct ArtifactStatus {
    pub id: String,
    pub tool: String,
    pub label: String,
    pub kind: ArtifactKind,
    pub acquisition: Acquisition,
    pub url: String,
    pub version: String,
    pub revision: Option<String>,
    pub size_bytes: u64,
    pub platforms: Vec<String>,
    pub prerequisites: Vec<String>,
    pub license: String,
    pub license_url: String,
    pub expected_sha256: Option<String>,
    pub sha256_note: Option<String>,
    pub integrity: IntegrityState,
    /// Hash computed by the last recorded download, if any.
    pub actual_sha256: Option<String>,
    pub recorded_at_ms: Option<i64>,
}

fn installed_marker(tools: &Path, spec: &ArtifactSpec) -> Option<PathBuf> {
    let base = tools.join(safe_relative_path(spec.install_path.as_deref()?).ok()?);
    match &spec.archive {
        Some(archive) => Some(base.join(safe_relative_path(&archive.entrypoint).ok()?)),
        None => Some(base),
    }
}

fn artifact_statuses(
    conn: &rusqlite::Connection,
    tools: &Path,
    manifest: &DownloadManifest,
) -> Vec<ArtifactStatus> {
    manifest
        .artifacts
        .iter()
        .map(|spec| {
            let record = load_record(conn, &spec.id);
            let integrity = if spec.acquisition == Acquisition::Manual {
                IntegrityState::Manual
            } else {
                let installed_len = installed_marker(tools, spec)
                    .and_then(|p| std::fs::metadata(p).ok())
                    .filter(|m| m.is_file())
                    .map(|m| m.len());
                integrity_state(record.as_ref(), installed_len, spec.archive.is_some())
            };
            ArtifactStatus {
                id: spec.id.clone(),
                tool: spec.tool.clone(),
                label: spec.label.clone(),
                kind: spec.kind,
                acquisition: spec.acquisition,
                url: spec.url.clone(),
                version: spec.version.clone(),
                revision: spec.revision.clone(),
                size_bytes: spec.size_bytes,
                platforms: spec.platforms.clone(),
                prerequisites: spec.prerequisites.clone(),
                license: spec.license.clone(),
                license_url: spec.license_url.clone(),
                expected_sha256: spec.sha256.clone(),
                sha256_note: spec.sha256_note.clone(),
                integrity,
                actual_sha256: record.as_ref().map(|r| r.actual_sha256.clone()),
                recorded_at_ms: record.as_ref().map(|r| r.recorded_at_ms),
            }
        })
        .collect()
}

// ── Event payloads ────────────────────────────────────────────────────────────

#[derive(Serialize, Clone)]
pub struct DownloadProgress {
    pub tool: String,
    pub downloaded: u64,
    pub total: u64,
}

#[derive(Serialize, Clone)]
pub struct DownloadDone {
    pub tool: String,
    pub path: String,
    /// One record per artifact the tool installed.
    pub integrity: Vec<IntegrityRecord>,
}

// ── Setup status ──────────────────────────────────────────────────────────────

#[derive(Serialize)]
pub struct SetupStatus {
    pub piper_ok: bool,
    pub piper_voice_ok: bool,
    pub whisper_model_ok: bool,
    pub piper_path: String,
    pub whisper_model_path: String,
    /// Maps known voice_id → full .onnx path for each voice that is already on disk.
    pub voice_paths: HashMap<String, String>,
    // Kokoro (M6)
    pub kokoro_model_ok: bool,
    pub kokoro_voices_ok: bool,
    pub python_ok: bool,
    pub kokoro_lib_ok: bool,
    pub kokoro_model_path: String,
    pub kokoro_voices_path: String,
    /// Manifest inventory with per-artifact integrity and license (S0.4).
    pub artifacts: Vec<ArtifactStatus>,
}

fn tools_dir(app: &AppHandle) -> PathBuf {
    app.path()
        .app_data_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("tools")
}

fn kokoro_dir(app: &AppHandle) -> PathBuf {
    tools_dir(app).join("kokoro")
}

#[tauri::command]
pub fn check_setup(app: AppHandle, state: State<'_, AppState>) -> SetupStatus {
    let t = tools_dir(&app);
    // Current installs extract the full archive to piper/runtime; earlier
    // builds copied only piper.exe and DLLs flat into piper/.
    let auto_piper = [
        t.join("piper").join("runtime").join("piper.exe"),
        t.join("piper").join("piper.exe"),
    ]
    .into_iter()
    .find(|p| p.exists());
    let voices_base = t.join("piper").join("voices");
    let auto_model = t.join("whisper").join("ggml-base.en.bin");

    let (cfg_piper, cfg_voice, cfg_model) = {
        let conn = state.db.lock().unwrap();
        (
            db::get_setting(&conn, "piper_binary").unwrap_or_default(),
            db::get_setting(&conn, "piper_voice").unwrap_or_default(),
            db::get_setting(&conn, "whisper_model").unwrap_or_default(),
        )
    };

    // Collect which known voices are present on disk
    let mut voice_paths: HashMap<String, String> = HashMap::new();
    for vid in KNOWN_VOICE_IDS {
        let p = voices_base.join(format!("{}.onnx", vid));
        if p.exists() {
            voice_paths.insert(vid.to_string(), p.to_string_lossy().to_string());
        }
    }
    // Also include a user-configured path if it matches a known voice ID
    if !cfg_voice.is_empty() {
        for vid in KNOWN_VOICE_IDS {
            if cfg_voice.contains(vid) && PathBuf::from(&cfg_voice).exists() {
                voice_paths
                    .entry(vid.to_string())
                    .or_insert_with(|| cfg_voice.clone());
            }
        }
    }

    let piper_ok =
        auto_piper.is_some() || (!cfg_piper.is_empty() && PathBuf::from(&cfg_piper).exists());
    let voice_ok =
        !voice_paths.is_empty() || (!cfg_voice.is_empty() && PathBuf::from(&cfg_voice).exists());
    let model_ok =
        auto_model.exists() || (!cfg_model.is_empty() && PathBuf::from(&cfg_model).exists());

    // ── Kokoro ────────────────────────────────────────────────────────────────
    let kokoro_dir_path = kokoro_dir(&app);
    let auto_kok_model = kokoro_dir_path.join("kokoro-v1.0.onnx");
    let auto_kok_voices = kokoro_dir_path.join("voices.bin");

    let (cfg_kok_model, cfg_kok_voices) = {
        let conn = state.db.lock().unwrap();
        (
            db::get_setting(&conn, "kokoro_model").unwrap_or_default(),
            db::get_setting(&conn, "kokoro_voices").unwrap_or_default(),
        )
    };

    let kok_model_path = if auto_kok_model.exists() {
        auto_kok_model.to_string_lossy().to_string()
    } else {
        cfg_kok_model.clone()
    };
    let kok_voices_path = if auto_kok_voices.exists() {
        auto_kok_voices.to_string_lossy().to_string()
    } else {
        cfg_kok_voices.clone()
    };

    let kok_model_ok = PathBuf::from(&kok_model_path).exists();
    let kok_voices_ok = PathBuf::from(&kok_voices_path).exists();

    let (python_ok, kokoro_lib_ok) = crate::tts::kokoro::check_kokoro_available();

    let artifacts = match manifest() {
        Ok(m) => {
            let conn = state.db.lock().unwrap();
            artifact_statuses(&conn, &t, m)
        }
        Err(_) => Vec::new(),
    };

    SetupStatus {
        piper_ok,
        piper_voice_ok: voice_ok,
        whisper_model_ok: model_ok,
        piper_path: match auto_piper {
            Some(p) => p.to_string_lossy().to_string(),
            None => cfg_piper,
        },
        whisper_model_path: if auto_model.exists() {
            auto_model.to_string_lossy().to_string()
        } else {
            cfg_model
        },
        voice_paths,
        kokoro_model_ok: kok_model_ok,
        kokoro_voices_ok: kok_voices_ok,
        python_ok,
        kokoro_lib_ok,
        kokoro_model_path: kok_model_path,
        kokoro_voices_path: kok_voices_path,
        artifacts,
    }
}

// ── File picker ───────────────────────────────────────────────────────────────

#[tauri::command]
pub fn pick_file(app: AppHandle, filters: Vec<String>) -> Option<String> {
    let refs: Vec<&str> = filters.iter().map(|s| s.as_str()).collect();
    let mut picker = app.dialog().file();
    if !refs.is_empty() {
        picker = picker.add_filter("Files", &refs);
    }
    picker.blocking_pick_file().and_then(|fp| match fp {
        tauri_plugin_dialog::FilePath::Path(p) => Some(p.to_string_lossy().to_string()),
        _ => None,
    })
}

// ── Download ──────────────────────────────────────────────────────────────────

/// Download a named tool (see `DOWNLOAD_TOOLS`). Every file is fetched from its
/// pinned manifest URL into a temporary file, size-bounded, SHA-256 hashed while
/// streaming and renamed into place only after verification. Artifacts without
/// a pinned hash install as `unverified` with their computed hash recorded.
///
/// Emits: download:progress { tool, downloaded, total }
///        download:done     { tool, path, integrity }
///        download:error    { tool, error }
#[tauri::command]
pub async fn download_tool(
    app: AppHandle,
    state: State<'_, AppState>,
    tool: String,
) -> Result<String, String> {
    let result = match ActiveDownload::claim(&tool) {
        Ok(_claim) => run_download(&app, &state, &tool).await,
        Err(e) => Err(e),
    };
    if let Err(ref e) = result {
        let _ = app.emit(
            "download:error",
            serde_json::json!({ "tool": tool, "error": e }),
        );
    }
    result
}

/// Prevents two concurrent downloads of the same tool racing on one
/// destination. Released on drop, including when the command is cancelled.
struct ActiveDownload(String);

fn active_downloads() -> &'static Mutex<HashSet<String>> {
    static ACTIVE: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    ACTIVE.get_or_init(Default::default)
}

impl ActiveDownload {
    fn claim(tool: &str) -> Result<Self, String> {
        if !active_downloads().lock().unwrap().insert(tool.to_string()) {
            return Err(format!("{tool} is already downloading"));
        }
        Ok(Self(tool.to_string()))
    }
}

impl Drop for ActiveDownload {
    fn drop(&mut self) {
        if let Ok(mut active) = active_downloads().lock() {
            active.remove(&self.0);
        }
    }
}

async fn run_download(
    app: &AppHandle,
    state: &State<'_, AppState>,
    tool: &str,
) -> Result<String, String> {
    if !DOWNLOAD_TOOLS.contains(&tool) {
        return Err(format!("Unknown tool: {tool}"));
    }
    let manifest = manifest()?;
    let specs = tool_artifacts(manifest, tool);
    if specs.is_empty() {
        return Err(format!("No manifest entry for tool: {tool}"));
    }
    let client = download_client()?;
    let tools = tools_dir(app);

    let mut records = Vec::with_capacity(specs.len());
    let mut primary: Option<PathBuf> = None;
    for spec in specs {
        let outcome = install_artifact(&client, &tools, spec, |downloaded, total| {
            let _ = app.emit(
                "download:progress",
                DownloadProgress {
                    tool: tool.to_string(),
                    downloaded,
                    total,
                },
            );
        })
        .await;
        match outcome {
            Ok((path, record)) => {
                store_record(&state.db.lock().unwrap(), &record);
                records.push(record);
                if spec.kind != ArtifactKind::VoiceConfig {
                    primary = Some(path);
                }
            }
            Err(InstallError::Mismatch(record, message)) => {
                store_record(&state.db.lock().unwrap(), &record);
                return Err(message);
            }
            Err(InstallError::Failed(message)) => return Err(message),
        }
    }

    let path = primary
        .ok_or_else(|| format!("Tool {tool} installed no primary artifact"))?
        .to_string_lossy()
        .to_string();
    // Required-setup defaults activate on download; other Piper voices are
    // chosen explicitly in VoiceGallery.
    let setting = match tool {
        "piper_windows" => Some("piper_binary"),
        "piper_voice_amy" => Some("piper_voice"),
        "whisper_model_base_en" => Some("whisper_model"),
        "kokoro_model" => Some("kokoro_model"),
        "kokoro_voices" => Some("kokoro_voices"),
        _ => None,
    };
    if let Some(key) = setting {
        let conn = state.db.lock().unwrap();
        let _ = db::set_setting(&conn, key, &path);
    }

    let _ = app.emit(
        "download:done",
        DownloadDone {
            tool: tool.to_string(),
            path: path.clone(),
            integrity: records,
        },
    );
    Ok(path)
}

fn download_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| e.to_string())
}

enum InstallError {
    /// Pinned hash did not match; carries the record to persist.
    Mismatch(Box<IntegrityRecord>, String),
    Failed(String),
}

/// Fetches one artifact and installs it at its manifest location. Returns the
/// path the rest of the app should use (the archive entrypoint for archives).
async fn install_artifact(
    client: &reqwest::Client,
    tools: &Path,
    spec: &ArtifactSpec,
    on_progress: impl FnMut(u64, u64),
) -> Result<(PathBuf, IntegrityRecord), InstallError> {
    let failed = InstallError::Failed;
    let relative = spec
        .install_path
        .as_deref()
        .ok_or_else(|| failed(format!("{} has no install path", spec.id)))
        .and_then(|p| safe_relative_path(p).map_err(failed))?;
    let target = tools.join(relative);
    let expected = Expected {
        size_bytes: spec.size_bytes,
        sha256: spec.sha256.as_deref(),
    };

    // Archives land in a private download directory, then extract.
    let fetch_dest = match spec.archive {
        Some(_) => tools.join(".downloads").join(format!("{}.zip", spec.id)),
        None => target.clone(),
    };

    let fetched = match fetch_verified(client, &spec.url, expected, &fetch_dest, on_progress).await
    {
        Ok(f) => f,
        Err(FetchError::HashMismatch { expected, actual }) => {
            let message = format!(
                "Integrity check failed for {}: expected SHA-256 {expected}, received {actual}. \
                 The download was discarded and any existing copy was kept.",
                spec.label
            );
            let record = IntegrityRecord {
                artifact_id: spec.id.clone(),
                status: IntegrityStatus::Mismatch,
                expected_sha256: Some(expected),
                actual_sha256: actual,
                size_bytes: spec.size_bytes,
                version: spec.version.clone(),
                recorded_at_ms: now_ms(),
            };
            return Err(InstallError::Mismatch(Box::new(record), message));
        }
        Err(e) => return Err(failed(format!("{}: {e}", spec.label))),
    };

    let installed = match &spec.archive {
        Some(limits) => {
            let result = extract_zip_safely(&fetch_dest, &target, limits);
            let _ = std::fs::remove_file(&fetch_dest);
            result.map_err(|e| failed(format!("{}: {e}", spec.label)))?;
            target.join(safe_relative_path(&limits.entrypoint).map_err(failed)?)
        }
        None => target,
    };

    let record = IntegrityRecord {
        artifact_id: spec.id.clone(),
        status: fetched.status,
        expected_sha256: spec.sha256.clone(),
        actual_sha256: fetched.sha256,
        size_bytes: fetched.size_bytes,
        version: spec.version.clone(),
        recorded_at_ms: now_ms(),
    };
    Ok((installed, record))
}

// ── Verified streaming download ───────────────────────────────────────────────

#[derive(Debug, Clone, Copy)]
struct Expected<'a> {
    /// Exact expected size; also the hard upper bound while streaming.
    size_bytes: u64,
    sha256: Option<&'a str>,
}

#[derive(Debug)]
struct Fetched {
    sha256: String,
    size_bytes: u64,
    status: IntegrityStatus,
}

#[derive(Debug, PartialEq, Eq)]
enum FetchError {
    Request(String),
    TooLarge { limit: u64 },
    SizeMismatch { expected: u64, received: u64 },
    HashMismatch { expected: String, actual: String },
    Io(String),
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Request(e) => write!(f, "download failed: {e}"),
            Self::TooLarge { limit } => write!(f, "download exceeds the {limit}-byte limit"),
            Self::SizeMismatch { expected, received } => {
                write!(f, "expected {expected} bytes, received {received}")
            }
            Self::HashMismatch { expected, actual } => {
                write!(
                    f,
                    "SHA-256 mismatch: expected {expected}, received {actual}"
                )
            }
            Self::Io(e) => write!(f, "file error: {e}"),
        }
    }
}

fn io_err(e: std::io::Error) -> FetchError {
    FetchError::Io(e.to_string())
}

/// Streams `url` to a temporary file next to `dest`, hashing as it goes. The
/// file is fsynced and renamed onto `dest` only when its size matches and its
/// SHA-256 matches `expected.sha256` (or no hash is pinned). On any error or
/// if the future is dropped, the temporary file is removed and an existing
/// `dest` is left untouched.
async fn fetch_verified(
    client: &reqwest::Client,
    url: &str,
    expected: Expected<'_>,
    dest: &Path,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<Fetched, FetchError> {
    let dir = dest
        .parent()
        .ok_or_else(|| FetchError::Io("destination has no parent directory".into()))?;
    let name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| FetchError::Io("destination has no file name".into()))?;
    std::fs::create_dir_all(dir).map_err(io_err)?;
    remove_stale_siblings(dir, name);

    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| FetchError::Request(e.to_string()))?;
    if !resp.status().is_success() {
        return Err(FetchError::Request(format!(
            "HTTP {} for {url}",
            resp.status()
        )));
    }
    let limit = expected.size_bytes;
    if resp.content_length().is_some_and(|len| len > limit) {
        return Err(FetchError::TooLarge { limit });
    }
    let total = resp.content_length().unwrap_or(limit);

    let mut part = PartialFile::create(dir, name).map_err(io_err)?;
    let mut hasher = Sha256::new();
    let mut received: u64 = 0;
    let mut reported: u64 = 0;
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(|e| FetchError::Request(e.to_string()))?;
        received += bytes.len() as u64;
        if received > limit {
            return Err(FetchError::TooLarge { limit });
        }
        hasher.update(&bytes);
        part.write_all(&bytes).map_err(io_err)?;
        if received - reported >= PROGRESS_STEP_BYTES || received == total {
            reported = received;
            on_progress(received, total);
        }
    }
    if received != limit {
        return Err(FetchError::SizeMismatch {
            expected: limit,
            received,
        });
    }

    let actual = format!("{:x}", hasher.finalize());
    let status = match expected.sha256 {
        Some(want) if !want.eq_ignore_ascii_case(&actual) => {
            return Err(FetchError::HashMismatch {
                expected: want.to_string(),
                actual,
            })
        }
        Some(_) => IntegrityStatus::Verified,
        None => IntegrityStatus::Unverified,
    };
    part.commit(dest).map_err(io_err)?;
    Ok(Fetched {
        sha256: actual,
        size_bytes: received,
        status,
    })
}

/// A download target that only appears under its final name after `commit`.
/// Dropping it uncommitted (error, failed check, cancelled future) closes and
/// deletes the temporary file.
struct PartialFile {
    path: PathBuf,
    file: Option<File>,
    committed: bool,
}

impl PartialFile {
    fn create(dir: &Path, final_name: &str) -> std::io::Result<Self> {
        let path = dir.join(format!(".{final_name}.{}.part", uuid::Uuid::new_v4()));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        Ok(Self {
            path,
            file: Some(file),
            committed: false,
        })
    }

    fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        match self.file.as_mut() {
            Some(f) => f.write_all(bytes),
            None => Err(std::io::Error::other("partial file already closed")),
        }
    }

    fn commit(mut self, dest: &Path) -> std::io::Result<()> {
        if let Some(file) = self.file.take() {
            file.sync_all()?;
        }
        // Replaces an existing `dest` atomically on the same volume.
        std::fs::rename(&self.path, dest)?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for PartialFile {
    fn drop(&mut self) {
        // Close before deleting: Windows cannot remove a file with an open handle.
        drop(self.file.take());
        if !self.committed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Removes temporary siblings (`.<name>.<id>.part|staging|old`) left by a crash.
fn remove_stale_siblings(dir: &Path, name: &str) {
    let prefix = format!(".{name}.");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(n) = file_name.to_str() else {
            continue;
        };
        if !n.starts_with(&prefix) || ![".part", ".staging", ".old"].iter().any(|s| n.ends_with(s))
        {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            let _ = std::fs::remove_dir_all(&path);
        } else {
            let _ = std::fs::remove_file(&path);
        }
    }
}

// ── Safe archive extraction ───────────────────────────────────────────────────

const UNIX_FILE_TYPE_MASK: u32 = 0o170000;
const UNIX_REGULAR_FILE: u32 = 0o100000;
const UNIX_DIRECTORY: u32 = 0o040000;

/// Extracts `archive` into a staging directory beside `install_dir`, then swaps
/// it into place. Rejects traversal, absolute/drive paths, symlinks and other
/// special entries, too many entries, and more than `max_uncompressed_bytes`
/// (checked against both declared and actually written sizes). A single common
/// top-level folder (e.g. `piper/`) is stripped. On failure nothing is
/// installed and an existing `install_dir` is left intact.
fn extract_zip_safely(
    archive: &Path,
    install_dir: &Path,
    limits: &ArchiveSpec,
) -> Result<(), String> {
    let file = File::open(archive).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("invalid archive: {e}"))?;
    if zip.len() > limits.max_entries {
        return Err(format!(
            "archive has {} entries (limit {})",
            zip.len(),
            limits.max_entries
        ));
    }

    // Validate every entry before writing anything.
    let mut plan: Vec<(usize, PathBuf, bool)> = Vec::with_capacity(zip.len());
    let mut declared: u64 = 0;
    for i in 0..zip.len() {
        let entry = zip.by_index_raw(i).map_err(|e| e.to_string())?;
        let name = entry.name().to_string();
        if let Some(mode) = entry.unix_mode() {
            let kind = mode & UNIX_FILE_TYPE_MASK;
            if kind != 0 && kind != UNIX_REGULAR_FILE && kind != UNIX_DIRECTORY {
                return Err(format!("symlink or special archive entry rejected: {name}"));
            }
        }
        if entry.is_symlink() {
            return Err(format!("symlink archive entry rejected: {name}"));
        }
        let relative = safe_relative_path(&name)?;
        declared = declared.saturating_add(entry.size());
        if declared > limits.max_uncompressed_bytes {
            return Err(format!(
                "archive expands beyond {} bytes",
                limits.max_uncompressed_bytes
            ));
        }
        plan.push((i, relative, entry.is_dir()));
    }
    strip_common_root(&mut plan);

    let parent = install_dir
        .parent()
        .ok_or("install directory has no parent")?;
    let dir_name = install_dir
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("install directory has no name")?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    remove_stale_siblings(parent, dir_name);
    let staging = StagingDir::create(parent, dir_name).map_err(|e| e.to_string())?;

    let mut written: u64 = 0;
    for (index, relative, is_dir) in &plan {
        let target = staging.path.join(relative);
        if *is_dir {
            std::fs::create_dir_all(&target).map_err(|e| e.to_string())?;
            continue;
        }
        if let Some(p) = target.parent() {
            std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        let mut entry = zip.by_index(*index).map_err(|e| e.to_string())?;
        // create_new also rejects duplicate (or case-colliding) entry names.
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|e| format!("{}: {e}", relative.display()))?;
        let remaining = limits.max_uncompressed_bytes - written;
        let copied = std::io::copy(&mut entry.by_ref().take(remaining + 1), &mut out)
            .map_err(|e| e.to_string())?;
        written += copied;
        if written > limits.max_uncompressed_bytes {
            return Err(format!(
                "archive expands beyond {} bytes",
                limits.max_uncompressed_bytes
            ));
        }
        out.sync_all().map_err(|e| e.to_string())?;
    }

    let entrypoint = staging.path.join(safe_relative_path(&limits.entrypoint)?);
    if !entrypoint.is_file() {
        return Err(format!("archive does not contain {}", limits.entrypoint));
    }
    staging.install(install_dir).map_err(|e| e.to_string())
}

/// Drops one leading folder shared by every entry, plus that folder's own entry.
fn strip_common_root(plan: &mut Vec<(usize, PathBuf, bool)>) {
    let first = |p: &Path| p.components().next().map(|c| c.as_os_str().to_owned());
    let Some(root) = plan.first().and_then(|(_, p, _)| first(p)) else {
        return;
    };
    let shared = plan.iter().all(|(_, p, is_dir)| {
        first(p).as_ref() == Some(&root) && (p.components().count() > 1 || *is_dir)
    });
    if !shared {
        return;
    }
    plan.retain_mut(|(_, p, _)| match p.strip_prefix(&root) {
        Ok(rest) if !rest.as_os_str().is_empty() => {
            *p = rest.to_path_buf();
            true
        }
        _ => false,
    });
}

/// Extraction target removed on drop unless `install` swapped it into place.
struct StagingDir {
    path: PathBuf,
    parent: PathBuf,
    name: String,
    installed: bool,
}

impl StagingDir {
    fn create(parent: &Path, name: &str) -> std::io::Result<Self> {
        let path = parent.join(format!(".{name}.{}.staging", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path)?;
        Ok(Self {
            path,
            parent: parent.to_path_buf(),
            name: name.to_string(),
            installed: false,
        })
    }

    /// Moves any existing install aside, renames staging into place, then
    /// deletes the old copy. Restores the old copy if the swap fails.
    fn install(mut self, target: &Path) -> std::io::Result<()> {
        let backup = if target.exists() {
            let b = self
                .parent
                .join(format!(".{}.{}.old", self.name, uuid::Uuid::new_v4()));
            std::fs::rename(target, &b)?;
            Some(b)
        } else {
            None
        };
        if let Err(e) = std::fs::rename(&self.path, target) {
            if let Some(b) = &backup {
                let _ = std::fs::rename(b, target);
            }
            return Err(e);
        }
        self.installed = true;
        if let Some(b) = backup {
            let _ = std::fs::remove_dir_all(b);
        }
        Ok(())
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        if !self.installed {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use zip::write::SimpleFileOptions;

    // ── Fixtures ──────────────────────────────────────────────────────────────

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!("vp-setup-{tag}-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn entries(&self) -> Vec<String> {
            let mut names: Vec<_> = std::fs::read_dir(&self.0)
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    enum Serve {
        /// Correct Content-Length and full body.
        Full,
        /// Declares this length, sends the body, then closes.
        DeclaredLength(u64),
        /// No Content-Length; the body is delimited by closing the connection.
        UntilClose,
        /// Sends half the body, then stalls without closing.
        Stall,
    }

    /// One-shot fake HTTP/1.1 server on loopback. Returns the URL to fetch.
    async fn serve(body: Vec<u8>, mode: Serve) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = sock.read(&mut buf).await.unwrap();
                if n == 0 {
                    return;
                }
                request.extend_from_slice(&buf[..n]);
            }
            let header = match mode {
                Serve::Full | Serve::Stall => format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                ),
                Serve::DeclaredLength(len) => {
                    format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n")
                }
                Serve::UntilClose => "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_string(),
            };
            sock.write_all(header.as_bytes()).await.unwrap();
            match mode {
                Serve::Stall => {
                    let _ = sock.write_all(&body[..body.len() / 2]).await;
                    let _ = sock.flush().await;
                    tokio::time::sleep(Duration::from_secs(30)).await;
                }
                _ => {
                    let _ = sock.write_all(&body).await;
                    let _ = sock.shutdown().await;
                }
            }
        });
        format!("http://{addr}/artifact.bin")
    }

    fn body(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    // ── Manifest ──────────────────────────────────────────────────────────────

    #[test]
    fn embedded_manifest_parses_and_validates() {
        let m = manifest().expect("embedded manifest");
        assert_eq!(m.schema_version, 1);
        assert!(m.artifacts.len() >= 16);
        for a in &m.artifacts {
            if let Some(h) = &a.sha256 {
                assert!(is_sha256_hex(h), "{}", a.id);
            } else {
                assert!(a.sha256_note.as_deref().is_some_and(|n| !n.is_empty()));
            }
        }
    }

    #[test]
    fn contract_fixture_parses_with_the_runtime_types() {
        let fixture = include_str!("../../../contracts/fixtures/download-manifest.sample.json");
        let m = parse_manifest(fixture).expect("contract fixture");
        assert_eq!(m.artifacts.len(), 3);
        assert!(m.artifacts.iter().any(|a| a.sha256.is_none()));
        assert!(m
            .artifacts
            .iter()
            .any(|a| a.acquisition == Acquisition::Manual));
    }

    #[test]
    fn every_download_tool_has_manifest_entries_and_vice_versa() {
        let m = manifest().unwrap();
        for tool in DOWNLOAD_TOOLS {
            let specs = tool_artifacts(m, tool);
            assert!(!specs.is_empty(), "{tool} has no manifest entry");
            assert!(specs.iter().any(|s| s.kind != ArtifactKind::VoiceConfig));
        }
        for a in &m.artifacts {
            if a.acquisition == Acquisition::Download {
                assert!(DOWNLOAD_TOOLS.contains(&a.tool.as_str()), "{} unused", a.id);
            }
        }
    }

    #[test]
    fn manifest_install_paths_match_paths_check_setup_reads() {
        let m = manifest().unwrap();
        let path_of = |tool: &str, kind: ArtifactKind| {
            tool_artifacts(m, tool)
                .into_iter()
                .find(|a| a.kind == kind)
                .and_then(|a| a.install_path.clone())
                .unwrap()
        };
        assert_eq!(
            path_of("whisper_model_base_en", ArtifactKind::Model),
            "whisper/ggml-base.en.bin"
        );
        assert_eq!(
            path_of("kokoro_model", ArtifactKind::Model),
            "kokoro/kokoro-v1.0.onnx"
        );
        assert_eq!(
            path_of("kokoro_voices", ArtifactKind::VoiceModel),
            "kokoro/voices.bin"
        );
        assert_eq!(
            path_of("piper_windows", ArtifactKind::Archive),
            "piper/runtime"
        );
        for vid in KNOWN_VOICE_IDS {
            let model = format!("piper/voices/{vid}.onnx");
            let config = format!("piper/voices/{vid}.onnx.json");
            for expected in [model, config] {
                assert!(
                    m.artifacts
                        .iter()
                        .any(|a| a.install_path.as_deref() == Some(&expected)),
                    "missing {expected}"
                );
            }
        }
    }

    #[test]
    fn voice_configs_install_before_models() {
        let m = manifest().unwrap();
        let specs = tool_artifacts(m, "piper_voice_amy");
        assert_eq!(specs[0].kind, ArtifactKind::VoiceConfig);
        assert_eq!(specs[1].kind, ArtifactKind::VoiceModel);
    }

    fn sample_manifest(
        edit: impl FnOnce(&mut serde_json::Value),
    ) -> Result<DownloadManifest, String> {
        let mut v = serde_json::json!({
            "schema_version": 1,
            "updated": "2026-10-30",
            "artifacts": [{
                "id": "a", "tool": "t", "label": "A", "kind": "model",
                "acquisition": "download",
                "url": "https://example.test/v1/a.bin", "version": "v1", "revision": null,
                "size_bytes": 3, "sha256": sha256_hex(b"abc"),
                "sha256_source": "test", "sha256_note": null,
                "license": "MIT", "license_url": "https://example.test/license",
                "platforms": ["any"], "prerequisites": [],
                "install_path": "models/a.bin", "archive": null
            }]
        });
        edit(&mut v["artifacts"][0]);
        parse_manifest(&v.to_string())
    }

    #[test]
    fn manifest_validation_rejects_unsafe_entries() {
        assert!(sample_manifest(|_| {}).is_ok());
        assert!(sample_manifest(|a| a["url"] = "http://example.test/a.bin".into()).is_err());
        assert!(
            sample_manifest(|a| a["url"] = "https://github.com/o/r/releases/latest/a".into())
                .is_err()
        );
        assert!(sample_manifest(|a| a["sha256"] = "ABC".into()).is_err());
        assert!(sample_manifest(|a| a["sha256"] = serde_json::Value::Null).is_err());
        assert!(sample_manifest(|a| {
            a["sha256"] = serde_json::Value::Null;
            a["sha256_note"] = "upstream publishes none".into();
        })
        .is_ok());
        assert!(sample_manifest(|a| a["install_path"] = "../outside.bin".into()).is_err());
        assert!(sample_manifest(|a| a["install_path"] = "C:/outside.bin".into()).is_err());
        assert!(sample_manifest(|a| a["kind"] = "archive".into()).is_err());
        assert!(sample_manifest(|a| a["unexpected"] = true.into()).is_err());
    }

    #[test]
    fn safe_relative_path_accepts_only_contained_paths() {
        assert_eq!(
            safe_relative_path("piper/espeak-ng-data/voices").unwrap(),
            PathBuf::from("piper").join("espeak-ng-data").join("voices")
        );
        assert_eq!(
            safe_relative_path("a\\b").unwrap(),
            PathBuf::from("a").join("b")
        );
        for bad in [
            "",
            "/etc/passwd",
            "\\\\server\\share\\x",
            "C:\\Windows\\x.dll",
            "C:x",
            "a/../../b",
            "..",
            "file.txt:stream",
            "./",
        ] {
            assert!(safe_relative_path(bad).is_err(), "{bad:?} accepted");
        }
    }

    // ── Streaming download ────────────────────────────────────────────────────

    #[tokio::test]
    async fn matching_hash_installs_atomically() {
        let dir = TempDir::new("match");
        let data = body(300_000);
        let url = serve(data.clone(), Serve::Full).await;
        let dest = dir.0.join("model.bin");
        std::fs::write(&dest, b"old").unwrap();
        let hash = sha256_hex(&data);
        let mut last = 0;
        let fetched = fetch_verified(
            &reqwest::Client::new(),
            &url,
            Expected {
                size_bytes: data.len() as u64,
                sha256: Some(&hash),
            },
            &dest,
            |done, _| last = done,
        )
        .await
        .unwrap();
        assert_eq!(fetched.status, IntegrityStatus::Verified);
        assert_eq!(fetched.sha256, hash);
        assert_eq!(last, data.len() as u64);
        assert_eq!(std::fs::read(&dest).unwrap(), data);
        assert_eq!(dir.entries(), vec!["model.bin"]);
    }

    #[tokio::test]
    async fn mismatched_hash_discards_download_and_keeps_existing_file() {
        let dir = TempDir::new("mismatch");
        let data = body(10_000);
        let url = serve(data.clone(), Serve::Full).await;
        let dest = dir.0.join("model.bin");
        std::fs::write(&dest, b"previous good copy").unwrap();
        let wrong = sha256_hex(b"something else");
        let err = fetch_verified(
            &reqwest::Client::new(),
            &url,
            Expected {
                size_bytes: data.len() as u64,
                sha256: Some(&wrong),
            },
            &dest,
            |_, _| {},
        )
        .await
        .unwrap_err();
        assert_eq!(
            err,
            FetchError::HashMismatch {
                expected: wrong,
                actual: sha256_hex(&data)
            }
        );
        assert_eq!(std::fs::read(&dest).unwrap(), b"previous good copy");
        assert_eq!(dir.entries(), vec!["model.bin"]);
    }

    #[tokio::test]
    async fn unpinned_hash_installs_as_unverified_with_computed_hash() {
        let dir = TempDir::new("unverified");
        let data = body(4096);
        let url = serve(data.clone(), Serve::Full).await;
        let dest = dir.0.join("voices.bin");
        let fetched = fetch_verified(
            &reqwest::Client::new(),
            &url,
            Expected {
                size_bytes: data.len() as u64,
                sha256: None,
            },
            &dest,
            |_, _| {},
        )
        .await
        .unwrap();
        assert_eq!(fetched.status, IntegrityStatus::Unverified);
        assert_eq!(fetched.sha256, sha256_hex(&data));
        assert!(dest.exists());
    }

    #[tokio::test]
    async fn declared_length_over_limit_is_rejected_before_writing() {
        let dir = TempDir::new("too-large-header");
        let data = body(2048);
        let url = serve(data, Serve::Full).await;
        let err = fetch_verified(
            &reqwest::Client::new(),
            &url,
            Expected {
                size_bytes: 1024,
                sha256: None,
            },
            &dir.0.join("x.bin"),
            |_, _| {},
        )
        .await
        .unwrap_err();
        assert_eq!(err, FetchError::TooLarge { limit: 1024 });
        assert!(dir.entries().is_empty());
    }

    #[tokio::test]
    async fn undeclared_body_over_limit_is_aborted_and_cleaned_up() {
        let dir = TempDir::new("too-large-stream");
        let url = serve(body(200_000), Serve::UntilClose).await;
        let err = fetch_verified(
            &reqwest::Client::new(),
            &url,
            Expected {
                size_bytes: 50_000,
                sha256: None,
            },
            &dir.0.join("x.bin"),
            |_, _| {},
        )
        .await
        .unwrap_err();
        assert_eq!(err, FetchError::TooLarge { limit: 50_000 });
        assert!(dir.entries().is_empty());
    }

    #[tokio::test]
    async fn truncated_body_is_rejected_and_cleaned_up() {
        let dir = TempDir::new("truncated");
        let data = body(5000);
        let url = serve(data, Serve::DeclaredLength(6000)).await;
        let dest = dir.0.join("x.bin");
        let err = fetch_verified(
            &reqwest::Client::new(),
            &url,
            Expected {
                size_bytes: 6000,
                sha256: None,
            },
            &dest,
            |_, _| {},
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                err,
                FetchError::Request(_) | FetchError::SizeMismatch { .. }
            ),
            "{err:?}"
        );
        assert!(dir.entries().is_empty());
    }

    #[tokio::test]
    async fn short_body_with_honest_length_is_a_size_mismatch() {
        let dir = TempDir::new("short");
        let url = serve(body(100), Serve::Full).await;
        let err = fetch_verified(
            &reqwest::Client::new(),
            &url,
            Expected {
                size_bytes: 200,
                sha256: None,
            },
            &dir.0.join("x.bin"),
            |_, _| {},
        )
        .await
        .unwrap_err();
        assert_eq!(
            err,
            FetchError::SizeMismatch {
                expected: 200,
                received: 100
            }
        );
        assert!(dir.entries().is_empty());
    }

    #[tokio::test]
    async fn cancelled_download_removes_partial_file() {
        let dir = TempDir::new("cancel");
        let data = body(400_000);
        let url = serve(data.clone(), Serve::Stall).await;
        let dest = dir.0.join("x.bin");
        let client = reqwest::Client::new();
        let mut fut = Box::pin(fetch_verified(
            &client,
            &url,
            Expected {
                size_bytes: data.len() as u64,
                sha256: None,
            },
            &dest,
            |_, _| {},
        ));
        // Drive the download until its partial file exists, then drop the
        // future mid-stream, as happens when the command is cancelled.
        let mut saw_partial = false;
        for _ in 0..250 {
            tokio::select! {
                r = &mut fut => panic!("download finished while stalled: {r:?}"),
                _ = tokio::time::sleep(Duration::from_millis(20)) => {}
            }
            if dir.entries().iter().any(|n| n.ends_with(".part")) {
                saw_partial = true;
                break;
            }
        }
        assert!(saw_partial, "partial file never appeared");
        drop(fut);
        assert!(dir.entries().is_empty(), "{:?}", dir.entries());
    }

    #[tokio::test]
    async fn stale_partials_from_a_crash_are_removed() {
        let dir = TempDir::new("stale");
        std::fs::write(dir.0.join(".x.bin.1234.part"), b"junk").unwrap();
        std::fs::write(dir.0.join(".other.bin.1234.part"), b"keep").unwrap();
        let data = body(10);
        let url = serve(data.clone(), Serve::Full).await;
        fetch_verified(
            &reqwest::Client::new(),
            &url,
            Expected {
                size_bytes: 10,
                sha256: None,
            },
            &dir.0.join("x.bin"),
            |_, _| {},
        )
        .await
        .unwrap();
        assert_eq!(dir.entries(), vec![".other.bin.1234.part", "x.bin"]);
    }

    #[tokio::test]
    async fn production_client_refuses_plain_http() {
        let dir = TempDir::new("https-only");
        let url = serve(body(10), Serve::Full).await;
        let err = fetch_verified(
            &download_client().unwrap(),
            &url,
            Expected {
                size_bytes: 10,
                sha256: None,
            },
            &dir.0.join("x.bin"),
            |_, _| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(err, FetchError::Request(_)));
        assert!(dir.entries().is_empty());
    }

    // ── Archive extraction ────────────────────────────────────────────────────

    enum Entry<'a> {
        File(&'a str, &'a [u8]),
        Dir(&'a str),
        Symlink(&'a str, &'a str),
    }

    fn write_zip(path: &Path, entries: &[Entry]) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for e in entries {
            match e {
                Entry::File(name, data) => {
                    zip.start_file(*name, opts).unwrap();
                    zip.write_all(data).unwrap();
                }
                Entry::Dir(name) => zip.add_directory(*name, opts).unwrap(),
                Entry::Symlink(name, target) => zip.add_symlink(*name, *target, opts).unwrap(),
            }
        }
        zip.finish().unwrap();
    }

    fn limits(max_bytes: u64) -> ArchiveSpec {
        ArchiveSpec {
            max_entries: 64,
            max_uncompressed_bytes: max_bytes,
            entrypoint: "piper.exe".into(),
        }
    }

    #[test]
    fn archive_extracts_into_place_and_replaces_previous_install() {
        let dir = TempDir::new("zip-ok");
        let archive = dir.0.join("a.zip");
        write_zip(
            &archive,
            &[
                Entry::Dir("piper/"),
                Entry::File("piper/piper.exe", b"exe"),
                Entry::File("piper/espeak-ng-data/phontab", b"data"),
            ],
        );
        let install = dir.0.join("runtime");
        std::fs::create_dir_all(&install).unwrap();
        std::fs::write(install.join("stale.dll"), b"old").unwrap();

        extract_zip_safely(&archive, &install, &limits(1024)).unwrap();
        assert_eq!(std::fs::read(install.join("piper.exe")).unwrap(), b"exe");
        assert_eq!(
            std::fs::read(install.join("espeak-ng-data").join("phontab")).unwrap(),
            b"data"
        );
        assert!(!install.join("stale.dll").exists());
        assert_eq!(dir.entries(), vec!["a.zip", "runtime"]);
    }

    fn assert_rejected(entries: &[Entry], limit: u64, needle: &str) {
        let dir = TempDir::new("zip-bad");
        let archive = dir.0.join("a.zip");
        write_zip(&archive, entries);
        let install = dir.0.join("runtime");
        std::fs::create_dir_all(&install).unwrap();
        std::fs::write(install.join("piper.exe"), b"previous").unwrap();

        let err = extract_zip_safely(&archive, &install, &limits(limit)).unwrap_err();
        assert!(err.contains(needle), "{err}");
        // Previous install intact, no staging left, nothing written outside.
        assert_eq!(
            std::fs::read(install.join("piper.exe")).unwrap(),
            b"previous"
        );
        assert_eq!(dir.entries(), vec!["a.zip", "runtime"]);
        assert!(!dir.0.parent().unwrap().join("evil.txt").exists());
    }

    #[test]
    fn archive_rejects_path_traversal() {
        assert_rejected(
            &[
                Entry::File("piper.exe", b"x"),
                Entry::File("../evil.txt", b"x"),
            ],
            1024,
            "traversal",
        );
    }

    #[test]
    fn archive_rejects_absolute_and_drive_paths() {
        assert_rejected(
            &[
                Entry::File("piper.exe", b"x"),
                Entry::File("/evil.txt", b"x"),
            ],
            1024,
            "Absolute",
        );
        assert_rejected(
            &[
                Entry::File("piper.exe", b"x"),
                Entry::File("C:/evil.txt", b"x"),
            ],
            1024,
            "Drive",
        );
    }

    #[test]
    fn archive_rejects_symlinks() {
        assert_rejected(
            &[
                Entry::File("piper.exe", b"x"),
                Entry::Symlink("link", "../../evil.txt"),
            ],
            1024,
            "symlink",
        );
    }

    #[test]
    fn archive_rejects_oversized_expansion() {
        let big = vec![0u8; 4096];
        assert_rejected(
            &[Entry::File("piper.exe", b"x"), Entry::File("big.bin", &big)],
            1024,
            "expands beyond",
        );
    }

    #[test]
    fn archive_rejects_too_many_entries_and_missing_entrypoint() {
        let names: Vec<String> = (0..65).map(|i| format!("f{i}")).collect();
        let entries: Vec<Entry> = names.iter().map(|n| Entry::File(n, b"x")).collect();
        assert_rejected(&entries, 1 << 20, "entries");
        assert_rejected(&[Entry::File("other.exe", b"x")], 1024, "does not contain");
    }

    // ── Integrity state ───────────────────────────────────────────────────────

    fn record(status: IntegrityStatus, size: u64) -> IntegrityRecord {
        IntegrityRecord {
            artifact_id: "a".into(),
            status,
            expected_sha256: None,
            actual_sha256: "00".into(),
            size_bytes: size,
            version: "v1".into(),
            recorded_at_ms: 1,
        }
    }

    #[test]
    fn integrity_state_reflects_record_and_disk() {
        use IntegrityState as S;
        let verified = record(IntegrityStatus::Verified, 10);
        let unverified = record(IntegrityStatus::Unverified, 10);
        let mismatch = record(IntegrityStatus::Mismatch, 10);
        assert_eq!(
            integrity_state(Some(&verified), Some(10), false),
            S::Verified
        );
        assert_eq!(
            integrity_state(Some(&unverified), Some(10), false),
            S::Unverified
        );
        assert_eq!(integrity_state(Some(&mismatch), None, false), S::Mismatch);
        assert_eq!(
            integrity_state(Some(&mismatch), Some(10), false),
            S::Mismatch
        );
        // A replaced file of another size is no longer the recorded download.
        assert_eq!(
            integrity_state(Some(&verified), Some(11), false),
            S::NotRecorded
        );
        assert_eq!(integrity_state(Some(&verified), Some(3), true), S::Verified);
        assert_eq!(integrity_state(None, Some(10), false), S::NotRecorded);
        assert_eq!(integrity_state(None, None, false), S::Missing);
        assert_eq!(integrity_state(Some(&verified), None, false), S::Missing);
    }

    #[test]
    fn integrity_records_round_trip_through_internal_settings() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);")
            .unwrap();
        let rec = record(IntegrityStatus::Unverified, 42);
        store_record(&conn, &rec);
        assert_eq!(load_record(&conn, "a"), Some(rec));
        assert!(db::get_setting(&conn, "_internal.download_integrity.a").is_some());
        assert_eq!(load_record(&conn, "missing"), None);
    }
}
