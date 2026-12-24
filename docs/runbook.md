# SaiVa operator runbook

Build, release, runtime layout, environment variables, and troubleshooting. Values below are taken from the current tree.

## Build, test, and CI

From the repository root:

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release -p saiva-cli
```

Linux / `windows-gnu` cross clippy:

```bash
cargo clippy --workspace --all-targets --target x86_64-pc-windows-gnu -- -D warnings
```

### `.github/workflows/ci.yml`

Runs on `push` and `pull_request` with `RUSTFLAGS=-D warnings`.

| Job | Runner | Steps |
| --- | --- | --- |
| `linux` | `ubuntu-latest` | `cargo fmt --all --check`, clippy `-D warnings`, `cargo test --workspace` |
| `windows-gnu` | `ubuntu-latest` | install `gcc-mingw-w64-x86-64`, clippy for `x86_64-pc-windows-gnu` |
| `windows` | `windows-latest` | `cargo check --workspace --all-targets`, clippy, tests, `cargo build --release -p saiva-cli` |

### `.github/workflows/release.yml`

Runs on `v*` tags and `workflow_dispatch`. Builds `saiva.exe`, packages with `scripts/package-windows-release.ps1`, and uploads `dist/*.zip` plus `dist/SHA256SUMS.txt`. Tag builds also create a GitHub Release.

Authenticode signing runs only when both GitHub secrets are set:

- `WINDOWS_CERT_PFX_B64`
- `WINDOWS_CERT_PASSWORD`

If either secret is missing, the job prints an unsigned notice and continues. Do not ship self-signed certificates for distribution.

### Packaging scripts

```powershell
cargo build --release -p saiva-cli
powershell -File scripts/package-windows-release.ps1
# optional: -Binary, -OutDir, -Version
```

The ZIP contains `saiva.exe`, `Launch-SaiVa.ps1`, `LICENSE`, `README.md`, `docs/`, `Install-SaiVa.ps1`, `Uninstall-SaiVa.ps1`, and checksums in `SHA256SUMS.txt`. Models and `onnxruntime.dll` are not bundled.

Public-release prerequisites that still sit outside this repo are listed in [production-readiness.md](production-readiness.md).

## File paths and runtime layout

| Path | Purpose |
| --- | --- |
| `%USERPROFILE%\.saiva\config.toml` | User config; override with `SAIVA_CONFIG` |
| `%USERPROFILE%\.saiva\models` | Downloaded STT models; override with `SAIVA_MODEL_DIR` |
| `%USERPROFILE%\.saiva\runtime` | Extra search path for `onnxruntime.dll` |
| `%LOCALAPPDATA%\SaiVa` | Windows runtime dir (`runtime.lock`, `voiceprints.dat`, `audit.jsonl`, `memory.json`, `app_policy.json` / `.toml`, `onboarding.done`); override with `SAIVA_RUNTIME_DIR` or `SAIVA_DATA_DIR` for memory |
| `%LOCALAPPDATA%\SaiVa` | Per-user install destination used by `Install-SaiVa.ps1` |
| `\\.\pipe\saiva` | Default Windows IPC endpoint; a hashed pipe name is used when `SAIVA_RUNTIME_DIR` is set |
| `<runtime>/debug/last_vlm_frame.jpg` | Written when `SAIVA_DEBUG_FRAMES` is on and the window is not sensitive |
| `<runtime>/debug/last_uia.txt` | Matching UIA hint dump |
| `<runtime>/debug/last_audio.wav` | Written when `SAIVA_DEBUG_AUDIO` or `SAIVA_DEBUG_FRAMES` is on |

Linux runtime dir: `$XDG_RUNTIME_DIR/saiva`, else `/tmp/saiva-<uid>`.

Voiceprints default to `<runtime>/voiceprints.dat` unless `SAIVA_VOICE_AUTH_STORE` is set. Audit log defaults to `<runtime>/audit.jsonl` unless `SAIVA_AUDIT_LOG_PATH` is set.

## Environment variable reference

Boolean flags accept `1`, `true`, `yes`, or `on` unless noted.

| Variable | Default | Role |
| --- | --- | --- |
| `SAIVA_CONFIG` | `%USERPROFILE%\.saiva\config.toml` | Config file path |
| `SAIVA_MODEL_DIR` | `%USERPROFILE%\.saiva\models` | Local STT model directory |
| `SAIVA_RUNTIME_DIR` | `%LOCALAPPDATA%\SaiVa` on Windows | Runtime / lock / voiceprints / audit |
| `SAIVA_BRAIN` | unset | Override `routing.brain` (for example `openai:gpt-6-luna` or `fake:demo`) |
| `SAIVA_STT` | unset → `parakeet:v3` | Override speech engine; `fixture` selects the test ASR path |
| `SAIVA_STT_LANGUAGE` | unset | OpenAI STT language; unset / `auto` / `none` / `multi` / `multilingual` omits the field |
| `SAIVA_STT_LANG` | unset | Alias if `SAIVA_STT_LANGUAGE` is empty |
| `SAIVA_STT_PROMPT` | unset | Custom STT vocabulary prompt |
| `OPENAI_API_KEY` | unset | OpenAI / CUA key. Does not leave `fake:demo` and is never sent to a custom base URL |
| `CUSTOM_API_KEY` | unset | Custom OpenAI-compatible planner key |
| `OPENROUTER_API_KEY` | unset | OpenRouter planner key |
| `GROQ_API_KEY` | unset | Groq planner key; also used if Groq Whisper STT is selected |
| `DEEPSEEK_API_KEY` | unset | DeepSeek planner key |
| `GEMINI_API_KEY` | unset | Gemini planner key. Does not leave `fake:demo` |
| `SAIVA_NO_SETUP` | unset | Skip the first-run LLM setup popup |
| `CI` | unset | Skip the first-run LLM setup popup |
| `SAIVA_USE_CUA` | unset | Route `openai:<model>` through OpenAI Computer Use |
| `SAIVA_VISION_DETAIL` | `high` | Set `low` for low-detail screenshots |
| `SAIVA_REASONING_EFFORT` | `low` | GPT-5 / o-series effort; `none` / `off` omits the field |
| `SAIVA_SOM_OVERLAY` | enabled | Set `0` / `false` / `no` / `off` to disable SoM boxes |
| `SAIVA_VISUAL_CONTROLS` | off | HUD action effects and Stop chip |
| `SAIVA_GESTURES` | on | Smooth eased pointer motion; `0` / `off` restores instant moves |
| `SAIVA_MOUSE_SPEED` | `normal` | `slow` / `normal` / `fast` |
| `SAIVA_PARK_POINTER` | off | Park pointer after gestures |
| `SAIVA_HOTKEY` | `ctrl+alt+space` | Global quick-prompt hotkey; `off` / `none` disables. Registration failure is logged and non-fatal |
| `SAIVA_DATA_DIR` | unset | Override directory for `memory.json` |
| `SAIVA_VOICE_AUTH` | off | Enable speaker verification |
| `SAIVA_VOICE_AUTH_BACKEND` | `onnx` | `onnx` or `spectral` |
| `SAIVA_VOICE_AUTH_MODEL` | `<model_dir>/speaker_embed.onnx` | ONNX speaker model |
| `SAIVA_VOICE_AUTH_STORE` | `<runtime>/voiceprints.dat` | Voiceprint store path |
| `SAIVA_VOICE_AUTH_THRESHOLD` | `0.27` ONNX / `0.86` spectral | Cosine acceptance threshold |
| `SAIVA_VOICE_AUTH_MIN_MS` | `700` | Minimum utterance length |
| `SAIVA_VOICE_AUTH_TRUST_WINDOW_SECS` | `20` | Sliding trust window after a successful match |
| `SAIVA_AUDIT_LOG` | off | Write `audit.jsonl` |
| `SAIVA_AUDIT_LOG_PATH` | `<runtime>/audit.jsonl` | Audit log path |
| `SAIVA_APP_POLICY` | off | Enable per-app privacy policy |
| `SAIVA_APP_POLICY_FILE` | `<runtime>/app_policy.toml` if present, else `app_policy.json` | Custom policy file |
| `SAIVA_MEMLAYER_URL` | unset | Optional memlayer base URL |
| `SAIVA_MEMLAYER_TENANT` | `saiva` | Memlayer tenant |
| `SAIVA_MEMLAYER_APP` | `saiva-desktop` | Memlayer application id |
| `SAIVA_MEMLAYER_ACTOR` | Windows `USERNAME` / Unix `USER` | Memlayer actor |
| `SAIVA_MEMLAYER_TOKEN` | unset | Memlayer bearer token (or the name in `memlayer.token_env`) |
| `SAIVA_DEBUG_FRAMES` | off | Dump planner JPEG + UIA hint |
| `SAIVA_DEBUG_AUDIO` | off | Dump last STT WAV |
| `SAIVA_WHISPER_GGML` | unset | Required only for the optional `whisper-rs` feature |
| `ORT_DYLIB_PATH` | unset | Explicit ONNX Runtime library path |
| `RUST_LOG` | unset | `tracing` filter (`tracing_subscriber::EnvFilter`) |

`Launch-SaiVa.ps1` also reads the Windows User environment value of `OPENAI_API_KEY` and may write it back if the operator agrees. The native setup dialog does not.

## Key resolution and daemon reload

Planner key lookup order:

1. Config `providers.<name>.key_env`, otherwise the provider default env var (`OPENAI_API_KEY`, `OPENROUTER_API_KEY`, `GROQ_API_KEY`, `DEEPSEEK_API_KEY`, `GEMINI_API_KEY`, `CUSTOM_API_KEY`)
2. Config `providers.<name>.credential_name`, otherwise `saiva/<provider>` (`saiva/gemini` for Gemini)
3. Windows Credential Manager (Windows only)

A non-empty environment variable always wins over a saved credential. If a user reports “setup saved a key but the old key is still used”, check the matching env var first.

`AppConfig::load_effective` also:

- leaves `fake:demo` unchanged even when API keys or saved credentials exist
- keeps `voice.local_only = true` unless the user opts into cloud STT (`SAIVA_STT` / `routing.speech`)
- treats `voice.wake_word = true` as local VAD+STT phrase mode (default phrase `hey saiva`); dedicated KWS ONNX is not bundled; local-only STT stays on

After a successful setup save, the daemon’s `poll_local` loop consumes a reload flag, reloads effective config, and rebuilds `RoutePlan`. An in-flight planner turn keeps the previous plan until that turn ends.

## Setup popup skip conditions

`saiva daemon` calls the Windows setup prompt before `Owner::start`. The popup is not shown when:

- the process is not the Windows daemon startup path
- `CI` or `SAIVA_NO_SETUP` is truthy
- `SAIVA_STT=fixture`
- `SAIVA_BRAIN=fake:demo`
- a config file exists and disk `routing.brain` is `fake:demo`
- any provider env key is present
- any `saiva/<provider>` credential is present
- disk brain is a local provider that does not require a key (`fake`, `local`, `ollama`)

If disk brain is a cloud provider and no env key or credential is available, the popup is shown.

## Observability and diagnostics

Enable the audit log:

```powershell
$env:SAIVA_AUDIT_LOG = "1"
saiva daemon --mode dry_run
saiva audit tail --limit 20
```

Turn records can include timing details such as:

```text
timing voice_check_and_stt_ms=<n>
timing step=<n> observe_ms=<n> uia_ms=<n> capture_ms=<n> model_wait_ms=<n> reply_and_act_ms=<n> jpeg_kb=<n> hint_chars=<n>
```

Voice-auth diagnostics:

```powershell
saiva voice status
saiva voice score --wav .\clip.wav
saiva voice calibrate --wav .\a.wav --wav .\b.wav
```

HTTP:

- connect timeout 10 s
- planner timeout 60 s
- STT timeout 30 s
- Computer Use timeout 90 s
- at most 3 attempts on 429 / 500 / 502 / 503 / 504 and connect/timeout failures
- desktop actions are never retried by the HTTP helper

Audio caps: live WASAPI queue 8 s (`16000 * 8` samples); PTT buffer 60 s (`16000 * 60` samples).

UIA: tree walk deadline 1300 ms, value readback 400 ms, direct `press` / `set_value` / `focus` 1500 ms. A hung call returns `UIA <op> timed out; target app may be hung`. A follow-up while the worker is still running returns `UIA <op> skipped: previous UIA call still running`.

## Troubleshooting

### Setup popup does not appear

Check skip conditions above. `Launch-SaiVa.ps1` starts the daemon hidden; the popup still runs on Windows daemon startup unless a skip condition matches. `saiva setup` always opens the dialog on Windows. Automated tests set `SAIVA_STT=fixture` and `SAIVA_BRAIN=fake:demo`.

### API key rejected or ignored

1. Confirm the provider env var is not set to an old value. Env wins over Credential Manager.
2. Re-open `saiva setup`, use **Test Connection**, then **Save**.
3. Confirm Credential Manager has `saiva/<provider>`.
4. Restart the daemon if a turn was in flight during save.
5. `config.toml` must not contain a plaintext `api_key` field; such files are rejected.

### `saiva.exe` locked during rebuild

Windows locks a running `saiva.exe`. Stop the daemon before rebuilding:

```powershell
saiva stop
Get-Process -Name saiva -ErrorAction SilentlyContinue | Stop-Process
cargo build --release -p saiva-cli
```

`Launch-SaiVa.ps1` and `Uninstall-SaiVa.ps1` also stop `saiva` processes. This tree does not rename a locked binary.

### UIA timeout or busy

Bring the target window to the foreground, close hung dialogs, and retry. A busy error means the previous UIA worker call has not finished; wait and retry rather than stacking more COM work.

### Voice-auth false rejects

Default ONNX threshold is 0.27. Common causes: clips shorter than ~1.5 s, low `voiced_ms`, noisy or different microphone, enrollment that skipped weak samples. Re-enroll on the live mic, then run `saiva voice score` and `saiva voice calibrate`. Those commands do not lower the threshold.

### STT or LLM timeouts / 429 / 5xx

Planner and STT clients retry transient failures up to three times. Persistent 401 means the key is wrong or the env var is overriding the saved credential. Persistent timeouts usually mean network, proxy, or an unreachable custom `base_url`. Custom endpoints must implement OpenAI-compatible `/models` for **Test Connection** and `/chat/completions` for planning.

Gemini uses `https://generativelanguage.googleapis.com/v1beta/openai` with Bearer auth. **Test Connection** calls `GET .../openai/models`. Gemini error bodies may use `error.message` or a top-level `message` (google.rpc.Status). If `GEMINI_API_KEY` is set, it overrides `saiva/gemini`.

### Missing `parakeet:v3` or `onnxruntime.dll`

```powershell
saiva models download parakeet:v3
# place onnxruntime.dll next to saiva.exe, or:
$env:ORT_DYLIB_PATH = "C:\path\to\onnxruntime.dll"
```

Search order: `ORT_DYLIB_PATH`, directory of `saiva.exe`, `SAIVA_MODEL_DIR`, `%USERPROFILE%\.saiva\runtime`, `%USERPROFILE%\.saiva\models`, current directory, then `PATH`.

### Windows SmartScreen on unsigned builds

Release signing is optional. Unsigned `saiva.exe` builds can trigger SmartScreen. Label unsigned artifacts as unsigned. Configure `WINDOWS_CERT_PFX_B64` and `WINDOWS_CERT_PASSWORD` only with a real Authenticode certificate.

## Upgrades and rollback

1. Stop the daemon (`saiva stop` or close `saiva` processes).
2. Replace the install folder or rebuild `saiva.exe`.
3. Keep `%USERPROFILE%\.saiva\config.toml` and Credential Manager entries; setup metadata is forward-compatible as long as `version = 1`.
4. Re-download models only if `saiva models list` / transcription reports missing files.
5. To roll back, reinstall the previous ZIP and restart the daemon.

There is no auto-updater in this tree. See [production-readiness.md](production-readiness.md) for remaining GA prerequisites, including a signed updater and live Windows hardware checks.
