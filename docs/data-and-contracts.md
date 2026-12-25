# Data model and public contracts

Status: proposed v1 contracts, to implement in S0–S5. Existing commands and tables remain supported during migration. Public schemas live in the planned `contracts/schema/` directory; generate TypeScript representations and validate Rust serialization against the same fixtures in CI.

## 1. Shared conventions

- UUID strings identify local entities. Provider/external IDs are opaque strings and never parsed for meaning.
- UTC Unix milliseconds for stored timestamps; local timezone is explicit for schedules.
- Public payload keys use snake_case, matching Rust serde output; adapters translate upstream casing.
- Every command response is a value or structured error `{code, message, retryable, correlation_id}`. Error text is redacted and never contains auth headers, keys, or unbounded upstream response bodies.
- Event envelope: `{schema_version: 1, event_id, sequence, occurred_at, session_id?, turn_id?, run_id?, kind, payload}`. Sequence is monotonic within its session or run stream.
- Receivers deduplicate by ID/sequence. Snapshots include the last sequence so reconnecting clients can discard stale events.
- Proposed JSON schemas are strict for security-relevant request fields. Unknown optional response fields can be ignored by compatible consumers. Major contract changes require a version bump and fixture coverage.
- Distinguish absent, unknown, unsupported, and false. Missing usage is not zero cost; missing cancellation support is not successful cancellation.

## 2. Conversation contracts

| Type | Required content | Behavior |
|---|---|---|
| Session | ID, project ID or personal scope, partner profile, mode, timestamps | Scope changes create a fresh scoped session; don't merge client contexts |
| Turn | ID, session ID, input kind, input/final content, state, provider reference | Partial, completed, interrupted, failed are explicit |
| ProviderCapabilities | Provider/model, text/audio/vision/tools/streaming/cancel support, tested revision | Only advertise features actually qualified |
| VoiceProfile | Provider, voice ID, language, pace, supported style settings, pronunciation dictionary reference | Unsupported controls are disabled in UI |
| ContextGrant | Source, project, destination, permitted fields, lifetime, revocation time | Checked at collection, retrieval, and outbound dispatch |
| TurnMetrics | Monotonic timestamps for capture, endpointing, STT, retrieval, generation, synthesis, playback | Content-free measurement; no misleading sum of overlapping stages |

Backend conversation states: idle, listening, transcribing, generating, speaking, cancelling, failed. Generation and playback may overlap; the snapshot represents their separate substate rather than mutually exclusive UI booleans.

Current S1 bridge (2026-10-25): `get_conversation_snapshot` and `conversation:snapshot` expose a process-monotonic `revision`, project/session IDs, accepted messages, streaming text, generation/error state, active-turn cancellation state and `audio: {listening, transcribing, speaking}`. Both views subscribe before hydration and discard older/equal revisions or a different project. Backend messages replace the local transcript rather than appending duplicate tokens. Failed partial output remains visible, and command leases publish terminal state on early exit. Audio owners release only their own phase; reopening a view recovers audio state from the same revisioned snapshot. Speech audition takes the same admission lease as chat and recording. This bridge sends full snapshots and is not yet the canonical durable event envelope below. Large-session serialization and hardware recovery qualification remain open.

Speech uses the cancellation epoch captured before command admission, so a queued synthesis task cannot sample a newer epoch and speak after Stop. Whisper uses an owned asynchronous subprocess: cancellation kills/reaps the direct child and returns an empty transcript; output pipes and transcript reads are bounded to 1 MiB each, and temporary transcript files are cleaned on exit. Descendant process-tree supervision is not implemented; configured executables should be direct Whisper binaries rather than spawning wrappers. Capture worker errors signal stop and release listening state; automatic completion before submission reports that the recording must be retried rather than silently sending a message. Intentional cancellation returns quietly.

Canonical events include `session.snapshot`, `turn.started`, `transcript.partial`, `transcript.final`, `response.delta`, `speech.started`, `speech.progress`, `turn.completed`, `turn.interrupted`, and `turn.failed`. A turn has one terminal result. Outdated worker output cannot append to a newer turn.

Interruption retains generated text for history with an interrupted marker and spoken offset. Conversational context marks which text the user actually heard. Never assume unplayed instructions were communicated.

## 3. Integration and execution contracts

| Type | Fields |
|---|---|
| IntegrationConnection | `id`, `adapter_id`, `display_name`, `endpoint` or local process spec, `credential_ref`, `enabled`, connection locality, downstream data policy, health, supported/tested version |
| Capability | Namespaced ID, connection ID, kind `tool/workflow/agent`, input/output schemas, schema revision/hash, effect classification, supported lifecycle operations, destinations |
| ExecutionRequest | Request ID, capability ID, project/session scope, structured arguments or objective, explicit context references, grant ID, deadline, budget limit, ancestry |
| ExecutionRun | Local/external IDs, request ID, executor identity, scope, immutable approved request hash, state, sequence, timestamps, verification state, artifact references, usage |
| ApprovalRequest | ID, run ID, operation hash, exact target/action, change preview, data destination, expiry, downstream approval reference, decision |
| ExecutionResult | Outcome, bounded textual summary, artifacts, verification evidence, external references, limitations, usage provenance |
| ScheduleBinding | Local ID, owner `voicepartner/external`, workflow revision, timezone, schedule definition, external schedule ID, grant, state |

Tool annotations from MCP are hints. Local policy assigns final effect classification. Unclassified capabilities default to review-required and cannot receive standing mutation grants.

Current S3.3–S3.4 implementation (2026-10-30, unit-tested against fakes, not live-qualified): MCP connections reuse `IntegrationConnection` (plus transport, server identity, last contact/error), ledger entries reuse `ExecutionRun` (plus connection, tool, effect class, grant/approval IDs, dispatch/completion times, bounded summary/error), and approvals reuse `ApprovalRequest` (plus connection, tool, project, effect, argument hash and a `consumed` state; see `contracts/schema/approval-request.schema.json`). Effect classes are `read`, `reversible_write`, `external_send`, `irreversible`; unreviewed tools are `irreversible`. Approval TTL is ten minutes. Lifecycle transitions are validated with `RunState::may_transition_to`. Details: [integrations §8](integrations.md#8-current-implementation-s33s34-2026-10-30).

### Run lifecycle

```mermaid
stateDiagram-v2
    [*] --> queued
    queued --> awaiting_approval
    awaiting_approval --> queued: approved unchanged request
    awaiting_approval --> cancelled: declined or expired
    queued --> running: accepted by executor
    running --> awaiting_approval: downstream review
    running --> succeeded: terminal result and verification
    running --> failed: confirmed failure
    running --> cancellation_requested
    cancellation_requested --> cancelled: confirmed stopped
    cancellation_requested --> succeeded: finished before cancellation
    cancellation_requested --> failed: confirmed failure
    running --> outcome_unknown: lost result after possible dispatch
    cancellation_requested --> outcome_unknown: no stop confirmation
    outcome_unknown --> succeeded: reconciled
    outcome_unknown --> failed: reconciled
    outcome_unknown --> cancelled: reconciled
```

An RPC timeout is not a terminal remote failure. Do not map it to success, cancellation, or permission to retry. A provider can report completion while verification is still pending; preserve raw reported state separately from the normalized user-facing outcome.

Persist queued request and stable dispatch correlation before network submission. Persist returned external ID before showing acceptance. Engines without idempotent submission or lookup keep uncertain submissions in `outcome_unknown`; never invent exactly-once execution.

Approvals bind the connection, capability revision, project, normalized arguments, target, and approved context destinations. Any change invalidates approval. Default interactive review expires after ten minutes; recheck at dispatch. One-use grants are consumed transactionally. Saved workflow grants bind to workflow revision and parameter scope.

### Adapter interface

| Operation | Requirement |
|---|---|
| `inspect_connection` | Version, health, locality facts, supported operations; no write actions |
| `discover_capabilities` | Bounded pages; namespaced IDs and schema revisions |
| `validate_request` | Input and scope validation without executing |
| `submit` | Return accepted external identity, terminal result, or ambiguous dispatch |
| `observe` | Progress/events or polling through the same normalized contract |
| `cancel` | `confirmed`, `requested`, `unsupported`, or `unknown` |
| `reconcile` | Inspect known run/correlation after restart or loss |
| `respond_to_approval` | Only for adapters with verified downstream approval binding |
| `disconnect` | Revoke local admission and close owned resources; report surviving jobs |

There is no default implementation that claims success for unsupported operations. Local model adapters and automation adapters are different interfaces.

## 4. Frontend, local API and MCP exposure

Keep current Tauri commands behind wrappers while migrating. New command groups:

- Conversation: session snapshot/create/close, submit text, start/stop capture, cancel turn, set mode.
- Providers: inspect/list/configure, store/delete credential, choose profile, query usage.
- Integrations: list/configure/test/discover/enable/disable; tests are read-only.
- Executions: validate/submit/list/get/cancel, review/approve/deny.
- Projects: create/select, grant sources, ingest/search/remove documents.
- Memory: list/edit/pin/correct/forget, toggle retention.
- Routines: save reviewed workflow, create/update/disable schedule.

Current S3 provider slice (2026-10-30, unit-tested with fake HTTP servers, not live-qualified): chat generation goes through a provider interface (`src-tauri/src/llm/provider.rs`) with Ollama NDJSON, OpenAI-compatible Chat Completions SSE and Anthropic Messages SSE adapters. Commands: `get_provider_settings`, `set_routing_profile`, `set_active_provider`, `configure_provider`, `set_provider_key`, `clear_provider_key`, `has_provider_key`; none returns a key. Settings rows: `provider.routing_profile` (`local` default, `hybrid`, `cloud`; unknown values read as `local`), `provider.active` (`ollama` default), and `provider.<id>.base_url|model|credential_ref` for `openai_compatible` and `anthropic`; Ollama keeps `endpoint`/`model`. Keys are stored only in Windows Credential Manager (service `VoicePartner`) under a reference bound to the destination host, so a changed base URL never receives an earlier key. Routing fails closed: `local` admits only Ollama on a loopback address; an OpenAI-compatible server on loopback is "loopback_unverified" and also refused. No provider falls back to another. The view exposes the active data destination (host and locality). Remote clients disable redirects, require https outside loopback, bound error bodies and redact keys from errors. Usage/budget fields, provider capability qualification and routing of embedding/summarization remain open; those still call local Ollama directly.

Local API v1, disabled by default, reuses these services:

| Route | Result |
|---|---|
| `GET /v1/health` | Minimal authenticated health/version; no user content |
| `POST /v1/sessions` | Create a session within client grant |
| `POST /v1/sessions/{id}/turns` | Admit a text turn |
| `POST /v1/executions` | Submit an explicitly scoped operation |
| `GET /v1/executions/{id}` | Scoped run snapshot |
| `POST /v1/executions/{id}/cancel` | Cancellation request and truthful status |
| `GET /v1/events` | Authenticated scoped event stream |

A client cannot approve its own elevated request. Native user review is the approval authority unless a pre-existing grant covers the operation. Rate-limit local API clients and return bounded payloads.

The optional MCP server projects `task_submit`, `task_status`, `task_cancel`, `project_context_search`, and `notification_request` with per-client scopes. Personal memory is not exposed by default. Notification requests respect quiet hours and are rate-limited. Incoming requests cannot recursively select the same VoicePartner endpoint as executor; ancestry checks and a default maximum delegation depth of three apply.

## 5. Persistent schema

Retain existing `settings`, `sessions`, `turns`, `memories`, and `schema_version` through migration. Proposed additions:

| Tables | Stored purpose | Key constraints |
|---|---|---|
| `projects`, `project_sources` | Client workspace and allowed roots | Stable IDs, canonical paths, no implicit global access |
| `partner_profiles`, `voice_profiles` | Identity and voice preferences | One selected profile per session |
| `documents`, `document_chunks` | Stable source, content hash, revision, page/section positions, ingestion state | Source identity is not filename; active revision selected atomically |
| `memory_provenance`, `embedding_indexes` | Origin, project, fact status, model/version/dimensions | Incompatible embeddings are excluded and queued for rebuild |
| `integration_connections`, `capability_snapshots` | Metadata, credential references, tested protocol/schema | No plaintext secrets |
| `permission_grants`, `approval_requests` | Bound scopes and decisions | Expiry/revocation checked transactionally |
| `execution_runs`, `execution_events`, `artifacts` | Durable lifecycle and evidence | Request-ID uniqueness, monotonic run sequences |
| `routines`, `schedule_bindings` | Reviewed reusable work and owner mapping | One active owner per schedule binding |
| `usage_records` | Provider/tool usage and estimated/reported cost | Unknown is nullable, never zero by default |
| FTS5 and vector tables | Lexical and vector retrieval | Project/model filtering before ranking and context construction |

Store money as integer micro-units plus currency and provenance, not floating-point totals. Cost limits cover only observable/enforceable costs; external-service caps are shown separately.

Sensitive retained text and indexes reside in the encrypted DB. Artifacts stay in approved project/output locations and have a disclosed retention policy. Index deletion, summary deletion, and conversation deletion are related but explicit operations; see [privacy](security-and-privacy.md).

## 6. Migration sequence

1. Inventory data, model paths, and schema v6; create a verified backup and restore point.
2. Append transactional migration v7 for project IDs, partner settings, turn lifecycle metadata, and provenance defaults. Assign old content to a clearly labeled personal/default workspace; never infer client identity.
3. Add v10 connection, grants, approvals, runs/events, and usage tables for integration work. Implemented 2026-10-30 as `integration_connections`, `capability_snapshots` (discovery cache with `schema_hash` and the user's per-hash effect review), `permission_grants`, `approval_requests`, `execution_runs` and `execution_events`, in one transaction; ledger rows have no foreign key so history survives removing a connection. `usage_records` is not part of v10 and remains planned.
4. Add v9 document identity, versioned chunks, FTS5 and the qualified vector schema. Rebuild derived indexes in a resumable background job.
5. Convert SQLite to SQLCipher using a new DB file, key in Windows credential store, row-count/integrity checks, and atomic switch. Test SQLCipher + FTS5 + vector extension compatibility in S0 before committing dependencies.
6. Keep legacy embeddings with unknown model provenance out of semantic comparisons; rebuild from retained source text. Lexical retrieval provides a disclosed interim path.
7. On failure, leave the original usable and report recovery. Do not leave half-applied schema, silently drop data, or claim encryption before verification.

Schema version numbers after v6 are reserved by this plan; implement them sequentially and never modify an applied migration. Encryption conversion has its own journal and is not just a schema-version increment. Existing plaintext backups require explicit retention choice and are never called encrypted.

Implemented v9 (unit-tested, not live-qualified): `documents` holds a stable document ID per project and source name, the active and latest revision numbers, and the SHA-256 of the extracted text for the active revision. Document chunks remain rows in `memories` with `document_id`, `document_revision` and `chunk_index`; only chunks of the active revision are listed or retrieved. Every vector row records `embedding_model` and `embedding_dim`; v9 backfills existing vectors with the configured `embedding_model` setting (default `nomic-embed-text`), leaves empty or ragged blobs and a blank setting as unknown provenance, and backfills legacy documents as revision 1 without a content hash. `memory_fts` is a contentless FTS5 table (porter/unicode61) keyed through `memory_fts_rows`, whose integer keys survive VACUUM, and is kept in sync by insert/update/delete triggers on `memories`. Source identity is still the display name within a project; path-based source grants remain planned.

Retrieval (`memory::retrieval::retrieve`) takes an explicit project ID and embedding model. It fuses up to 50 BM25 candidates with up to 50 exact cosine candidates using reciprocal rank fusion (k = 60). The vector scan only compares rows with the same model and dimension, reads 256 rows per connection-lock acquisition and scores them outside the lock, then re-reads the winners so rows deleted mid-search are not returned. Ties are broken by vector score, recency and ID. Hits carry a citation (source name, document ID, revision, chunk index) that prompt assembly prints as `[source · rev N · part M]`. Lexical-only recall works when the query embedding is unavailable or a stored vector is incompatible. The scan is still linear in a project's compatible vectors; a qualified vector index remains planned.

Interim S1 write invalidation uses persisted `_internal.memory_revision.*` settings rather than consuming a reserved migration number. Keys encode project/source components as JSON, and revision values are opaque UUIDs. Deletion/invalidation and guarded writes are transactional. Move this state into the qualified versioned document/retention model when that migration is implemented; do not expose it through user-editable preferences.

## 7. Worker protocol

Workers exchange a versioned readiness/capability handshake, request IDs, audio format, bounded input, progress/results, cancel, and shutdown. Use framed messages and bounded PCM payloads over a private process transport. Logs use stderr; protocol output is separate. Do not assume standard whisper CLI accepts a persistent streaming protocol: package a tested wrapper/server adapter.

Whisper and Kokoro load models once per worker instance. Parent owns lifecycle and checks exact worker/model hashes. Cancellation stops queued outputs and late results are discarded by turn/request ID. A worker crash generates an error event and cleanup; restart is bounded, with no infinite crash loop.
