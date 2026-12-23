# SaiVa AI

Pure-Rust Windows desktop voice and screen agent. One native binary, `saiva`. No Python runtime.

SaiVa follows DeskDive’s resident-daemon structure and aims at an OpenAI Skydive-like voice-first desktop assistant: a minimal floating HUD pill, visual target cues, instant barge-in, local Confirm cards, and free speech-to-text by default. It keeps freefall’s Windows desktop superpowers: private per-app capture, UI Automation `#N` targeting, Background / Drive / Guide modes, and streaming line-by-line command execution.

## What you get

- Single binary: daemon, CLI, TUI, MCP server, and ACP uplink
- Voice-first HUD pill: `Idle` / `Listening` / `Thinking` / `Acting` / `Confirm` / `Paused`
- Free local STT by default (`parakeet:v3`), with optional loopback `whisper.cpp` / `faster-whisper`
- Free Windows TTS through SAPI, interrupted immediately when you speak
- Five execution modes: dry-run, Background, Drive, Guide, Confirm-all
- Local Confirm cards that only a physical HUD click can approve

## Quick start

Linux / development:

```bash
cargo build --release -p saiva-cli
./target/release/saiva models list
./target/release/saiva models download parakeet:v3
./target/release/saiva daemon --mode dry_run
./target/release/saiva status --json
./target/release/saiva run --text "scroll down"
```

Windows 11 (PowerShell), from a checkout of this repo:

```powershell
# 1. Install Rust stable (MSVC) and Visual Studio Build Tools with the C++ workload.
# 2. Download the official ONNX Runtime CPU package and keep onnxruntime.dll:
#    https://github.com/microsoft/onnxruntime/releases
rustup default stable-x86_64-pc-windows-msvc
cargo build --release -p saiva-cli
Copy-Item C:\path\to\onnxruntime.dll .\target\release\onnxruntime.dll
# or: $env:ORT_DYLIB_PATH = "C:\path\to\onnxruntime.dll"
.\target\release\saiva.exe models download parakeet:v3
.\target\release\saiva.exe daemon --mode drive
.\target\release\saiva.exe status --json
.\target\release\saiva.exe listen
```

The daemon opens a layered HUD pill, starts continuous WASAPI capture, and uses Windows.Graphics.Capture plus UI Automation. Allow microphone access if Windows prompts. If `parakeet:v3` is not downloaded yet, transcription reports `saiva models download parakeet:v3` and then tries loopback STT on `127.0.0.1` / `::1`.

Native STT needs the downloaded SHA-256-verified model files and a loadable ONNX Runtime library. If the model is missing, SaiVa asks you to run `saiva models download` and then tries loopback STT on `127.0.0.1` / `::1`.

On first daemon start, SaiVa speaks a local onboarding prompt and enters **Listening**. No paid API key is required for the default voice path.

On Windows, run `saiva setup` (or choose **Configure LLM Provider…** from the tray) to pick OpenAI, OpenRouter, Groq, DeepSeek, or a custom OpenAI-compatible endpoint. The API key is stored in Windows Credential Manager; `~/.saiva/config.toml` keeps only non-secret metadata.

Optional loopback STT (whisper.cpp or faster-whisper on the same machine):

```toml
[voice]
local_only = true
stt = "whisper-local"
loopback_url = "http://127.0.0.1:8178/v1"
```

The loopback client accepts only `127.0.0.1` and `::1`, refuses redirects and proxies, and needs no key.

## Workspace

| Crate | Role |
| --- | --- |
| `saiva-protocol` | Command grammar, streaming parser, IPC envelopes |
| `saiva-core` | Session, HUD pill, VoiceGate, safety, execution modes |
| `saiva-brain` | Five-role router, free-first STT, streaming dispatcher |
| `saiva-windows` | Win32/WinRT backends (fakes on Linux) |
| `saiva-daemon` | Resident owner, DesktopClaim, named-pipe / Unix IPC |
| `saiva-cli` | `saiva` binary: daemon, run, TUI, MCP, ACP, models |

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the state machine, IPC protocol, safety invariants, and Windows API choices. Production packaging, remaining GA prerequisites, and the live verification checklist are in [docs/production-readiness.md](docs/production-readiness.md).

## Safety

- Only `Origin::LocalPhysical` can approve a Confirm card
- Password fields are excluded from the accessibility tree
- Private capture fails closed if the target app window is missing
- Physical keyboard/mouse input pauses Drive; Esc twice hard-stops and releases held keys
- Wake-word mode forces local-only STT and refuses cloud transcription

## License

MIT
