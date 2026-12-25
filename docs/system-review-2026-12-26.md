# System review update — 2026-12-26

Follow-up to the [2026-11-21 review](system-review-2026-11-21.md). It records which repair gates are closed in code, with tests, and what still needs hardware, accounts or people. "Unit-tested" means automated tests on this machine; it does not mean qualified with live services or devices.

## Repair gates

| ID | State | Evidence |
|---|---|---|
| R01 private routing | closed in code, unit-tested | `embed_text` and `summarize_session` accept only an `AuxiliaryRoute`, which only `router::authorize_auxiliary` can build after checking the routing profile. Imports re-check before every chunk, background summaries before each request. Private local mode also refuses Ollama `cloud` models, which run on ollama.com through the loopback endpoint |
| R02 redirects | closed in code, unit-tested | Ollama requests refuse redirects and ignore system proxies. Tests answer 307 and 308 for chat, embedding and summary and confirm that the redirect target is never contacted |
| R03 provider-neutral readiness | closed in code | `get_chat_readiness` drives the app, widget, status bar, voice button and transcript. Remote providers are checked for configuration only; they are not probed. Sending through a live cloud provider with Ollama stopped has not been tried |
| R04 route pinning | closed in code | The route is resolved once at admission, before the message is saved, and passed to generation |
| R05 cancellable preparation | closed in code | Recall embedding races the turn's cancellation token |
| R06 context binding | closed in code | Sharing and note commands require the selected workspace. Data already sent cannot be recalled |
| R07 error bodies | closed in code, unit-tested | Response and error bodies are bounded; details that repeat message text are withheld |
| R08 CSP and window permissions | implemented, not qualified in an installed build | Restrictive CSP and separate main/widget capabilities. Tauri app commands are not gated per window |
| R09 storage and downloads | partly closed | Downloads use a pinned manifest with hashes, limits and staged activation. The database is copied and integrity-checked before a schema upgrade; the copy is removed after seven days. **Database encryption is not implemented** |
| R10 privacy wording | closed | Onboarding, About, context permission, status bar and installer text describe the real destinations |
| R11 npm advisories | closed | Vite 8 and compatible packages; `npm audit` reports 0. Rust advisories have not been scanned |
| R12 contract validation | closed for schemas | Every fixture and the embedded manifest are validated with JSON Schema, and malformed variants must fail. This found and fixed a schema error that rejected manual downloads. Installed end-to-end tests are still missing |

## Also found and fixed

- **Windows speech could run reply text as PowerShell.** Text was placed inside a quoted script and only straight apostrophes were escaped, but PowerShell also accepts typographic ones as quotes. Scripts are now constant; text goes through stdin, and names and paths through environment values.
- The speaking-speed slider worked backwards for Kokoro and was ignored by Windows voices.
- Two speech files made in the same millisecond shared one name.

## Added

- **Speech while the reply is still being written.** Phrases are synthesized ahead and played in order; code, links, markup and emoji are not read aloud. Engines still start once per phrase; persistent workers remain S2 work.
- **MCP client, permission policy and activity ledger** (schema v10), with n8n and Zapier starting points.
- **Tools in conversation.** The model can propose one call at a time, at most three per reply, and only for tools granted in the current workspace on connected servers. External or irreversible actions always show a review card. In Private local mode, servers on other machines are never offered. A local tool may still contact the internet itself. Tool results are treated as untrusted data.
- **Silent mode, opt-in check-ins and quiet hours.** Off by default, at least 90 minutes apart, suppressed by quiet hours, Quiet focus, a pause, or an active conversation. The notification has no private content.
- Retention runs hourly as well as at startup.

## Not done

These cannot be completed or proven from source alone:

1. Database encryption, key loss and restore qualification.
2. Persistent speech workers, voice activity detection, echo and noise handling, and barge-in, with a real microphone and speakers.
3. Live checks with Ollama, paid providers, n8n and Zapier, and the OpenClaw adapter (S4).
4. Webhooks, routines, schedules, cost tracking, editor and browser context, Windows actions and the local API (S5–S6).
5. Code signing, update and rollback, clean-machine install tests, an eight-hour soak and the 20–30 person pilot (S7).
6. Meetings, Sinhala/Tamil, mobile, sync and other operating systems (S8).

## Verification

The full gate (`scripts/verify.ps1`) passed on 2026-12-26: contract checks, frontend build, 12 Node tests, Rust formatting, strict Clippy, 200 Rust tests and a debug application build. `npm audit` reports 0 advisories.

Also checked by hand: the Windows speech script produced audio, and text written to break out of it was spoken, not executed; the main window, tool approval card, check-in settings and integration presets were viewed in a browser with a simulated backend.

Not checked: the running desktop app, a real microphone or speakers, Ollama, any paid provider, any real MCP server, and an installer.
