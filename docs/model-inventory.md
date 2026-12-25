# Download and model inventory

Status date: 2026-10-30 (S0.4). The machine-readable source of truth is [`src-tauri/resources/download-manifest.json`](../src-tauri/resources/download-manifest.json), embedded into the app with `include_str!` and validated against [`contracts/schema/download-manifest.schema.json`](../contracts/schema/download-manifest.schema.json) rules by Rust unit tests and `scripts/verify-contracts.ps1`. This page is a readable copy; when they differ, the manifest wins and this page is stale.

Evidence level: the hashes below were read from upstream metadata on 2026-10-30. The download, verification and extraction code is unit-tested against a local fake HTTP server and synthetic archives. No artifact has been downloaded and verified by the app on a real machine (not live-qualified).

## How hashes were obtained

| Source label | Meaning |
|---|---|
| `huggingface-lfs-oid` | SHA-256 of the LFS object, from `https://huggingface.co/api/models/<repo>/tree/<revision>/<path>` (`lfs.oid`). |
| `derived-from-git-blob` | Small non-LFS file. Hugging Face publishes only its Git blob SHA-1. The file was fetched at the pinned tag, its Git blob SHA-1 was checked against the tree `oid`, and its SHA-256 was computed from those verified bytes. |
| `github-release-digest` | The `digest` field of the release asset from `https://api.github.com/repos/<owner>/<repo>/releases/tags/<tag>`. |
| `null` | Upstream publishes no hash for this asset (GitHub reports `digest: null`, no checksum file). The app installs it only with an explicit **unverified** status and records the computed SHA-256. A hash is never invented. |

## Artifacts fetched by `download_tool`

| Tool ID | Artifact | Version / revision | Size (bytes) | SHA-256 | License | Installs to (`<app data>/tools/`) |
|---|---|---|---:|---|---|---|
| `piper_windows` | [`piper_windows_amd64.zip`](https://github.com/rhasspy/piper/releases/download/2023.11.14-2/piper_windows_amd64.zip) | `2023.11.14-2` | 22,477,236 | **null** (no digest/checksum published) | MIT (Piper); bundled eSpeak NG / ONNX Runtime files carry their own licenses; review required | `piper/runtime/` (archive, entrypoint `piper.exe`) |
| `piper_voice_amy` | `en_US-amy-medium.onnx` | `v1.0.0` @ `375a0fe` | 63,201,294 | `b3a6e47b57b8c7fbe6a0ce2518161a50f59a9cdd8a50835c02cb02bdd6206c18` (LFS) | Dataset license not stated ("See URL": mimic3-voices); review required | `piper/voices/` |
| `piper_voice_amy` | `en_US-amy-medium.onnx.json` | `v1.0.0` @ `375a0fe` | 4,882 | `95a23eb4d42909d38df73bb9ac7f45f597dbfcde2d1bf9526fdeaf5466977d77` (derived) | as above | `piper/voices/` |
| `piper_voice_lessac` | `en_US-lessac-medium.onnx` | `v1.0.0` @ `375a0fe` | 63,201,294 | `5efe09e69902187827af646e1a6e9d269dee769f9877d17b16b1b46eeaaf019f` (LFS) | Blizzard 2013 Lessac dataset license; review required | `piper/voices/` |
| `piper_voice_lessac` | `en_US-lessac-medium.onnx.json` | `v1.0.0` @ `375a0fe` | 4,885 | `efe19c417bed055f2d69908248c6ba650fa135bc868b0e6abb3da181dab690a0` (derived) | as above | `piper/voices/` |
| `piper_voice_ryan` | `en_US-ryan-medium.onnx` | `v1.0.0` @ `375a0fe` | 63,201,294 | `abf4c274862564ed647ba0d2c47f8ee7c9b717d27bdad9219100eb310db4047a` (LFS) | CC BY-NC-SA 4.0 (non-commercial) | `piper/voices/` |
| `piper_voice_ryan` | `en_US-ryan-medium.onnx.json` | `v1.0.0` @ `375a0fe` | 4,883 | `44034c056cb15681b2ad494307c7f3f2e4499d1253c700c711fa0a4607ffe78d` (derived) | as above | `piper/voices/` |
| `piper_voice_alan` | `en_GB-alan-medium.onnx` | `v1.0.0` @ `375a0fe` | 63,201,294 | `0a309668932205e762801f1efc2736cd4b0120329622adf62be09e56339d3330` (LFS) | Dataset license not stated ("See URL": mimic3-voices apope_low); review required | `piper/voices/` |
| `piper_voice_alan` | `en_GB-alan-medium.onnx.json` | `v1.0.0` @ `375a0fe` | 4,888 | `c0f0d124e5895c00e7c03b35dcc8287f319a6998a365b182deb5c8e752ee8c1e` (derived) | as above | `piper/voices/` |
| `piper_voice_priyamvada` | `hi_IN-priyamvada-medium.onnx` | `v1.0.0` @ `375a0fe` | 63,516,050 | `aa63bcf2cd493b55a450f280e23cf77f03afc9af7015e6e5acd43b652f166c88` (LFS) | CC BY-NC-SA 4.0 (non-commercial) | `piper/voices/` |
| `piper_voice_priyamvada` | `hi_IN-priyamvada-medium.onnx.json` | `v1.0.0` @ `375a0fe` | 4,973 | `5efc0ccf7529f3528996d46e0fac1f969f681d44a8e55bfa6236ff8841b5d52d` (derived) | as above | `piper/voices/` |
| `piper_voice_pratham` | `hi_IN-pratham-medium.onnx` | `v1.0.0` @ `375a0fe` | 63,516,050 | `169964b0871667f6793416d4b35e97357a68ba1ad01df8580c28048989ee7693` (LFS) | CC BY-NC-SA 4.0 (non-commercial) | `piper/voices/` |
| `piper_voice_pratham` | `hi_IN-pratham-medium.onnx.json` | `v1.0.0` @ `375a0fe` | 4,970 | `b68edd2cd7950dd436314013b7cd12e9699e5a3f6fe5af5af94294cf6aa7b9fd` (derived) | as above | `piper/voices/` |
| `whisper_model_base_en` | [`ggml-base.en.bin`](https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-base.en.bin) | commit `5359861c` | 147,964,211 | `a03779c86df3323075f5e796cb2ce5029f00ec8869eee3fdfb897afe36c6d002` (LFS) | MIT | `whisper/ggml-base.en.bin` |
| `kokoro_model` | [`kokoro-v1.0.onnx`](https://github.com/thewh1teagle/kokoro-onnx/releases/download/model-files-v1.0/kokoro-v1.0.onnx) | `model-files-v1.0` | 325,532,387 | **null** (no digest/checksum published) | Apache-2.0 weights (hexgrad/Kokoro-82M); kokoro-onnx MIT; review required | `kokoro/kokoro-v1.0.onnx` |
| `kokoro_voices` | [`voices-v1.0.bin`](https://github.com/thewh1teagle/kokoro-onnx/releases/download/model-files-v1.0/voices-v1.0.bin) | `model-files-v1.0` | 28,214,398 | **null** (no digest/checksum published) | Apache-2.0 voices; kokoro-onnx MIT; review required | `kokoro/voices.bin` |

Piper voice URLs use the `v1.0.0` tag of `rhasspy/piper-voices` (commit `375a0fe641dea077c2a47b4e9a056d6da521eed3`). Platform: any (ONNX data). Prerequisite: the Piper runtime.

## Recommended, not downloaded

| Tool | Artifact | Version | Size (bytes) | SHA-256 | License | Notes |
|---|---|---|---:|---|---|---|
| `whisper_binary` | [`whisper-bin-x64.zip`](https://github.com/ggml-org/whisper.cpp/releases/download/b5454/whisper-bin-x64.zip) | `v1.9.5` (build `b5454`) | 8,928,640 | `6ba69e3482d7826214f90a6a9c84ca07782aec1e1d0c6a7c30c994fd5d816ccb` (GitHub digest) | MIT | Windows x64 CPU build. The user extracts it and selects `whisper-cli.exe` with Browse; the app records nothing about this file. |

Runtime prerequisites that are not artifacts: Kokoro needs Python 3 on `PATH` plus `pip install kokoro-onnx` (with numpy); the app does not pin or install these. Piper and whisper.cpp builds are Windows x64 only in this inventory.

## Changes made while building the inventory

- The Kokoro voices URL pointed at `model-files-v1.0/voices.bin`, which returns HTTP 404; the release asset is `voices-v1.0.bin`. The file is still saved as `kokoro/voices.bin` so existing settings keep working.
- The Whisper model URL used the moving `resolve/main/` branch; it is now pinned to commit `5359861c739e955e79d9a303bcbc70fb988958b1`. No URL used a GitHub `latest` alias.
- The Piper runtime previously copied only `.exe`/`.dll` files flat into `tools/piper/`, discarding `espeak-ng-data/` and other runtime files. The whole archive now extracts to `tools/piper/runtime/`; `check_setup` still recognises the legacy `tools/piper/piper.exe`.

## Integrity behaviour

`download_tool` (in `src-tauri/src/commands/setup.rs`) applies these rules to every manifest entry:

1. Only `https` URLs: manifest validation requires them and the HTTP client is built with `https_only` (unit-tested for a direct plain-HTTP URL), with connect and read timeouts. One download per tool at a time.
2. Stream into `.<name>.<uuid>.part` in the destination directory. Reject a declared `Content-Length` above the manifest size, abort as soon as more bytes than that arrive, and require the exact size at the end.
3. Hash with SHA-256 while streaming. On a pinned hash mismatch, delete the temporary file, keep any existing copy, record `mismatch` with both hashes and report an error.
4. On success, `fsync` and rename onto the final name (atomic replace on the same volume). The temporary file is deleted on every error path and when the command future is dropped. Leftover temporary files from a crash are removed before the next attempt.
5. Archives are verified first, then extracted into a staging directory. Entries with `..`, absolute, UNC or drive paths, NTFS stream syntax, symlinks or other special Unix file types are rejected before anything is written; entry count and total uncompressed size (declared and actually written) are bounded; duplicate names fail. The previous install is moved aside, staging is renamed into place, and the old copy is deleted, or restored if the swap fails.
6. The result per artifact is stored under the `_internal.download_integrity.<artifact id>` setting, which the public settings command cannot write. `check_setup` returns it with the manifest data, and the setup panel shows **Verified**, **Unverified** (with the computed hash), **Hash mismatch**, **Not checked** (file present but not installed by a recorded download, e.g. picked with Browse or installed by an older build) or **Not installed**, plus the license.

Known limits: `check_setup` does not re-hash installed files (it compares the recorded size); the directory entry is not fsynced after rename; there is no user-facing cancel button yet, so cancellation is covered only by the dropped-future unit test; and multi-file voices are not installed as one transaction (the config installs first, so a failed model never looks installed).

## Updating an entry

1. Pin a tag or commit, never `latest` or `main`.
2. Read the hash from the metadata endpoints above. If none is published, set `"sha256": null` and explain why in `sha256_note`.
3. Update `size_bytes` exactly; it is the download size limit.
4. Run `cargo test --manifest-path src-tauri/Cargo.toml setup` and `scripts/verify-contracts.ps1`, then update this page.
