//! Session control, safety, execution modes, and OS-neutral desktop traits.

mod audio;
mod audit;
mod cancel;
mod capture_util;
mod claim;
mod cursor;
mod deadline;
mod error;
mod executor;
mod fake;
mod gesture;
mod hud;
mod hud_hit;
mod instant;
mod mode;
mod policy;
mod preflight;
mod safety;
mod session;
mod som;
mod speaker;
mod takeover;
mod traits;
mod uia_dispatch;
mod uia_index;
mod uia_rank;
mod voice_gate;

pub use audio::{
    downmix_to_mono, extend_bounded_pcm, resample_mono_i16, to_voice_gate_pcm, MAX_CAPTURE_SAMPLES,
    MAX_PTT_SAMPLES,
};
pub use capture_util::{
    composite_private, jpeg_dimensions, map_image_coord_to_desktop, map_image_point_to_desktop,
    scale_to_max_edge, virtual_screen_to_abs, Rect as CaptureRect,
};
pub use gesture::{
    ease_out_cubic, interpolate_path, parse_hotkey_spec, smooth_scroll_steps, GestureConfig,
    MouseSpeed, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
};
pub use hud_hit::{
    confirm_card_hit, physical_confirm_decision, pill_bar_hit, ConfirmHit, PillHit, CONFIRM_H,
    PILL_H, PILL_W, STOP_CHIP_W, STOP_CHIP_X,
};

pub use audit::{
    default_audit_path, format_unix_rfc3339, now_utc_rfc3339, scrub_command, scrub_secrets,
    AuditEntry, AuditEventType, AuditLogger, AuditOutcome, AuditStatusSummary, ENV_AUDIT_LOG,
    ENV_AUDIT_LOG_PATH,
};
pub use cancel::WorkCancel;
pub use claim::DesktopClaim;
pub use cursor::{clip_tile, copy_bgra_block};
pub use deadline::{uia_deadline_error, DeadlineError, DeadlineWorker};
pub use error::CoreError;
pub use executor::{execute_command, execute_confirmed, ExecOutcome, ExecReport};
pub use fake::{
    FakeAccessibility, FakeAudio, FakeCapture, FakeCredentials, FakeDesktop, FakeHud, FakeInput,
    FakeTakeover,
};
pub use hud::{ActionFx, HudPill, TargetCue};
pub use instant::{instant_command, session_reflex, SessionReflex};
pub use mode::ExecutionMode;
pub use policy::{
    builtin_default_rules, default_policy_path, env_flag_enabled, is_cloud_provider,
    load_rules_file, pattern_matches, save_rules_file, AppPolicyEngine, PolicyAction,
    PolicyConfigFile, PolicyDecisionKind, PolicyEvaluation, PolicyMatchTarget, PolicyRule,
    PolicyStatusSummary, ENV_APP_POLICY, ENV_APP_POLICY_FILE,
};
pub use preflight::{
    evaluate_preflight, is_global_hotkey, PreflightTarget, WindowObservation, WindowProbe,
    BOUNDS_TOLERANCE_PX,
};
pub use safety::{is_risky, remote_launch_target, SafetyDecision, SafetyGate, CALM_GUARD_MS};
pub use session::{
    Session, SessionState, SessionStatus, TurnMemory, MAX_SESSION_MEMORY_TURNS, ONBOARDING_PROMPT,
};
pub use som::{
    badge_dimensions, draw_som_overlay, is_interactive_som_role, is_text_input_role,
    select_prioritized_nodes, select_som_boxes, som_boxes_from_nodes, som_enabled,
    som_enabled_from_value, som_explicitly_enabled, SomBox, ENV_SOM_OVERLAY,
    MAIN_CONTENT_Y_THRESHOLD,
};
pub use speaker::{ActiveSpeaker, SpeakerRole};
pub use takeover::{TakeoverAction, TakeoverEvent, TakeoverMonitor, ESC_DOUBLE_WINDOW_MS};
pub use traits::{
    AccessibilityNode, AccessibilityTree, AudioEngine, CapturedFrame, ConfirmDecision,
    CredentialStore, DesktopBackends, InputDriver, OverlayHud, ScreenCapture, SpeechSynth,
    TakeoverHooks,
};
pub use uia_dispatch::{
    client_lparam, press_pattern_order, require_actionable_node, screen_to_client, UiaPattern,
};
pub use uia_index::{find_indexed, index_visible_nodes};
pub use uia_rank::{
    rank_and_prune, rank_score, readback_suffix, FieldValue, RankSignals, MAX_RANKED_UIA_NODES,
    READBACK_CONFIRMED, READBACK_MISMATCH, READBACK_PASSWORD,
};
pub use voice_gate::{
    tone, VoiceGate, VoiceGateEvent, VoicePolicy, END_PAUSE_WINDOWS, ONSET_WINDOWS,
    PREROLL_SAMPLES, SAMPLE_RATE_HZ, SPECULATIVE_PAUSE_WINDOWS, WINDOW_SAMPLES,
};

pub use saiva_protocol::{Command, Origin};
