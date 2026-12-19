//! Session control, safety, execution modes, and OS-neutral desktop traits.

mod claim;
mod error;
mod executor;
mod fake;
mod hud;
mod instant;
mod mode;
mod safety;
mod session;
mod takeover;
mod traits;
mod voice_gate;

pub use claim::DesktopClaim;
pub use error::CoreError;
pub use executor::{execute_command, ExecOutcome, ExecReport};
pub use fake::{
    FakeAccessibility, FakeAudio, FakeCapture, FakeCredentials, FakeDesktop, FakeHud, FakeInput,
    FakeTakeover,
};
pub use hud::{HudPill, TargetCue};
pub use instant::instant_command;
pub use mode::ExecutionMode;
pub use safety::{is_risky, SafetyDecision, SafetyGate, CALM_GUARD_MS};
pub use session::{Session, SessionState, SessionStatus, ONBOARDING_PROMPT};
pub use takeover::{TakeoverEvent, TakeoverMonitor, ESC_DOUBLE_WINDOW_MS};
pub use traits::{
    AccessibilityNode, AccessibilityTree, AudioEngine, CapturedFrame, ConfirmDecision,
    CredentialStore, DesktopBackends, InputDriver, OverlayHud, ScreenCapture, SpeechSynth,
    TakeoverHooks,
};
pub use voice_gate::{
    tone, VoiceGate, VoiceGateEvent, VoicePolicy, END_PAUSE_WINDOWS, ONSET_WINDOWS,
    PREROLL_SAMPLES, SAMPLE_RATE_HZ, SPECULATIVE_PAUSE_WINDOWS, WINDOW_SAMPLES,
};

pub use saiva_protocol::{Command, Origin};
