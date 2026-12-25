# VoicePartner development handoff

Updated: **2026-12-26, Asia/Colombo**.

## Start here

Read [the current review](docs/system-review-2026-12-26.md), then [ROADMAP](ROADMAP.md). The review lists what is closed, what was added and what is not done.

## Verification

The full gate (`scripts/verify.ps1`) passed on 2026-12-26: contract checks, frontend build, 12 Node tests, Rust formatting, strict Clippy, 200 Rust tests and a debug application build. `npm audit` reports 0 advisories.

Also checked by hand: the Windows speech script produced audio, and text written to break out of it was spoken, not executed; the main window, tool approval card, check-in settings and integration presets were viewed in a browser with a simulated backend.

Not checked: the running desktop app, a real microphone or speakers, Ollama, any paid provider, any real MCP server, and an installer.

Run the full gate:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/verify.ps1
```

Do not run parallel Cargo builds against the same target folder. A debug build needs several GB; `cargo clean` in `src-tauri` frees it. Passing checks do not establish live-provider support, audio quality or release readiness.

## Next development slice

1. Try the app with a real microphone, Ollama and voices: main and widget, rapid stop, unplugging, and speech quality between phrases.
2. Add persistent speech workers, so each phrase does not restart an engine, then voice activity detection.
3. Decide on database encryption (SQLCipher on Windows, key loss, restore).
4. Qualify one local and one remote MCP server, then n8n and Zapier.
5. Then OpenClaw, routines and schedules, and signed distribution.

## Preserve

Preserve project/client isolation, monotonic snapshots, turn/audio leases, cancellation epochs, cancellable bounded Whisper execution, source revision guards, atomic document activation, model/dimension provenance, FTS5 index cleanup and secret-only credential storage. Do not reset local worktrees or publish private settings. Keep `AuxiliaryRoute` the only way to reach embeddings and summaries, keep reply text out of command lines, and keep approval commands user-only. Schema v10 is current; v8 was never released. New migrations must raise `LATEST_VERSION`.
