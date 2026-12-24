# SaiVa AI

SaiVa is a pure-Rust Windows desktop voice AI assistant. One native binary, `saiva`. No Python runtime.

It combines local-first speech-to-text, screen control, optional voice authentication, safety Confirm cards, and a native Windows LLM setup popup. The default voice path uses free local STT (`parakeet:v3`) and does not require a paid API key. Cloud planners are optional.

## What you get

- Single binary: daemon, CLI, TUI, MCP server, and ACP uplink
- Voice-first HUD pill: `Idle` / `Listening` / `Thinking` / `Acting` / `Confirm` / `Paused`
- Free local STT by default (`parakeet:v3`), with optional loopback `whisper.cpp` / `faster-whisper`
- Free Windows TTS through SAPI, interrupted immediately when you speak
- Five execution modes: `dry_run`, `background`, `drive`, `guide`, `confirm_all`
- Local Confirm cards that only a physical HUD click can approve
- Native Win32 LLM setup popup for OpenAI, OpenRouter, Groq, DeepSeek, Google Gemini, or a custom OpenAI-compatible endpoint
- Optional voice authorization (`SAIVA_VOICE_AUTH=1`) with owner / guest / read-only roles

## Documentation

| Document | Audience |
| --- | --- |
| [docs/user-guide.md](docs/user-guide.md) | People installing and using SaiVa on Windows 11 |
| [docs/runbook.md](docs/runbook.md) | Operators and developers: build, CI, paths, env vars, troubleshooting |
| [docs/production-readiness.md](docs/production-readiness.md) | Hardening already in-tree and remaining public-GA prerequisites |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | State machine, IPC, safety invariants, Windows API choices |

## Prerequisites

Windows 11 is the supported desktop target. Linux builds compile against fakes for development and CI.

- Windows 11
- Microphone access when Windows prompts
- For local STT: `saiva models download parakeet:v3` and a loadable `onnxruntime.dll` (`ORT_DYLIB_PATH`, next to `saiva.exe`, or under `%USERPROFILE%\.saiva\runtime`)
- Optional cloud planner key, entered in the setup popup or via the provider environment variable

To build from source:

- Rust stable with the MSVC toolchain (`stable-x86_64-pc-windows-msvc`)
- Visual Studio Build Tools with the C++ workload

## Quick start

### Packaged Windows install

From an extracted release ZIP:

```powershell
powershell -File .\Install-SaiVa.ps1 -StartMenuShortcut
& "$env:LOCALAPPDATA\SaiVa\saiva.exe" models download parakeet:v3
powershell -File "$env:LOCALAPPDATA\SaiVa\Launch-SaiVa.ps1"
```

On first interactive daemon start, if no usable LLM provider or API key is configured, SaiVa opens the native **Configure LLM Provider** popup. You can reopen it later from the tray menu (**Configure LLM Provider…**) or with `saiva setup`.

### Build from source (Windows 11, PowerShell)

```powershell
rustup default stable-x86_64-pc-windows-msvc
cargo build --release -p saiva-cli
Copy-Item C:\path\to\onnxruntime.dll .\target\release\onnxruntime.dll
# or: $env:ORT_DYLIB_PATH = "C:\path\to\onnxruntime.dll"
.\target\release\saiva.exe models download parakeet:v3
.\target\release\saiva.exe setup
.\target\release\saiva.exe daemon --mode drive
.\target\release\saiva.exe status --json
.\target\release\saiva.exe listen
```

### Linux / development

```bash
cargo build --release -p saiva-cli
./target/release/saiva models list
./target/release/saiva models download parakeet:v3
./target/release/saiva daemon --mode dry_run
./target/release/saiva status --json
./target/release/saiva run --text "scroll down"
```

`saiva setup` is Windows-only. On other targets it exits with a clear error.

## Supported LLM providers

| Provider | Default model | Default base URL | Key env var | Credential name |
| --- | --- | --- | --- | --- |
| OpenAI | `gpt-6-luna` | `https://api.openai.com/v1` | `OPENAI_API_KEY` | `saiva/openai` |
| OpenRouter | `openai/gpt-6-luna` | `https://openrouter.ai/api/v1` | `OPENROUTER_API_KEY` | `saiva/openrouter` |
| Groq | `openai/gpt-oss-120b` | `https://api.groq.com/openai/v1` | `GROQ_API_KEY` | `saiva/groq` |
| DeepSeek | `deepseek-flash` | `https://api.deepseek.com` | `DEEPSEEK_API_KEY` | `saiva/deepseek` |
| Google Gemini | `gemini-3.8-flash` | `https://generativelanguage.googleapis.com/v1beta/openai` | `GEMINI_API_KEY` | `saiva/gemini` |
| Custom OpenAI-compatible | `gpt-6-luna` | required | `CUSTOM_API_KEY` | `saiva/custom` |

Gemini uses the OpenAI-compatible Gemini API (`/chat/completions` and `/models`) with `Authorization: Bearer`. `gemini-2.5-flash` is deprecated; the default is the current GA Flash vision model `gemini-3.8-flash`. A custom provider never inherits `OPENAI_API_KEY`. Saving a planner key does not leave `fake:demo` and does not turn off `voice.local_only`. Cloud STT stays opt-in.

`voice.wake_word` is **off** by default. When enabled, SaiVa uses local VAD + `parakeet:v3` phrase matching (`hey saiva` by default). That mode uses more idle CPU than a dedicated keyword-spotting model. A dedicated KWS ONNX model is not bundled; `saiva config show` reports phrase-mode support separately from KWS readiness.

API keys are stored in Windows Credential Manager. `%USERPROFILE%\.saiva\config.toml` (or `SAIVA_CONFIG`) keeps only non-secret metadata. The setup popup does not write Windows User environment variables.

Default STT remains `parakeet:v3` even when a planner key is present. OpenAI transcription is opt-in through `SAIVA_STT` or `routing.speech` / `voice.stt`.

## First-run behavior

On first daemon start, SaiVa speaks a local onboarding prompt and waits for speech:

> SaiVa is ready. Speak a command — try “scroll down”. Voice stays local by default; no paid API key is required.

The LLM setup popup is skipped when `CI` or `SAIVA_NO_SETUP` is set, when `SAIVA_STT=fixture`, when `SAIVA_BRAIN=fake:demo`, when config already contains an explicit `fake:demo` brain, or when a provider env var or saved credential already exists.

## Workspace

| Crate | Role |
| --- | --- |
| `saiva-protocol` | Command grammar, streaming parser, IPC envelopes |
| `saiva-core` | Session, HUD pill, VoiceGate, safety, execution modes |
| `saiva-brain` | Five-role router, free-first STT, streaming dispatcher, LLM setup logic |
| `saiva-windows` | Win32/WinRT backends (fakes on Linux), tray, Credential Manager, setup dialog |
| `saiva-daemon` | Resident owner, DesktopClaim, named-pipe / Unix IPC |
| `saiva-cli` | `saiva` binary: daemon, run, setup, TUI, MCP, ACP, models, voice |

## Safety

- Only `Origin::LocalPhysical` can approve a Confirm card
- Password fields are excluded from the accessibility tree
- Private capture fails closed if the target app window is missing
- Physical keyboard/mouse input pauses Drive; Esc twice within 1 second hard-stops and releases held keys
- Wake-word mode forces local-only STT and refuses cloud transcription
- HUD windows, including the quick-prompt popup, use `WDA_EXCLUDEFROMCAPTURE`
- A pending Confirm card is never cleared by a new request, barge-in, or mid-task steer
- Persistent local memory redacts typed text, password refusals, and secret patterns; disable with `memory.enabled = false`

## License

MIT
