//! Session control, safety, execution modes, and OS-neutral desktop traits.

mod audio;
mod audit;
mod browser_launch;
mod cancel;
mod capture_util;
mod claim;
mod cursor;
mod custom_instructions;
mod deadline;
mod error;
mod executor;
mod fake;
mod gesture;
mod hud;
mod hud_hit;
mod instant;
mod live_safety;
mod live_screen;
mod memory_store;
mod mode;
mod overlay;
mod policy;
mod preflight;
mod quick_prompt;
mod risk;
mod safety;
mod session;
mod som;
mod speaker;
mod steer;
mod takeover;
mod task_snapshot;
mod traits;
mod uia_dispatch;
mod uia_index;
mod uia_rank;
mod utterance;
mod voice_gate;
mod wake_word;

pub use audio::{
    downmix_to_mono, extend_bounded_pcm, resample_mono_i16, to_voice_gate_pcm, MAX_CAPTURE_SAMPLES,
    MAX_PTT_SAMPLES,
};
pub use browser_launch::{browser_exe_name, missing_browser_error, validate_browser_launch};
pub use capture_util::{
    composite_private, jpeg_dimensions, map_image_coord_to_desktop, map_image_point_to_desktop,
    scale_to_max_edge, virtual_screen_to_abs, Rect as CaptureRect,
};
pub use gesture::{
    classify_hotkey_registration, ease_out_cubic, interpolate_path, parse_hotkey_spec,
    smooth_scroll_steps, GestureConfig, HotkeyRegisterResult, MouseSpeed, MOD_ALT, MOD_CONTROL,
    MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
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
pub use custom_instructions::{
    format_user_preferences_block, sanitize_custom_instructions, MAX_CUSTOM_INSTRUCTIONS,
    PREFS_BEGIN, PREFS_END,
};
pub use deadline::{uia_deadline_error, DeadlineError, DeadlineWorker};
pub use error::CoreError;
pub use executor::{execute_command, execute_confirmed, ExecOutcome, ExecReport};
pub use fake::{
    FakeAccessibility, FakeAudio, FakeCapture, FakeCredentials, FakeDesktop, FakeHud, FakeInput,
    FakeTakeover,
};
pub use hud::{ActionFx, HudPill, TargetCue};
pub use instant::{instant_command, session_reflex, SessionReflex};
pub use live_safety::{live_safety_check, LiveTarget};
pub use live_screen::{
    frame_diff, rest_keyframe_hint, AdaptiveKeyframeStream, FrameDecision, FrameStreamConfig,
    Keyframe, LiveVideoSession, RestKeyframeSink,
};
pub use memory_store::{
    clear_memory_file, format_persistent_context, load_memory, memory_path, push_turn, redact_turn,
    save_memory_atomic, MemoryConfig, MemoryFile, DEFAULT_MEMORY_TURNS,
};
pub use mode::ExecutionMode;
pub use overlay::{
    arrow_bounds, badge_anchor, clamp_radius, confirm_frame, target_frame, OverlayCmd,
    OverlayScene, OverlayStyle,
};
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
pub use quick_prompt::{
    handle_quick_prompt_key, layout_quick_prompt, should_skip_quick_prompt, status_for_event,
    QuickPromptEvent, QuickPromptKey, QuickPromptLayout, QUICK_PROMPT_H, QUICK_PROMPT_W,
};
pub use risk::{
    apply_llm_risk, classify_risk, destructive_label, window_looks_sensitive, LlmRiskCheck,
    LlmRiskVerdict, NoLlmRiskCheck, RiskContext, RiskVerdict,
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
pub use steer::{
    accept_steer, format_steer_block, SteerAccept, SteerItem, SteerQueue, SteerSource,
};
pub use takeover::{TakeoverAction, TakeoverEvent, TakeoverMonitor, ESC_DOUBLE_WINDOW_MS};
pub use task_snapshot::TaskSnapshot;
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
pub use utterance::{
    classify_partial, coalesce_partial_and_final, is_speculative_safe_command, partial_must_wait,
    CoalescedUtterance, PartialAction, SpeculativeTurn,
};
pub use voice_gate::{
    tone, VoiceGate, VoiceGateEvent, VoicePolicy, END_PAUSE_WINDOWS, ONSET_WINDOWS,
    PREROLL_SAMPLES, SAMPLE_RATE_HZ, SPECULATIVE_PAUSE_WINDOWS, WINDOW_SAMPLES,
};
pub use wake_word::{
    normalize_phrase, phrase_matches, KeywordSpotter, NoKwsModel, WakeDecision, WakePhraseGate,
    WakeWordStatus, DEFAULT_WAKE_COOLDOWN_MS, DEFAULT_WAKE_PHRASE,
};

pub use saiva_protocol::{Command, Origin};
