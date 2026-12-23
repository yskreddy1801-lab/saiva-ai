//! Five-role model router, streaming dispatcher, free-first STT, and Live voice.

#[cfg(feature = "native-stt")]
mod asr_native;
mod asr_whisper_rs;
mod catalog;
mod config;
mod dispatcher;
mod download;
mod error;
mod features;
mod http;
mod live;
mod memlayer;
mod ort_runtime;
mod provider;
mod roles;
mod router;
mod stt;
mod tokenizer;
mod voice;
pub mod voice_auth;

#[cfg(feature = "native-stt")]
pub use asr_native::{tdt_step, TdtStep};
pub use catalog::{
    default_model, find_model, local_model_catalog, model_files_ready, LocalModel, ModelFile,
};
pub use config::{
    default_model_dir, normalize_stt_language, AppConfig, ProviderConfig, RoutingConfig,
    VoiceConfig,
};
pub use dispatcher::{run_turn, TurnLog};
pub use download::{download_model, sha256_hex, verify_sha256, HttpFetcher, ModelFetcher};
pub use error::BrainError;
pub use features::{fbank_80, fbank_80_raw, nemo_log_mel, whisper_log_mel};
pub use live::{LiveProvider, LiveSession};
pub use memlayer::{MemlayerClient, MemlayerConfig, MemlayerTurnEvent};
pub use ort_runtime::{find_ort_dylib, route_engine};
pub use provider::{build_openai_chat_body, planner_system_prompt, stream_brain};
pub use roles::{Role, RoleBinding};
pub use router::{local_decide_addressed, local_motor_center, local_verify_changed, RoutePlan};
pub use stt::{
    is_loopback_url, pcm16_to_wav, stt_from_config, FixtureAsr, GroqWhisper, LocalAsr, LoopbackStt,
    OnnxAsr, OpenAiStt, SttBackend,
};
pub use voice::{AuthorizedTranscript, VoicePipeline, VoicePush};
pub use voice_auth::{
    build_embedder, consistent_enrollment_indices, cosine_similarity, embed_speaker_utterance,
    embedding_stats, env_truthy, extract_voiced_pcm, l2_normalize, prepare_speaker_pcm,
    read_wav_pcm16, remove_dc, score_against_store, speaker_embed_windows, speech_activity,
    trim_silence, LastSpeakerInfo, RejectReason, SpeakerEmbedder, SpeakerProfile,
    SpectralSpeakerEmbedder, SpeechActivity, VerifiedVia, VoiceAuthConfig, VoiceAuthDecision,
    VoiceAuthMiddleware, VoiceAuthStatus, VoiceScoreReport, VoiceprintStore,
    DEFAULT_VOICE_AUTH_MIN_MS, DEFAULT_VOICE_AUTH_THRESHOLD, DEFAULT_VOICE_AUTH_TRUST_WINDOW_SECS,
};
