import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

// ── Types mirroring Rust structs ────────────────────────────────────────────

export interface OllamaModel {
  name: string;
  size: number;
  modified_at: string;
}

export interface Settings {
  endpoint: string;
  model: string;
  companion_name: string;
  personality: "gentle" | "playful" | "calm" | "energetic" | "mentor" | "caring";
  partner_mode: "company" | "work" | "focus";
  selected_project_id: string;
  piper_binary: string;
  piper_voice: string;
  onboarding_done: string;
  whisper_binary: string;
  whisper_model: string;
  audio_input_device: string;
  window_context_auto: string;
  window_context_allowed: string;
  voice_speed: string;
  voice_expressiveness: string;
  embedding_model: string;
  custom_system_prompt: string;
  custom_voices: string;
  kokoro_model: string;
  kokoro_voices: string;
  silent_mode: string;
  checkins_enabled: string;
  checkin_interval_minutes: string;
  quiet_hours_start: string;
  quiet_hours_end: string;
  checkins_paused_until: string;
}

export interface OllamaStatus {
  connected: boolean;
  models: OllamaModel[];
  error?: string;
}

// ── System commands ──────────────────────────────────────────────────────────

export const getOllamaStatus = (): Promise<OllamaStatus> =>
  invoke("get_ollama_status");

export interface ChatReadiness {
  ready: boolean;
  provider: ProviderKind | null;
  provider_label: string;
  model: string;
  host: string;
  locality: "local" | "loopback_unverified" | "remote" | null;
  message: string | null;
}

export const getChatReadiness = (): Promise<ChatReadiness> =>
  invoke("get_chat_readiness");

export const listModels = (): Promise<OllamaModel[]> =>
  invoke("list_models");

// ── Settings commands ────────────────────────────────────────────────────────

export const getSettings = (): Promise<Settings> =>
  invoke("get_settings");

export const updateSetting = (key: string, value: string): Promise<void> =>
  invoke("update_setting", { key, value });

export interface ProjectInfo {
  id: string;
  name: string;
  kind: "personal" | "client" | "project";
}

export interface ProjectSelection {
  project_id: string;
  session_id: string;
}

export const listProjects = (): Promise<ProjectInfo[]> => invoke("list_projects");
export const createProject = (name: string, kind: "client" | "project"): Promise<ProjectInfo> =>
  invoke("create_project", { name, kind });
export const selectProject = (projectId: string): Promise<ProjectSelection> =>
  invoke("select_project", { projectId });
export const onProjectSelected = (cb: (selection: ProjectSelection) => void): Promise<UnlistenFn> =>
  listen<ProjectSelection>("project:selected", (event) => cb(event.payload));

// ── Chat commands ────────────────────────────────────────────────────────────

export const sendMessage = (content: string, projectId: string): Promise<void> =>
  invoke("send_message", { content, projectId });

export const startNewSession = (): Promise<string> =>
  invoke("start_new_session");

export const getGreeting = (projectId: string): Promise<void> =>
  invoke("get_greeting", { projectId });

// ── TTS commands ─────────────────────────────────────────────────────────────

export const speakText = (text: string, voice: string): Promise<void> =>
  invoke("speak_text", { text, voice });

export const getSapiVoices = (): Promise<string[]> =>
  invoke("get_sapi_voices");

export interface CancellationResponse {
  generation: "requested" | "no_active_turn";
  playback: "stopped" | "idle";
}

export interface ConversationSnapshot {
  revision: number;
  project_id: string;
  session_id: string;
  messages: Array<{ id: string; role: "user" | "assistant"; content: string; timestamp: number }>;
  streaming_content: string;
  generating: boolean;
  audio: { listening: boolean; transcribing: boolean; speaking: boolean };
  error: string | null;
  active_turn_id?: string | null;
  cancellation_requested: boolean;
}

export const stopSpeaking = (): Promise<CancellationResponse> =>
  invoke("stop_speaking");

export const getConversationSnapshot = (): Promise<ConversationSnapshot> =>
  invoke("get_conversation_snapshot");

export const onConversationSnapshot = (cb: (snapshot: ConversationSnapshot) => void): Promise<UnlistenFn> =>
  listen<ConversationSnapshot>("conversation:snapshot", (event) => cb(event.payload));

// ── Voice input commands (M1) ─────────────────────────────────────────────────

export interface AudioDevice {
  name: string;
  is_default: boolean;
}

export const getAudioDevices = (): Promise<AudioDevice[]> =>
  invoke("get_audio_devices");

export const startListening = (): Promise<void> =>
  invoke("start_listening");

/** Returns the transcribed text from the recorded audio. */
export const stopListening = (): Promise<string> =>
  invoke("stop_listening");

// ── Context sharing commands (M1) ─────────────────────────────────────────────

export interface ContextStatus {
  sharing: boolean;
  window_title?: string;
  custom_note?: string;
}

export const getWindowTitle = (): Promise<string | null> =>
  invoke("get_window_title");

export const startSharingContext = (projectId: string): Promise<ContextStatus> =>
  invoke("start_sharing_context", { projectId });

export const stopSharingContext = (): Promise<void> =>
  invoke("stop_sharing_context");

export const setContextNote = (note: string, projectId: string): Promise<ContextStatus> =>
  invoke("set_context_note", { note, projectId });

// ── Event listeners ──────────────────────────────────────────────────────────

interface ProjectEvent<T> { project_id: string; payload: T }
const listenProject = <T,>(name: string, projectId: string, cb: (payload: T) => void): Promise<UnlistenFn> =>
  listen<ProjectEvent<T>>(name, (event) => {
    if (event.payload.project_id === projectId) cb(event.payload.payload);
  });

export const onChatToken = (projectId: string, cb: (token: string) => void): Promise<UnlistenFn> =>
  listenProject<string>("chat:token", projectId, cb);

export const onChatDone = (projectId: string, cb: () => void): Promise<UnlistenFn> =>
  listenProject("chat:done", projectId, cb);

export const onChatError = (projectId: string, cb: (msg: string) => void): Promise<UnlistenFn> =>
  listenProject<string>("chat:error", projectId, cb);

export const onChatCancelled = (projectId: string, cb: (turnId: string) => void): Promise<UnlistenFn> =>
  listenProject<string>("chat:cancelled", projectId, cb);

export const onSpeakStart = (cb: () => void): Promise<UnlistenFn> =>
  listen("tts:start", () => cb());

export const onSpeakEnd = (cb: () => void): Promise<UnlistenFn> =>
  listen("tts:end", () => cb());

export const onVadSpeech = (cb: (active: boolean) => void): Promise<UnlistenFn> =>
  listen<boolean>("vad:speech", (e) => cb(e.payload));

export const onTranscription = (cb: (text: string) => void): Promise<UnlistenFn> =>
  listen<string>("stt:transcription", (e) => cb(e.payload));

export const onAudioListening = (cb: (active: boolean) => void): Promise<UnlistenFn> =>
  listen<boolean>("audio:listening", (e) => cb(e.payload));

export const onAudioProcessing = (cb: (active: boolean) => void): Promise<UnlistenFn> =>
  listen<boolean>("audio:processing", (e) => cb(e.payload));

export const onAudioError = (cb: (msg: string) => void): Promise<UnlistenFn> =>
  listen<string>("audio:error", (e) => cb(e.payload));

export const onContextUpdate = (cb: (status: ContextStatus) => void): Promise<UnlistenFn> =>
  listen<ContextStatus>("context:update", (e) => cb(e.payload));

export const onSafetyShow = (projectId: string, cb: () => void): Promise<UnlistenFn> =>
  listenProject("safety:show", projectId, cb);

// ── Memory commands (M2) ─────────────────────────────────────────────────────

export interface Memory {
  id: string;
  session_id: string | null;
  content: string;
  memory_type: string;
  created_at: number;
  project_id: string;
}

export const getMemories = (): Promise<Memory[]> =>
  invoke("get_memories");

export const getMemoryCount = (): Promise<number> =>
  invoke("get_memory_count");

export const deleteMemory = (id: string, projectId: string): Promise<void> =>
  invoke("delete_memory", { id, projectId });

export const forgetAll = (projectId: string): Promise<void> =>
  invoke("forget_all", { projectId });

// ── RAG — document ingestion (M3) ────────────────────────────────────────────

export interface DocumentInfo {
  source_file: string;
  chunk_count: number;
  ingested_at: number;
}

export interface IngestProgress {
  project_id: string;
  source: string;
  current: number;
  total: number;
}

export interface IngestResult {
  project_id: string;
  source: string;
  chunks: number;
}

export const pickDocument = (): Promise<string | null> =>
  invoke("pick_document");

export const ingestDocument = (path: string, projectId: string): Promise<string> =>
  invoke("ingest_document", { path, projectId });

export const listDocuments = (): Promise<DocumentInfo[]> =>
  invoke("list_documents");

export const deleteDocument = (sourceFile: string, projectId: string): Promise<void> =>
  invoke("delete_document", { sourceFile, projectId });

export const onRagProgress = (cb: (p: IngestProgress) => void): Promise<UnlistenFn> =>
  listen<IngestProgress>("rag:progress", (e) => cb(e.payload));

export const onRagDone = (cb: (r: IngestResult) => void): Promise<UnlistenFn> =>
  listen<IngestResult>("rag:done", (e) => cb(e.payload));

export interface IngestError {
  project_id: string;
  message: string;
}

export const onRagError = (cb: (error: IngestError) => void): Promise<UnlistenFn> =>
  listen<IngestError>("rag:error", (e) => cb(e.payload));

// ── Setup / download commands (M6) ───────────────────────────────────────────

export interface SetupStatus {
  piper_ok: boolean;
  piper_voice_ok: boolean;
  whisper_model_ok: boolean;
  piper_path: string;
  whisper_model_path: string;
  voice_paths: Record<string, string>;
  // Kokoro (M6)
  kokoro_model_ok: boolean;
  kokoro_voices_ok: boolean;
  python_ok: boolean;
  kokoro_lib_ok: boolean;
  kokoro_model_path: string;
  kokoro_voices_path: string;
  /** Download manifest inventory with integrity and license per artifact (S0.4). */
  artifacts: ArtifactStatus[];
}

/** verified/unverified/mismatch come from the last recorded download. */
export type IntegrityState =
  | "verified"
  | "unverified"
  | "mismatch"
  | "not_recorded"
  | "missing"
  | "manual";

export interface ArtifactStatus {
  id: string;
  tool: string;
  label: string;
  kind: "archive" | "model" | "voice-model" | "voice-config";
  acquisition: "download" | "manual";
  url: string;
  version: string;
  revision: string | null;
  size_bytes: number;
  platforms: string[];
  prerequisites: string[];
  license: string;
  license_url: string;
  expected_sha256: string | null;
  sha256_note: string | null;
  integrity: IntegrityState;
  actual_sha256: string | null;
  recorded_at_ms: number | null;
}

export interface IntegrityRecord {
  artifact_id: string;
  status: "verified" | "unverified" | "mismatch";
  expected_sha256: string | null;
  actual_sha256: string;
  size_bytes: number;
  version: string;
  recorded_at_ms: number;
}

export interface DownloadProgress {
  tool: string;
  downloaded: number;
  total: number;
}

export interface DownloadDone {
  tool: string;
  path: string;
  integrity: IntegrityRecord[];
}

export const checkSetup = (): Promise<SetupStatus> =>
  invoke("check_setup");

export const downloadTool = (tool: string): Promise<string> =>
  invoke("download_tool", { tool });

export const pickFile = (filters: string[]): Promise<string | null> =>
  invoke("pick_file", { filters });

export const onDownloadProgress = (
  cb: (p: DownloadProgress) => void
): Promise<UnlistenFn> =>
  listen<DownloadProgress>("download:progress", (e) => cb(e.payload));

export const onDownloadDone = (
  cb: (d: DownloadDone) => void
): Promise<UnlistenFn> =>
  listen<DownloadDone>("download:done", (e) => cb(e.payload));

export const onDownloadError = (
  cb: (d: { tool: string; error: string }) => void
): Promise<UnlistenFn> =>
  listen<{ tool: string; error: string }>("download:error", (e) => cb(e.payload));

// ── Widget commands (M5) ────────────────────────────────────────────────────

export const expandToMain = (): Promise<void> =>
  invoke("expand_to_main");

export const exportConversation = (content: string, filename: string): Promise<void> =>
  invoke("export_conversation", { content, filename });

// ── History commands ──────────────────────────────────────────────────────────

export interface SessionInfo {
  id: string;
  started_at: number;
  ended_at: number | null;
  turn_count: number;
  preview: string;
  project_id: string;
  partner_mode: "company" | "work" | "focus";
}

export interface TurnInfo {
  role: "user" | "assistant";
  content: string;
  created_at: number;
}

export const listSessions = (): Promise<SessionInfo[]> =>
  invoke("list_sessions");

export const getSessionTurns = (sessionId: string): Promise<TurnInfo[]> =>
  invoke("get_session_turns", { sessionId });

// ── Global PTT shortcut events (M5) ─────────────────────────────────────────

export const onPttToggle = (cb: () => void): Promise<UnlistenFn> =>
  listen("shortcut:ptt:toggle", () => cb());

// ── Retrieval provenance and retention (S1.7 / S6.1) ─────────────────────────

/** `get_memories` rows with embedding and document provenance. */
export interface MemoryRecord extends Memory {
  source_file: string | null;
  /** Null means the memory is lexical-only (no compatible vector). */
  embedding_model: string | null;
  embedding_dim: number | null;
  document_id: string | null;
  document_revision: number | null;
  chunk_index: number | null;
}

export const getMemoryRecords = (): Promise<MemoryRecord[]> =>
  invoke("get_memories");

/** `list_documents` rows with stable identity of the active revision. */
export interface DocumentRecord extends DocumentInfo {
  document_id: string;
  revision: number;
  content_sha256: string | null;
  embedding_model: string | null;
  /** Chunks embedded by a model other than the current setting. */
  incompatible_chunks: number;
}

export const listDocumentRecords = (): Promise<DocumentRecord[]> =>
  invoke("list_documents");

/** Day limits; 0 keeps rows forever. */
export interface RetentionSettings {
  memory_days: number;
  history_days: number;
}

export interface PurgeReport {
  memories_deleted: number;
  sessions_deleted: number;
  turns_deleted: number;
}

export const getRetentionSettings = (): Promise<RetentionSettings> =>
  invoke("get_retention_settings");

export const setRetentionSettings = (memoryDays: number, historyDays: number): Promise<RetentionSettings> =>
  invoke("set_retention_settings", { memoryDays, historyDays });

export const purgeExpiredData = (): Promise<PurgeReport> =>
  invoke("purge_expired_data");

/** Deletes one past conversation's transcript; derived memories are kept. */
export const deleteSessionHistory = (sessionId: string, projectId: string): Promise<number> =>
  invoke("delete_session_history", { sessionId, projectId });
// ── Providers and routing (S3) ──────────────────────────────────────────────

export type ProviderKind = "ollama" | "openai_compatible" | "anthropic";
export type RoutingProfile = "local" | "hybrid" | "cloud";
export type ProviderLocality = "local" | "loopback_unverified" | "remote";

export interface DataDestination {
  provider: ProviderKind;
  host: string;
  origin: string;
  locality: ProviderLocality;
}

export interface ProviderInfo {
  provider: ProviderKind;
  label: string;
  base_url: string;
  model: string;
  destination: DataDestination | null;
  destination_error: string | null;
  accepts_key: boolean;
  requires_key: boolean;
  has_key: boolean;
  key_destination: string | null;
}

export interface ProviderSettingsView {
  routing_profile: RoutingProfile;
  active_provider: ProviderKind | null;
  providers: ProviderInfo[];
  route: { allowed: boolean; message: string | null; destination: DataDestination | null };
}

export const getProviderSettings = (): Promise<ProviderSettingsView> =>
  invoke("get_provider_settings");
export const setRoutingProfile = (profile: RoutingProfile): Promise<ProviderSettingsView> =>
  invoke("set_routing_profile", { profile });
export const setActiveProvider = (provider: ProviderKind): Promise<ProviderSettingsView> =>
  invoke("set_active_provider", { provider });
export const configureProvider = (
  provider: ProviderKind,
  baseUrl: string,
  model: string,
): Promise<ProviderSettingsView> =>
  invoke("configure_provider", { provider, baseUrl, model });
/** The key is sent once to the backend credential store and never returned. */
export const setProviderKey = (provider: ProviderKind, key: string): Promise<ProviderSettingsView> =>
  invoke("set_provider_key", { provider, key });
export const clearProviderKey = (provider: ProviderKind): Promise<ProviderSettingsView> =>
  invoke("clear_provider_key", { provider });
export const hasProviderKey = (provider: ProviderKind): Promise<boolean> =>
  invoke("has_provider_key", { provider });

// ── Integrations: MCP servers, grants, approvals, activity (S3.3–S3.4) ──────

export type EffectClass = "read" | "reversible_write" | "external_send" | "irreversible";

export type McpTransportSpec =
  | { kind: "stdio"; executable: string; args: string[]; cwd?: string | null }
  | { kind: "http"; url: string };

export interface McpServer {
  id: string;
  adapter_id: "mcp_stdio" | "mcp_http";
  display_name: string;
  endpoint: string | null;
  credential_ref: string | null;
  enabled: boolean;
  locality: "local_process" | "local_network" | "remote" | "unknown";
  downstream_data_policy: "local_verified" | "may_use_cloud" | "cloud" | "unknown";
  health: "unknown" | "healthy" | "degraded" | "unavailable" | "authentication_required";
  supported_version: string | null;
  transport: McpTransportSpec;
  server_name: string | null;
  server_version: string | null;
  last_contact_at: number | null;
  last_error: string | null;
  created_at: number;
  connected: boolean;
  tool_count: number;
}

export interface McpTool {
  connection_id: string;
  name: string;
  title: string | null;
  description: string | null;
  input_schema: unknown;
  schema_hash: string;
  annotation_hint: EffectClass | null;
  user_effect: EffectClass | null;
  effect: EffectClass;
  available: boolean;
  discovered_at: number;
}

export interface McpDiscoveryReport {
  server: McpServer;
  discovery: { added: string[]; changed: string[]; removed: string[] };
}

export interface CapabilityGrant {
  id: string;
  connection_id: string;
  tool_name: string;
  project_id: string;
  schema_hash: string;
  effect: EffectClass;
  created_at: number;
  expires_at: number | null;
}

export interface ToolApproval {
  id: string;
  run_id: string;
  operation_hash: string;
  target: string;
  action: string;
  change_preview: string | null;
  data_destinations: string[];
  expires_at: number;
  decision: "pending" | "approved" | "denied" | "expired";
  connection_id: string;
  tool_name: string;
  project_id: string;
  effect: EffectClass;
  state: "pending" | "approved" | "denied" | "expired" | "consumed";
  created_at: number;
}

export interface ActivityEntry {
  id: string;
  request_id: string;
  executor_id: string;
  project_id: string | null;
  state:
    | "queued"
    | "awaiting_approval"
    | "running"
    | "succeeded"
    | "failed"
    | "cancellation_requested"
    | "cancelled"
    | "outcome_unknown";
  verification_state: string;
  created_at: number;
  updated_at: number;
  connection_id: string;
  tool_name: string;
  effect: EffectClass;
  approval_id: string | null;
  dispatched_at: number | null;
  completed_at: number | null;
  summary: string | null;
  error: string | null;
}

export interface ToolCallRequest {
  server_id: string;
  tool_name: string;
  project_id: string;
  arguments: Record<string, unknown>;
  approval_id?: string | null;
}

export type ToolInvokeOutcome =
  | {
      status: "completed";
      run: ActivityEntry;
      result: { is_error: boolean; summary: string; structured_content: unknown } | null;
    }
  | { status: "approval_required"; approval: ToolApproval }
  | { status: "refused"; code: string; message: string };

export const listMcpServers = (): Promise<McpServer[]> => invoke("list_mcp_servers");

export const addMcpServer = (input: {
  display_name: string;
  transport: McpTransportSpec;
  bearer_token?: string | null;
}): Promise<McpServer> => invoke("add_mcp_server", { input });

export const removeMcpServer = (serverId: string): Promise<void> =>
  invoke("remove_mcp_server", { serverId });

export const connectMcpServer = (serverId: string): Promise<McpDiscoveryReport> =>
  invoke("connect_mcp_server", { serverId });

export const disconnectMcpServer = (serverId: string): Promise<boolean> =>
  invoke("disconnect_mcp_server", { serverId });

export const listMcpTools = (serverId: string): Promise<McpTool[]> =>
  invoke("list_mcp_tools", { serverId });

export const setMcpToolEffect = (
  serverId: string,
  toolName: string,
  schemaHash: string,
  effect: EffectClass | null,
): Promise<McpTool> =>
  invoke("set_mcp_tool_effect", { serverId, toolName, schemaHash, effect });

export const setCapabilityGrant = (
  serverId: string,
  toolName: string,
  projectId: string,
  expiresInMinutes?: number | null,
): Promise<CapabilityGrant> =>
  invoke("set_capability_grant", { serverId, toolName, projectId, expiresInMinutes });

export const revokeCapabilityGrant = (grantId: string): Promise<boolean> =>
  invoke("revoke_capability_grant", { grantId });

export const listCapabilityGrants = (projectId?: string | null): Promise<CapabilityGrant[]> =>
  invoke("list_capability_grants", { projectId });

export const requestToolApproval = (input: ToolCallRequest): Promise<ToolApproval> =>
  invoke("request_tool_approval", { input });

export const approveToolApproval = (approvalId: string): Promise<ToolApproval> =>
  invoke("approve_tool_approval", { approvalId });

export const denyToolApproval = (approvalId: string): Promise<ToolApproval> =>
  invoke("deny_tool_approval", { approvalId });

export const listToolApprovals = (pendingOnly = true): Promise<ToolApproval[]> =>
  invoke("list_tool_approvals", { pendingOnly });

export const invokeMcpTool = (input: ToolCallRequest): Promise<ToolInvokeOutcome> =>
  invoke("invoke_mcp_tool", { input });

export const listActivityLedger = (limit?: number): Promise<ActivityEntry[]> =>
  invoke("list_activity_ledger", { limit });

/** A consequential tool call proposed in chat, waiting for the user's decision. */
export interface ToolApprovalPrompt {
  approval: ToolApproval;
  request: ToolCallRequest;
}

export const onToolApproval = (projectId: string, cb: (prompt: ToolApprovalPrompt) => void): Promise<UnlistenFn> =>
  listenProject<ToolApprovalPrompt>("tool:approval", projectId, cb);
