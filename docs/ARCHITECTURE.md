# SaiVa AI architecture

SaiVa is a pure-Rust Windows desktop voice and screen agent. DeskDive is the primary structural reference: one resident daemon, a single-writer `DesktopClaim`, SID-restricted local IPC, and a voice-first HUD. The interaction model aims at an OpenAI Skydive-like assistant. freefall supplies the Windows desktop superpowers.

There is no Python brain or runtime. Linux builds compile the same workspace against deterministic fakes so tests can run off Windows.

## Crate layout

```
saiva-cli        binary `saiva` (daemon, run, ui, mcp, acp, models, listen)
saiva-daemon     resident owner, DesktopClaim, IPC server
saiva-brain      5-role router, free-first STT, streaming dispatcher, Live scaffold
saiva-windows    Win32/WinRT backends (`cfg(windows)`); fakes elsewhere
saiva-core       session, HUD pill, VoiceGate, safety, modes, OS-neutral traits
saiva-protocol   command grammar, streaming parser, length-prefixed JSON IPC
```

The daemon is the only process that may inject input. CLI, TUI, MCP, and ACP are clients.

## Skydive-like session UX

The floating HUD is a capture-excluded layered pill (`WDA_EXCLUDEFROMCAPTURE`). Pill labels map 1:1 onto session state:

| Session | HUD pill |
| --- | --- |
| Idle / Stopped | Idle |
| Listening | Listening |
| Thinking | Thinking |
| Acting | Acting |
| Confirming | Confirm |
| Paused | Paused |

Voice-first onboarding runs on the first daemon start: SaiVa speaks a local prompt, shows **Listening**, and waits for speech. No API key is requested.

Barge-in is immediate. VoiceGate `SpeechStarted` moves the session back to Listening, interrupts WASAPI playback, and purges SAPI speech.

Target cues (`TargetCue { x, y, label }`) are painted on the HUD when a click or move is planned. Risky actions raise a local Confirm card. Synthetic input and MCP/ACP callers cannot approve it.

## Free-first voice pipeline

Default path, no paid API:

```
mic PCM 16 kHz
  → VoiceGate (pure Rust VAD)
  → local ASR (`parakeet:v3`) or loopback `/audio/transcriptions`
  → instant command or streaming planner
  → SAPI / SpeechSynthesizer TTS
```

### VoiceGate

Adaptive energy VAD in `saiva-core`:

- 16 kHz PCM16, 10 ms windows
- 80 ms pre-roll (1,280 samples)
- 100 ms onset
- adaptive noise floor clamped to 160–512
- speculative transcription after a 280 ms pause
- retraction if speech resumes
- utterance end after 700 ms
- `SpeechStarted` for barge-in

Wake-word mode sets `VoicePolicy.local_only` and refuses every cloud STT adapter.

### Local STT catalog

`saiva-brain` ships a Hugging Face ONNX catalog and a SHA-256-verified downloader (`saiva models download <id>`):

| Id | Repo | Default |
| --- | --- | --- |
| `parakeet:v3` | `istupakov/parakeet-tdt-0.6b-v3-onnx` | yes |
| `whisper:small` | `onnx-community/whisper-small` | no |
| `whisper:turbo` | `onnx-community/whisper-large-v3-turbo` | no |
| `canary:180m-flash` | `istupakov/canary-180m-flash-onnx` | no |

Inference sits behind the pure-Rust `LocalAsr` trait so `ort` / `whisper-rs` can bind without Python. Until a model is downloaded, transcription asks the user to run the downloader.

### Loopback STT

`LoopbackStt` posts OpenAI-compatible `/audio/transcriptions` to a local whisper.cpp or faster-whisper server. Constraints:

- host must be `127.0.0.1` or `::1` (`localhost` is rejected)
- no redirects, no proxy, no API key

Config aliases: `whisper-local`, `openai-stt`, `loopback`.

### Optional cloud / duplex

These are opt-in and unused by default:

- Groq Whisper free tier (`GROQ_API_KEY`)
- Gemini Live / OpenAI Realtime duplex passthrough

Wake-word or `local_only = true` refuses them.

### TTS

`SpeechSynth` is free and local. Windows uses SAPI `ISpVoice` with `SPF_ASYNC` and `SPF_PURGEBEFORESPEAK` on barge-in. Tests use `FakeSpeech`.

## Feature parity

| Capability | DeskDive | freefall | SaiVa |
| --- | --- | --- | --- |
| Single native binary + resident daemon | yes | mixed | yes |
| Single-writer DesktopClaim | yes | — | yes |
| SID-restricted named pipe | yes | — | yes |
| Five model roles | yes | — | yes |
| HUD pill + local Confirm | yes | overlay | yes |
| 300 ms Calm guard | yes | — | yes |
| Streaming line-by-line planner | — | yes | yes |
| Instant local commands | — | yes | yes |
| Windows.Graphics.Capture + Private mode | — | yes | GDI fallback + Private composite; WGC session on real desktop |
| IUIAutomation `#N` + password exclusion | — | yes | tree walk + `#N`; invoke/value on hardware |
| Background / Drive / Guide | — | yes | yes |
| Takeover hooks, Esc×2 | — | yes | yes |
| WASAPI PTT / Live | — | yes | WASAPI init + Live scaffold |
| Free local STT catalog | partial | yes | yes |
| Adaptive VoiceGate | yes | — | yes (80 ms pre-roll) |

## IPC protocol

Frames are `u32` little-endian length + UTF-8 JSON.

Windows endpoint: `\\.\pipe\saiva` with SDDL `O:{sid}D:P(A;;GA;;;{sid})`.  
Linux/tests: Unix socket mode `0700`.

Methods: `ping`, `status`, `run`, `listen`, `voice`, `stop`, `resume`, `observe`, `act`, `annotate`, `confirm`, `shutdown`.

`voice` carries PCM16 samples. The daemon runs VoiceGate, transcribes locally, then executes the transcript.

`confirm` succeeds only when `origin` is `local_physical`. MCP Confirm is rejected.

`Origin` values: `local_user`, `local_physical`, `model`, `mcp`, `acp`, `synthetic`, `daemon`.

## Session state machine

```
Idle ──listen/onboard──► Listening ──utterance──► Thinking ──command──► Acting
 ▲                         ▲                       │                    │
 │                         └── barge-in ───────────┴────────────────────┘
 │
 ├── physical input ──► Paused ──resume──► Idle
 ├── risky action ────► Confirming ──physical click──► Acting
 └── Esc×2 / stop ────► Stopped
```

## Execution modes

| Mode | Pointer | Input | Confirm |
| --- | --- | --- | --- |
| Dry-run | no | planned only | no |
| Background | no | UIA + targeted `PostMessageW` | risky only |
| Drive | yes | `SendInput` tagged `0x005341495641` | risky only |
| Guide | no | annotations only | n/a |
| Confirm-all | yes | every desktop act waits | every act |

Drive clicks wait 300 ms (Calm guard). Unicode typing is paced at 15 ms/char for Win11 Notepad.

## Safety invariants

1. Only a physical local HUD click (`Origin::LocalPhysical`) can approve Confirm.
2. Password nodes (`IsPassword`) are omitted from the tree and cannot be typed into.
3. Private capture composites only the target app’s windows onto black and fails closed if none are visible.
4. Hard-deny patterns (`rm -rf /`, `mkfs`, `dd if=`, fork bombs, `curl | sh`) never execute.
5. Guide mode refuses desktop input.
6. Takeover hooks ignore synthetic events that carry `SYNTHETIC_INPUT_MARKER`. HUD Confirm clicks with that marker are ignored.
7. Wake-word / local-only mode refuses cloud STT.
8. Config files may name credential keys; plaintext `api_key` is rejected.

## Windows API choices

| Concern | API |
| --- | --- |
| DPI | Per-Monitor V2, per capture thread |
| Capture | `Windows.Graphics.Capture` + D3D11 + WIC JPEG when a compositor session exists; otherwise GDI `BitBlt` of the virtual screen |
| Private mode | process-lifetime `CoIncrementMTAUsage`; enumerate visible HWNDs by exe name; composite matches, fail closed |
| Accessibility | `IUIAutomation` control-view walk, `#N` ids, `IsPassword` skip |
| Drive input | `SendInput` with extra-info marker |
| Background click | `WindowFromPoint` + `PostMessageW` |
| Takeover | `WH_KEYBOARD_LL` / `WH_MOUSE_LL` |
| HUD | layered topmost tool window, `WDA_EXCLUDEFROMCAPTURE`, Confirm hit-test |
| Tray | `Shell_NotifyIconW` |
| Audio | WASAPI shared-mode capture/render, 24 kHz playback; VoiceGate consumes 16 kHz |
| TTS | SAPI `ISpVoice` |
| Secrets | Windows Credential Manager |
| IPC | named pipe + `ConvertStringSecurityDescriptorToSecurityDescriptorW` |

## Five-role routing

| Role | Default |
| --- | --- |
| Speech | `parakeet:v3` |
| Brain | `fake:demo` until a planner is configured |
| Decide | `local:heuristic` |
| Motor | `local:direct` |
| Verify | `local:os` |

Instant phrases (`scroll down`, `next tab`, `type …`) skip the LLM and still pass the safety gate.

## Tests

Linux and Windows CI run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace`. Coverage includes the streaming parser, five execution modes, Confirm origin checks, takeover, VoiceGate speculative/retract/barge-in, loopback host checks, wake-word cloud refusal, daemon IPC, voice PCM onboarding, and MCP tools.

## Phase 2 (real Windows hardware)

- Bind `ort` / `whisper-rs` inference for the downloaded ONNX models
- Full WGC + WIC JPEG path on a live compositor
- UIA Invoke/Value patterns for `#N` press/type
- Continuous WASAPI capture into VoiceGate
- Tray recovery and HUD cue painting on a physical display
- Gemini Live / OpenAI Realtime duplex on device
