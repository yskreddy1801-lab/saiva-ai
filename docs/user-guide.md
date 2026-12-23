# SaiVa user guide

This guide is for people installing and using SaiVa on Windows 11. Commands, flags, and paths below match the current tree.

## Install and launch

### From a release ZIP

1. Extract the ZIP.
2. Install for the current user:

```powershell
powershell -File .\Install-SaiVa.ps1
# optional Start Menu shortcut that starts: saiva.exe daemon --mode drive
powershell -File .\Install-SaiVa.ps1 -StartMenuShortcut
```

`Install-SaiVa.ps1` copies files to `%LOCALAPPDATA%\SaiVa`. It does not download models, write API keys, or install an auto-updater.

3. Download the default free STT model and launch:

```powershell
& "$env:LOCALAPPDATA\SaiVa\saiva.exe" models download parakeet:v3
powershell -File "$env:LOCALAPPDATA\SaiVa\Launch-SaiVa.ps1"
```

`Launch-SaiVa.ps1` accepts `-Mode dry_run` or `-Mode drive`. If `-Mode` is omitted, it asks:

- `[1]` Safe Dry-Run (default)
- `[2]` Live Desktop Control (`drive`)

The launcher still checks `OPENAI_API_KEY` (process env, then the Windows User environment). If no key is set, it offers a masked prompt and can save that key to the Windows User environment. Prefer `saiva setup` if you want the key stored only in Windows Credential Manager.

The launcher stops any existing `saiva` process, starts `saiva.exe daemon --mode <mode>` hidden, waits for the named pipe, calls `listen`, then opens `saiva ui`.

### From a source checkout

```powershell
rustup default stable-x86_64-pc-windows-msvc
cargo build --release -p saiva-cli
Copy-Item C:\path\to\onnxruntime.dll .\target\release\onnxruntime.dll
.\target\release\saiva.exe models download parakeet:v3
.\target\release\saiva.exe daemon --mode drive
```

Allow microphone access if Windows prompts. The daemon opens a layered HUD pill at the top center of the primary screen.

On first daemon start, SaiVa speaks:

> SaiVa is ready. Speak a command — try “scroll down”. Voice stays local by default; no paid API key is required.

## First-run LLM setup popup

On Windows, `saiva daemon` opens the native **Configure LLM Provider** dialog when no usable planner key is configured.

The popup is skipped when any of these are true:

- `CI` or `SAIVA_NO_SETUP` is `1` / `true` / `yes` / `on`
- `SAIVA_STT=fixture`
- `SAIVA_BRAIN=fake:demo`
- `%USERPROFILE%\.saiva\config.toml` already exists and `routing.brain` is `fake:demo`
- any of `OPENAI_API_KEY`, `OPENROUTER_API_KEY`, `GROQ_API_KEY`, `DEEPSEEK_API_KEY`, `GEMINI_API_KEY` is set
- a saved Credential Manager secret exists for `saiva/openai`, `saiva/openrouter`, `saiva/groq`, `saiva/deepseek`, `saiva/gemini`, or `saiva/custom`

Re-open the dialog later:

- Tray icon: right-click or double-click, then **Configure LLM Provider…**
- CLI: `saiva setup`

On non-Windows targets, `saiva setup` prints that the dialog is Windows-only and exits with an error.

### Dialog controls

| Control | Purpose |
| --- | --- |
| Provider | OpenAI, OpenRouter, Groq, DeepSeek, Google Gemini, or Custom OpenAI-compatible |
| Model | Editable combo with per-provider defaults |
| Base URL | Optional for built-in providers; required for Custom |
| API key | Masked password field |
| Show key | Reveals or hides the typed key |
| Test Connection | `GET {base}/models` off the UI thread; never displays the key |
| Clear saved key | Deletes `saiva/<provider>` from Windows Credential Manager |
| Save | Writes non-secret config and stores a newly typed key |
| Cancel | Closes without saving |

Leave the key field blank to keep an already saved key. Type a new key to replace it.

### Providers and defaults

| Provider | Default model | Default base URL | Env var | Credential Manager name |
| --- | --- | --- | --- | --- |
| OpenAI | `gpt-6-luna` | `https://api.openai.com/v1` | `OPENAI_API_KEY` | `saiva/openai` |
| OpenRouter | `openai/gpt-6-luna` | `https://openrouter.ai/api/v1` | `OPENROUTER_API_KEY` | `saiva/openrouter` |
| Groq | `openai/gpt-oss-120b` | `https://api.groq.com/openai/v1` | `GROQ_API_KEY` | `saiva/groq` |
| DeepSeek | `deepseek-flash` | `https://api.deepseek.com` | `DEEPSEEK_API_KEY` | `saiva/deepseek` |
| Google Gemini | `gemini-3.8-flash` | `https://generativelanguage.googleapis.com/v1beta/openai` | `GEMINI_API_KEY` | `saiva/gemini` |
| Custom | `gpt-6-luna` | you must enter one | `CUSTOM_API_KEY` | `saiva/custom` |

The model combo also offers extra names such as `gpt-4o`, `gpt-4.1`, `gpt-5.4`, `deepseek-reasoner`, `llama-3.1-8b-instant`, `gemini-3.5-flash-lite`, `gemini-helium`, and `gemini-4-neon`. You can type any model id the endpoint accepts.

Gemini notes:

- Base URL is the OpenAI-compatible Gemini API. SaiVa calls `{base}/chat/completions` and `{base}/models` with `Authorization: Bearer <GEMINI_API_KEY>`.
- `gemini-2.5-flash` is deprecated (shutdown routing began 1 Dec 2026). The default is `gemini-3.8-flash`.
- Screenshot payloads use `image_url` data URIs. SaiVa omits OpenAI’s `detail` field for Gemini models.
- Choosing a cloud planner does not turn off `voice.local_only`. Cloud STT stays opt-in. Default STT stays `parakeet:v3`.
- Custom providers use `CUSTOM_API_KEY` or `saiva/custom`. They never inherit `OPENAI_API_KEY`.
- `voice.wake_word` is off by default. Enabling it starts local VAD+STT wake-phrase listening (`voice.wake_phrase`, default `hey saiva`). This uses more idle CPU than a dedicated keyword-spotting model. No KWS ONNX weights are bundled.

Secrets are stored as Windows Credential Manager generic credentials named `saiva/<provider>`. They are never written to `config.toml`. The setup dialog does not modify Windows User environment variables.

If the daemon is already running, a successful tray save reloads routing on the next daemon poll. Restart SaiVa if a planner turn is already in flight.

## Speech-to-text

Default STT is free local `parakeet:v3`, even when a planner API key is set.

```powershell
saiva models list
saiva models download parakeet:v3
```

Other catalog ids: `whisper:small`, `whisper:turbo`, `canary:180m-flash`.

If the model or `onnxruntime.dll` is missing, transcription asks you to run `saiva models download` and then tries loopback STT on `127.0.0.1` / `::1`.

OpenAI transcription is opt-in:

```powershell
$env:SAIVA_STT = "openai:gpt-4o-mini-transcribe"
# or
$env:SAIVA_STT = "openai:whisper-1"
```

Language and vocabulary:

| Setting | Effect |
| --- | --- |
| unset / empty `SAIVA_STT_LANGUAGE` | OpenAI STT omits `language` (multilingual auto). If `SAIVA_STT_PROMPT` is also unset, a short English/Telugu guard prompt is attached |
| `SAIVA_STT_LANGUAGE=auto` (also `none` / `multi` / `multilingual`) | same as unset: omit `language` |
| `SAIVA_STT_LANGUAGE=te` or `en` | send that code, lowercased |
| `SAIVA_STT_LANG` | alias used when `SAIVA_STT_LANGUAGE` is empty |
| `SAIVA_STT_PROMPT` | optional custom vocabulary / contact / app hint |

The same values can live in `config.toml` as `voice.stt_language` and `voice.stt_prompt`.

Optional loopback STT (whisper.cpp or faster-whisper on the same machine):

```toml
[voice]
local_only = true
stt = "whisper-local"
loopback_url = "http://127.0.0.1:8178/v1"
```

Loopback accepts only `127.0.0.1` and `::1`.

## Operating modes

Pass `--mode` to `saiva daemon` or `saiva run`. Names are case-insensitive; hyphens become underscores.

| Mode | Pointer moves | Input | Confirm |
| --- | --- | --- | --- |
| `dry_run` (CLI default) | no | planned only | no |
| `background` | no | UI Automation + targeted window messages | risky actions only |
| `drive` | yes | `SendInput` | risky actions only |
| `guide` | no | annotations only; desktop input refused | n/a |
| `confirm_all` | yes | every desktop action waits | every action |

Drive clicks wait 300 ms (Calm guard).

Session CLI:

```powershell
saiva daemon --mode drive
saiva status
saiva listen
saiva pause
saiva resume
saiva stop
saiva run --text "scroll down" --mode dry_run
saiva run --text "open notepad" --mode drive --provider openai:gpt-4o-mini
```

`--json` is a global flag.

Spoken session reflexes that skip the LLM: `stop`, `pause`, `resume`, `confirm`, `cancel`. Instant keyboard reflexes: `copy`, `paste`, `undo`, `redo`, `press enter` / `hit enter`, `press escape` / `press esc`. Other natural-language requests go to the planner.

## Confirm safety

Risky actions raise a local Confirm card on the HUD. Only a physical click on the Confirm button (`Origin::LocalPhysical`) can approve it. MCP, ACP, and synthetic clicks cannot.

Confirm is required when the resolved target label contains a destructive word such as `delete`, `remove`, `send`, `submit`, `purchase`, `buy`, `pay`, or `checkout`, including Telugu script (`తొలగించు`, `పంపు`, `చెల్లించు`) and common transliterations (`delete cheyyi`, `pay cheyyi`). Risky key chords (`Delete`, `Alt+F4`, `Ctrl+W`, `Ctrl+Q`, `Ctrl+Enter`, `Alt+Enter`) also Confirm. Immediately before each action, SaiVa re-reads the live foreground window, focused control, and payload; a shift onto a password box, terminal, UAC prompt, or checkout page escalates to Confirm.

`#N` actions (`click #N`, `press #N`, `type #N`) resolve the numbered accessibility node before the safety check. If that node’s name or role changes before you approve, execution is dropped.

Password fields are omitted from the tree. Click, press, or type on a password node is refused.

When voice auth is on:

- **owner** — full access, still subject to Confirm
- **guest** — safe actions only; sensitive actions and `open` require owner
- **readonly** — observe/query only; desktop input is denied

Spoken `confirm` is a session reflex, but it cannot approve the HUD card. Click Confirm on the HUD.

## HUD privacy

The floating pill and Guide overlay set `WDA_EXCLUDEFROMCAPTURE`, so they are excluded from screen capture used by the planner. Click the pill body to toggle pause / listen. When `SAIVA_VISUAL_CONTROLS=1`, a Stop chip on the pill hard-stops the session.

Physical keyboard or mouse input pauses Drive and snapshots the paused task (goal, last command, steer queue). Resume from the tray, quick-prompt (`resume`), hotkey path, or spoken `resume` re-captures the screen and continues. Resume never approves a pending Confirm card. Press Esc twice within 1 second to hard-stop and release held keys.

REST vision planners receive a bounded adaptive keyframe stream (diff-gated, FPS-capped, paused on Stop/takeover). That is not continuous WebRTC/WebSocket live video.

## Voice authentication

Voice auth is off unless `SAIVA_VOICE_AUTH=1`. Default ONNX cosine threshold is **0.27**. The spectral backend defaults to **0.86**. `saiva voice score` and `saiva voice calibrate` never change the threshold.

```powershell
# Live microphone enrollment (default 8 samples, role owner)
saiva voice enroll "Owner Name"

# Enroll from 16-bit PCM WAV files
saiva voice enroll "Owner Name" --role owner --wav .\sample1.wav --wav .\sample2.wav

saiva voice list
saiva voice status
saiva voice remove "Owner Name"

saiva voice score --wav .\clip.wav
saiva voice calibrate --wav .\a.wav --wav .\b.wav
```

Enrollment roles: `owner` (alias `admin`), `guest` (alias `user`), `readonly` (aliases `read_only`, `read-only`, `observer`). Live enrollment asks for phrases of at least 1.5 seconds and suggests alternating English and Telugu samples.

`saiva voice status` reports whether auth is enabled, accepted/rejected counts, and the last speaker when a daemon is running.

A score at or above the threshold is accepted. Enrollment skips clips with less than 700 ms active speech, less than 300 ms voiced speech, or speech quieter than -45 dBFS. Live enrollment also asks for phrases of at least 1.5 seconds. Short clips, low voiced duration, or a noisy microphone commonly cause false rejects. Re-enroll on the live mic you actually use, then re-check with `saiva voice score` / `saiva voice calibrate`.

## Tray, HUD, hotkeys, and gestures

The daemon adds a tray icon titled `SaiVa AI`. Right-click or double-click opens **Quick prompt…**, **Resume paused task**, and **Configure LLM Provider…**. The quick-prompt popup is a native Win32 window (skipped on headless/CI), capture-excluded, and can submit a new request or a mid-task steer. A pending Confirm card stays pending.

HUD pill labels: `Idle`, `Listening`, `Thinking`, `Acting`, `Confirm`, `Paused`.

Optional controls (all default OFF except SoM overlay):

| Variable | Default | Meaning |
| --- | --- | --- |
| `SAIVA_VISUAL_CONTROLS` | off | HUD action effects and Stop chip |
| `SAIVA_GESTURES` | **on** | smooth eased pointer motion; set `0` / `off` for instant moves |
| `SAIVA_MOUSE_SPEED` | `normal` | `slow` / `normal` / `fast` |
| `SAIVA_PARK_POINTER` | off | park the pointer after gestures |
| `SAIVA_HOTKEY` | `ctrl+alt+space` | opens the quick-prompt popup; `off` or `none` disables. If another app owns the combo, SaiVa logs a warning and continues |
| `SAIVA_SOM_OVERLAY` | on | numbered Set-of-Mark boxes; set `0` to disable |

Hotkey specs need at least one modifier (`ctrl`, `alt`, `shift`, `win`) plus a key such as `space`, `enter`, `tab`, `esc`, `f1`–`f12`, or a single letter/digit. Example: `ctrl+shift+s`.

The live microphone path is continuous WASAPI capture into VoiceGate while Listening. There is no separate CLI push-to-talk command. The audio backend caps the live capture queue at 8 seconds and a PTT recording buffer at 60 seconds.

## TUI and other CLI surfaces

```powershell
saiva ui
```

TUI keys:

| Key | Action |
| --- | --- |
| `L` | Listen / resume |
| `P` | Pause |
| `/` or Enter | Type a command |
| `S` | Stop |
| `Q` | Quit |
| Esc | Cancel command input |

Also available:

```powershell
saiva mcp
saiva acp
saiva policy status
saiva policy list
saiva policy check --app notepad.exe --title Untitled
saiva policy set "notepad" allow --match app
saiva policy remove "notepad"
saiva audit tail --limit 20
saiva config show
saiva config set-instructions "Prefer short spoken answers."
saiva memory show
saiva memory clear
```

Custom instructions are stored in `config.toml`, bounded, and injected into planner prompts inside a user-preferences block that cannot override Confirm, password exclusion, or privacy rules.

Persistent memory lives under the runtime dir (`%LOCALAPPDATA%\SaiVa\memory.json`, or `SAIVA_DATA_DIR`). Typed text and secrets are redacted before write. Set `memory.enabled = false` for ephemeral mode.

App policy is off unless `SAIVA_APP_POLICY=1`. Audit logging is off unless `SAIVA_AUDIT_LOG=1`.

## Uninstall

```powershell
powershell -File "$env:LOCALAPPDATA\SaiVa\Uninstall-SaiVa.ps1"
# also delete voiceprints, models, and other data under %USERPROFILE%\.saiva
powershell -File "$env:LOCALAPPDATA\SaiVa\Uninstall-SaiVa.ps1" -RemoveUserData
```

Uninstall stops running `saiva` processes, removes `%LOCALAPPDATA%\SaiVa`, and removes the optional Start Menu shortcut. `-RemoveUserData` deletes `%USERPROFILE%\.saiva`. Credential Manager entries named `saiva/<provider>` are not removed by the uninstall script; clear them from the setup dialog or Windows Credential Manager if you want them gone.
