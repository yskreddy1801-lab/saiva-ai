//! Five-role model router, streaming dispatcher, free-first STT, and Live voice.

mod catalog;
mod config;
mod dispatcher;
mod download;
mod error;
mod live;
mod provider;
mod roles;
mod router;
mod stt;
mod voice;

pub use catalog::{default_model, find_model, local_model_catalog, LocalModel, ModelFile};
pub use config::{default_model_dir, AppConfig, ProviderConfig, RoutingConfig, VoiceConfig};
pub use dispatcher::{run_turn, TurnLog};
pub use download::{download_model, sha256_hex, verify_sha256, HttpFetcher, ModelFetcher};
pub use error::BrainError;
pub use live::{LiveProvider, LiveSession};
pub use provider::{planner_system_prompt, stream_brain};
pub use roles::{Role, RoleBinding};
pub use router::{local_decide_addressed, local_motor_center, local_verify_changed, RoutePlan};
pub use stt::{
    is_loopback_url, pcm16_to_wav, stt_from_config, FixtureAsr, GroqWhisper, LocalAsr, LoopbackStt,
    OnnxAsr, SttBackend,
};
pub use voice::{VoicePipeline, VoicePush};
