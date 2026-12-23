# Production readiness

This document records what the tree hardens and verifies, and which external
prerequisites still sit outside the repository before a public GA.

Live timing, voice-auth score distributions, and dependency checks collected on
2026-12-23 are the reference for the voice and latency work below.

## Hardened and verified in-tree

### Safety / Confirm

- Daemon Confirm consumes the HUD `poll_confirm` decision once and runs the
  pending command through `execute_confirmed`.
- If the `#N` element name or role changes between the Confirm prompt and the
  physical approval, execution is dropped.
- Guest speakers are denied Confirm-required / sensitive actions.
- Password-field `#N` actions are refused.
- Only `Origin::LocalPhysical` can approve Confirm.

### UI Automation deadlines

- Tree walks (~1.3 s) and value readback (400 ms) already ran on a dedicated
  worker with a hard deadline.
- Direct element actions (`press` / invoke patterns, `set_value`, `focus`) now
  use the same off-loop worker and a 1.5 s deadline.
- A hung target returns a timeout error. A follow-up call while the worker is
  still stuck returns a busy error instead of queueing more COM work.
- Timeout / busy / dead mapping is unit-tested and does not panic.

### Voice authorization

Investigation notes (spectral backend, synthetic speech): long pause-filled
clips and modest DC bias did **not** collapse same-speaker cosine scores on the
pure-Rust spectral embedder. Live false rejects in the 2026-12-23 telemetry
were on the ONNX WeSpeaker path: long clean owner utterances (5.7–9.1 s,
`voiced_ms` 2520–4220) scored 0.198–0.255 against threshold 0.270, while
accepted owner utterances scored 0.298–0.555.

Code-side mitigations (threshold **not** lowered):

- Shared enrollment / verify prep: DC removal, silence trim, voiced-frame keep.
- Utterances longer than 3.5 s are embedded in overlapping 2.5 s windows; the
  L2-normalized window embeddings are averaged.
- Multi-sample enrollment is unchanged; mixed English/Telugu samples stay.
- CLI helpers (threshold unchanged):
  - `saiva voice score --wav clip.wav`
  - `saiva voice calibrate --wav a.wav --wav b.wav`

Re-enroll on the live Windows mic after this change, then re-check owner vs
impostor scores before treating 0.27 as final for that machine.

### HTTP, cancellation, live-mic bounds

- Planner and STT clients set connect and total timeouts.
- Transient 429/5xx and connect/timeout failures retry at most three times with
  exponential backoff and jitter.
- Desktop actions are never retried by the HTTP helper.
- In-flight planner requests remain cancellable on pause / stop / hotkey.
- WASAPI capture and PTT recording buffers are capped (8 s live queue, 60 s
  PTT) so a stalled consumer cannot grow RAM without bound.
- HUD windows keep `WDA_EXCLUDEFROMCAPTURE`.
- Default STT remains free local `parakeet:v3` when `SAIVA_STT` is unset.

### Packaging and release

- `scripts/package-windows-release.ps1` builds a ZIP with `saiva.exe`,
  `Launch-SaiVa.ps1`, `LICENSE`, `README.md`, `docs/`, install/uninstall
  scripts, and `SHA256SUMS.txt`.
- `scripts/Install-SaiVa.ps1` / `scripts/Uninstall-SaiVa.ps1` are per-user and
  do not install an auto-updater.
- `.github/workflows/release.yml` builds Windows artifacts on `v*` tags and
  `workflow_dispatch`. Authenticode signing runs only when
  `WINDOWS_CERT_PFX_B64` and `WINDOWS_CERT_PASSWORD` are configured; otherwise
  the job prints an unsigned notice and continues.
- `ort` stays pinned at `=2.0.0-rc.15` until a stable 2.0.0 crate exists.

## External prerequisites still required before public GA

These cannot be completed from this repository alone:

1. **Code-signing certificate** — purchase / configure Authenticode secrets.
   Unsigned builds must stay labeled unsigned. Do not generate self-signed
   certs for distribution.
2. **Signed auto-updater and release hosting** — decide hosting, then ship a
   *signed* updater. This tree does **not** add an unsigned auto-updater.
3. **Live Windows mic / HUD checklist** — re-measure idle and live-mic CPU,
   Confirm card click, `WDA_EXCLUDEFROMCAPTURE`, barge-in, and a full
   drive-mode turn on Windows 11 hardware.
4. **Voice-auth live re-enrollment / threshold check** — enroll English +
   Telugu owner samples on the production mic, run `saiva voice calibrate`,
   and confirm impostor (including TTS) scores stay below 0.27.
5. **`ort` stable upgrade** — revisit the `=2.0.0-rc.15` pin when crates.io
   publishes `ort` 2.0.0 stable.

## Manual / hardware steps after this change

- Windows CI (`windows` job) plus a live desktop pass.
- Optional Authenticode signing once a real cert is available.
- Model download (`saiva models download parakeet:v3`) and ONNX Runtime DLL
  placement on the target machine.
