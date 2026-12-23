mod audio_prep;
mod embedder;
mod score;
mod store;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use saiva_core::{ActiveSpeaker, SAMPLE_RATE_HZ};
use serde::{Deserialize, Serialize};

use crate::error::BrainError;

pub use audio_prep::{
    consistent_enrollment_indices, extract_voiced_pcm, prepare_speaker_pcm, remove_dc,
    speaker_embed_windows, speech_activity, trim_silence, SpeechActivity, ENROLL_CONSISTENCY_MIN,
};
#[cfg(feature = "native-stt")]
pub use embedder::OnnxSpeakerEmbedder;
pub use embedder::{cosine_similarity, l2_normalize, SpeakerEmbedder, SpectralSpeakerEmbedder};
pub use score::{embed_speaker_utterance, embedding_stats, score_against_store, VoiceScoreReport};
pub use store::{protect_bytes, unprotect_bytes, SpeakerProfile, VoiceprintMatch, VoiceprintStore};

pub(crate) use store::profile_score as store_score;

/// Default ONNX cosine threshold. Calibrated on real microphone audio from the
/// enrolled owner: short (~1 s) quiet-mic attempts on 21 Dec scored 0.29-0.48
/// and were wrongly rejected at 0.50, while the accepted "Open Microsoft Edge"
/// turn scored about 0.56. Windows TTS David/Zira impostors score at most 0.18
/// on full clips and 0.22 on short cuts once the noise enrollment sample is
/// ignored. 0.27 accepts the owner's attempts and keeps TTS rejected.
pub const DEFAULT_VOICE_AUTH_THRESHOLD: f32 = 0.27;
pub const DEFAULT_SPECTRAL_VOICE_AUTH_THRESHOLD: f32 = 0.86;
pub const DEFAULT_VOICE_AUTH_MIN_MS: u64 = 700;
pub const DEFAULT_VOICE_AUTH_TRUST_WINDOW_SECS: u64 = 20;
/// Minimum cosine similarity for a below-threshold ("near-miss") rejection to
/// keep an already active sliding trust window for the same previously verified
/// speaker. Lower scores (or a different candidate) wipe the trust window. The
/// acceptance threshold itself is unchanged.
pub const NEAR_MISS_TRUST_FLOOR: f32 = 0.18;

#[derive(Debug, Clone)]
pub struct VoiceAuthConfig {
    pub enabled: bool,
    pub backend: String,
    pub model_path: PathBuf,
    pub store_path: PathBuf,
    pub threshold: f32,
    pub min_utterance_ms: u64,
    pub trust_window_secs: u64,
}

impl VoiceAuthConfig {
    pub fn from_env(store_path: &Path, model_dir: &Path) -> Self {
        let enabled = env_truthy("SAIVA_VOICE_AUTH");
        let backend = std::env::var("SAIVA_VOICE_AUTH_BACKEND")
            .ok()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "onnx".to_string());
        let model_path = std::env::var("SAIVA_VOICE_AUTH_MODEL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| model_dir.join("speaker_embed.onnx"));
        let store_path = std::env::var("SAIVA_VOICE_AUTH_STORE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| store_path.to_path_buf());
        let default_threshold = if backend == "spectral" {
            DEFAULT_SPECTRAL_VOICE_AUTH_THRESHOLD
        } else {
            DEFAULT_VOICE_AUTH_THRESHOLD
        };
        let threshold = std::env::var("SAIVA_VOICE_AUTH_THRESHOLD")
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .map(|v| v.clamp(0.0, 1.0))
            .unwrap_or(default_threshold);
        let min_utterance_ms = std::env::var("SAIVA_VOICE_AUTH_MIN_MS")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_VOICE_AUTH_MIN_MS);
        let trust_window_secs = std::env::var("SAIVA_VOICE_AUTH_TRUST_WINDOW_SECS")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_VOICE_AUTH_TRUST_WINDOW_SECS);
        Self {
            enabled,
            backend,
            model_path,
            store_path,
            threshold,
            min_utterance_ms,
            trust_window_secs,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifiedVia {
    Voiceprint,
    TrustWindow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectReason {
    BelowThreshold,
    TooShortUnauthenticated,
    NoEnrolledSpeakers,
    IncompatibleVoiceprint,
    BackendUnavailable,
    EmbedderError,
}

impl RejectReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BelowThreshold => "below_threshold",
            Self::TooShortUnauthenticated => "too_short_unauthenticated",
            Self::NoEnrolledSpeakers => "no_enrolled_speakers",
            Self::IncompatibleVoiceprint => "incompatible_voiceprint",
            Self::BackendUnavailable => "backend_unavailable",
            Self::EmbedderError => "embedder_error",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum VoiceAuthDecision {
    Accepted {
        speaker: ActiveSpeaker,
        similarity: f32,
        via: VerifiedVia,
        duration_ms: u64,
    },
    Rejected {
        reason: RejectReason,
        best_similarity: Option<f32>,
        best_candidate: Option<String>,
        duration_ms: u64,
        detail: String,
    },
}

impl VoiceAuthDecision {
    pub fn is_accepted(&self) -> bool {
        matches!(self, Self::Accepted { .. })
    }

    pub fn duration_ms(&self) -> u64 {
        match self {
            Self::Accepted { duration_ms, .. } | Self::Rejected { duration_ms, .. } => *duration_ms,
        }
    }

    pub fn similarity(&self) -> Option<f32> {
        match self {
            Self::Accepted { similarity, .. } => Some(*similarity),
            Self::Rejected {
                best_similarity, ..
            } => *best_similarity,
        }
    }

    pub fn best_candidate(&self) -> Option<&str> {
        match self {
            Self::Accepted { speaker, .. } => Some(&speaker.name),
            Self::Rejected { best_candidate, .. } => best_candidate.as_deref(),
        }
    }

    pub fn detail(&self) -> Option<&str> {
        match self {
            Self::Accepted { .. } => None,
            Self::Rejected { detail, .. } => Some(detail.as_str()),
        }
    }

    pub fn reason_str(&self) -> Option<&'static str> {
        match self {
            Self::Accepted { .. } => None,
            Self::Rejected { reason, .. } => Some(reason.as_str()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LastSpeakerInfo {
    pub id: String,
    pub name: String,
    pub role: saiva_core::SpeakerRole,
    pub similarity: f32,
    pub via: VerifiedVia,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceAuthStatus {
    pub enabled: bool,
    pub backend: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_error: Option<String>,
    pub enrolled_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_speaker: Option<LastSpeakerInfo>,
    pub threshold: f32,
    pub min_utterance_ms: u64,
    pub trust_window_secs: u64,
    pub accepted_count: u64,
    pub rejected_count: u64,
}

impl VoiceAuthStatus {
    pub fn disabled(enrolled_count: usize) -> Self {
        Self {
            enabled: false,
            backend: "disabled".to_string(),
            backend_error: None,
            enrolled_count,
            last_speaker: None,
            threshold: DEFAULT_VOICE_AUTH_THRESHOLD,
            min_utterance_ms: DEFAULT_VOICE_AUTH_MIN_MS,
            trust_window_secs: DEFAULT_VOICE_AUTH_TRUST_WINDOW_SECS,
            accepted_count: 0,
            rejected_count: 0,
        }
    }
}

struct VerifiedSession {
    speaker: ActiveSpeaker,
    verified_at: Instant,
    similarity: f32,
}

/// Opt-in local Voice Authorization middleware sitting between VoiceGate (VAD)
/// and STT. Rejects unauthorized voices locally before any STT or LLM call.
pub struct VoiceAuthMiddleware {
    config: VoiceAuthConfig,
    store: VoiceprintStore,
    embedder: Option<Box<dyn SpeakerEmbedder>>,
    backend_error: Option<String>,
    last_verified: Option<VerifiedSession>,
    last_speaker: Option<LastSpeakerInfo>,
    accepted_count: u64,
    rejected_count: u64,
}

impl VoiceAuthMiddleware {
    /// Construct from environment variables. Returns `None` when `SAIVA_VOICE_AUTH`
    /// is disabled (the default). When enabled with a missing ONNX model, logs an
    /// actionable error and fails closed without crashing the daemon.
    pub fn from_env(store_path: &Path, model_dir: &Path) -> Option<Self> {
        let cfg = VoiceAuthConfig::from_env(store_path, model_dir);
        if !cfg.enabled {
            return None;
        }
        let store = match VoiceprintStore::load(&cfg.store_path) {
            Ok(s) => s,
            Err(err) => {
                tracing::error!(
                    store = %cfg.store_path.display(),
                    error = %err,
                    "failed to load voiceprint store; starting with empty store"
                );
                VoiceprintStore::new()
            }
        };
        let (embedder, backend_error) = match build_embedder(&cfg) {
            Ok(e) => (Some(e), None),
            Err(err) => {
                tracing::error!(
                    backend = %cfg.backend,
                    model = %cfg.model_path.display(),
                    error = %err,
                    "voice authorization enabled but speaker embedder failed to initialize; failing closed"
                );
                (None, Some(err.to_string()))
            }
        };
        Some(Self {
            config: cfg,
            store,
            embedder,
            backend_error,
            last_verified: None,
            last_speaker: None,
            accepted_count: 0,
            rejected_count: 0,
        })
    }

    /// Construct directly with a custom or test `SpeakerEmbedder`.
    pub fn with_embedder(
        config: VoiceAuthConfig,
        store: VoiceprintStore,
        embedder: Box<dyn SpeakerEmbedder>,
    ) -> Self {
        Self {
            config,
            store,
            embedder: Some(embedder),
            backend_error: None,
            last_verified: None,
            last_speaker: None,
            accepted_count: 0,
            rejected_count: 0,
        }
    }

    /// Reload enrolled voiceprints from disk (e.g. after CLI enrollment).
    pub fn reload_store(&mut self) -> Result<(), BrainError> {
        self.store = VoiceprintStore::load(&self.config.store_path)?;
        Ok(())
    }

    pub fn store(&self) -> &VoiceprintStore {
        &self.store
    }

    pub fn config(&self) -> &VoiceAuthConfig {
        &self.config
    }

    /// Verify a 16 kHz PCM16 speech segment at timestamp `now`.
    pub fn verify(&mut self, pcm16: &[i16], now: Instant) -> VoiceAuthDecision {
        let decision = self.verify_inner(pcm16, now);
        if let VoiceAuthDecision::Rejected { .. } = &decision {
            dump_rejected_audio(pcm16, &decision, self.embedder.as_ref().map(|e| e.name()));
        }
        decision
    }

    fn verify_inner(&mut self, pcm16: &[i16], now: Instant) -> VoiceAuthDecision {
        let duration_ms = (pcm16.len() as u64 * 1000) / SAMPLE_RATE_HZ as u64;

        if self.store.is_empty() {
            self.rejected_count += 1;
            tracing::warn!(
                duration_ms,
                reason = "no_enrolled_speakers",
                "voice_auth rejected utterance: no enrolled speakers"
            );
            return VoiceAuthDecision::Rejected {
                reason: RejectReason::NoEnrolledSpeakers,
                best_similarity: None,
                best_candidate: None,
                duration_ms,
                detail: "no speakers enrolled; run `saiva voice enroll <name>`".into(),
            };
        }

        // Short command (< min_utterance_ms): use sliding trust window anchored
        // to the last full voiceprint-verified speaker turn.
        if duration_ms < self.config.min_utterance_ms {
            let window = Duration::from_secs(self.config.trust_window_secs);
            if let Some(ref verified) = self.last_verified {
                if now.saturating_duration_since(verified.verified_at) <= window {
                    let speaker = verified.speaker.clone();
                    let similarity = verified.similarity;
                    self.accepted_count += 1;
                    self.last_speaker = Some(LastSpeakerInfo {
                        id: speaker.id.clone(),
                        name: speaker.name.clone(),
                        role: speaker.role,
                        similarity,
                        via: VerifiedVia::TrustWindow,
                    });
                    tracing::info!(
                        speaker = %speaker.name,
                        role = %speaker.role,
                        duration_ms,
                        similarity,
                        via = "trust_window",
                        "voice_auth accepted short utterance via sliding trust window"
                    );
                    return VoiceAuthDecision::Accepted {
                        speaker,
                        similarity,
                        via: VerifiedVia::TrustWindow,
                        duration_ms,
                    };
                }
            }
            self.rejected_count += 1;
            tracing::warn!(
                duration_ms,
                min_utterance_ms = self.config.min_utterance_ms,
                reason = "too_short_unauthenticated",
                "voice_auth rejected short utterance: no active verified trust window"
            );
            return VoiceAuthDecision::Rejected {
                reason: RejectReason::TooShortUnauthenticated,
                best_similarity: None,
                best_candidate: None,
                duration_ms,
                detail: format!(
                    "utterance too short ({duration_ms}ms < {}ms) without an active verified session",
                    self.config.min_utterance_ms
                ),
            };
        }

        // Full utterance (>= min_utterance_ms): ALWAYS compute speaker embedding
        // and match against enrolled voiceprints (never bypassed by trust window).
        let Some(embedder) = self.embedder.as_mut() else {
            self.last_verified = None;
            self.rejected_count += 1;
            let detail = self
                .backend_error
                .clone()
                .unwrap_or_else(|| "speaker embedder backend unavailable".into());
            tracing::warn!(
                duration_ms,
                reason = "backend_unavailable",
                detail = %detail,
                "voice_auth rejected utterance: backend unavailable"
            );
            return VoiceAuthDecision::Rejected {
                reason: RejectReason::BackendUnavailable,
                best_similarity: None,
                best_candidate: None,
                duration_ms,
                detail,
            };
        };

        let backend_name = embedder.name();
        let backend_ver = embedder.version();
        // Shared prep (DC, trim, voiced frames) plus multi-window averaging on
        // long utterances. Threshold is unchanged.
        let emb = match score::embed_speaker_utterance(&mut **embedder, pcm16) {
            Ok(e) => e,
            Err(err) => {
                self.last_verified = None;
                self.rejected_count += 1;
                tracing::warn!(
                    duration_ms,
                    reason = "embedder_error",
                    error = %err,
                    "voice_auth rejected utterance: embedder error"
                );
                return VoiceAuthDecision::Rejected {
                    reason: RejectReason::EmbedderError,
                    best_similarity: None,
                    best_candidate: None,
                    duration_ms,
                    detail: err.to_string(),
                };
            }
        };

        match self
            .store
            .match_embedding_for(&emb, backend_name, backend_ver)
        {
            VoiceprintMatch::Matched(profile, similarity) => {
                if similarity >= self.config.threshold {
                    let speaker = ActiveSpeaker {
                        id: profile.id.clone(),
                        name: profile.name.clone(),
                        role: profile.role,
                    };
                    self.last_verified = Some(VerifiedSession {
                        speaker: speaker.clone(),
                        verified_at: now,
                        similarity,
                    });
                    self.last_speaker = Some(LastSpeakerInfo {
                        id: speaker.id.clone(),
                        name: speaker.name.clone(),
                        role: speaker.role,
                        similarity,
                        via: VerifiedVia::Voiceprint,
                    });
                    self.accepted_count += 1;
                    tracing::info!(
                        speaker = %speaker.name,
                        role = %speaker.role,
                        backend = backend_name,
                        duration_ms,
                        similarity,
                        threshold = self.config.threshold,
                        via = "voiceprint",
                        "voice_auth accepted utterance"
                    );
                    return VoiceAuthDecision::Accepted {
                        speaker,
                        similarity,
                        via: VerifiedVia::Voiceprint,
                        duration_ms,
                    };
                }
                // Near-miss (>= NEAR_MISS_TRUST_FLOOR) for the same previously
                // verified speaker keeps the sliding trust window; a clear
                // low-score rejection or a different candidate wipes it.
                let preserved_trust_window = similarity >= NEAR_MISS_TRUST_FLOOR
                    && self
                        .last_verified
                        .as_ref()
                        .is_some_and(|v| v.speaker.id == profile.id);
                if !preserved_trust_window {
                    self.last_verified = None;
                }
                self.rejected_count += 1;
                let best_name = profile.name.clone();
                tracing::warn!(
                    best_candidate = %best_name,
                    backend = backend_name,
                    similarity,
                    threshold = self.config.threshold,
                    preserved_trust_window,
                    duration_ms,
                    reason = "below_threshold",
                    "voice_auth rejected utterance below cosine threshold"
                );
                VoiceAuthDecision::Rejected {
                    reason: RejectReason::BelowThreshold,
                    best_similarity: Some(similarity),
                    best_candidate: Some(best_name),
                    duration_ms,
                    detail: format!(
                        "speaker similarity {similarity:.3} below threshold {:.3}",
                        self.config.threshold
                    ),
                }
            }
            VoiceprintMatch::Incompatible { detail } => {
                self.last_verified = None;
                self.rejected_count += 1;
                tracing::warn!(
                    backend = backend_name,
                    backend_version = backend_ver,
                    duration_ms,
                    reason = "incompatible_voiceprint",
                    detail = %detail,
                    "voice_auth rejected utterance: incompatible stored voiceprint"
                );
                VoiceAuthDecision::Rejected {
                    reason: RejectReason::IncompatibleVoiceprint,
                    best_similarity: None,
                    best_candidate: None,
                    duration_ms,
                    detail,
                }
            }
            VoiceprintMatch::NoProfiles => {
                self.last_verified = None;
                self.rejected_count += 1;
                VoiceAuthDecision::Rejected {
                    reason: RejectReason::NoEnrolledSpeakers,
                    best_similarity: None,
                    best_candidate: None,
                    duration_ms,
                    detail: "no matching speaker profile".into(),
                }
            }
        }
    }

    pub fn status(&self) -> VoiceAuthStatus {
        let backend = self
            .embedder
            .as_ref()
            .map(|e| e.name().to_string())
            .unwrap_or_else(|| self.config.backend.clone());
        VoiceAuthStatus {
            enabled: self.config.enabled,
            backend,
            backend_error: self.backend_error.clone(),
            enrolled_count: self.store.len(),
            last_speaker: self.last_speaker.clone(),
            threshold: self.config.threshold,
            min_utterance_ms: self.config.min_utterance_ms,
            trust_window_secs: self.config.trust_window_secs,
            accepted_count: self.accepted_count,
            rejected_count: self.rejected_count,
        }
    }
}

/// Build a speaker embedder according to `VoiceAuthConfig`.
pub fn build_embedder(cfg: &VoiceAuthConfig) -> Result<Box<dyn SpeakerEmbedder>, BrainError> {
    match cfg.backend.as_str() {
        "spectral" | "fallback" | "pure_rust" => Ok(Box::new(SpectralSpeakerEmbedder::new())),
        "onnx" => {
            #[cfg(feature = "native-stt")]
            {
                Ok(Box::new(OnnxSpeakerEmbedder::load(&cfg.model_path)?))
            }
            #[cfg(not(feature = "native-stt"))]
            {
                Err(BrainError::Provider(
                    "ONNX speaker embedder requires the `native-stt` feature; set SAIVA_VOICE_AUTH_BACKEND=spectral for pure-Rust fallback".into(),
                ))
            }
        }
        other => Err(BrainError::Provider(format!(
            "unknown SAIVA_VOICE_AUTH_BACKEND '{other}' (expected 'onnx' or 'spectral')"
        ))),
    }
}

/// Read a 16-bit PCM WAV file (mono or stereo, resampled to 16 kHz mono if needed).
pub fn read_wav_pcm16(path: &Path) -> Result<Vec<i16>, BrainError> {
    let bytes = std::fs::read(path).map_err(|e| BrainError::Provider(e.to_string()))?;
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(BrainError::Provider(format!(
            "{} is not a valid RIFF WAVE file",
            path.display()
        )));
    }
    let mut pos = 12usize;
    let mut channels = 1u16;
    let mut sample_rate = 16_000u32;
    let mut bits_per_sample = 16u16;
    let mut data_slice: Option<&[u8]> = None;

    while pos + 8 <= bytes.len() {
        let chunk_id = &bytes[pos..pos + 4];
        let chunk_len = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        pos += 8;
        if pos + chunk_len > bytes.len() {
            break;
        }
        if chunk_id == b"fmt " && chunk_len >= 16 {
            let audio_fmt = u16::from_le_bytes(bytes[pos..pos + 2].try_into().unwrap());
            if audio_fmt != 1 {
                return Err(BrainError::Provider(format!(
                    "unsupported WAV format {audio_fmt} (only PCM=1 supported)"
                )));
            }
            channels = u16::from_le_bytes(bytes[pos + 2..pos + 4].try_into().unwrap());
            sample_rate = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap());
            bits_per_sample = u16::from_le_bytes(bytes[pos + 14..pos + 16].try_into().unwrap());
        } else if chunk_id == b"data" {
            data_slice = Some(&bytes[pos..pos + chunk_len]);
            break;
        }
        pos += chunk_len + (chunk_len % 2);
    }

    if bits_per_sample != 16 {
        return Err(BrainError::Provider(format!(
            "unsupported WAV bit depth {bits_per_sample} (expected 16-bit PCM)"
        )));
    }
    let data =
        data_slice.ok_or_else(|| BrainError::Provider("WAV file missing data chunk".into()))?;
    let interleaved: Vec<i16> = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| i16::from_le_bytes(*c))
        .collect();
    Ok(saiva_core::to_voice_gate_pcm(
        &interleaved,
        channels,
        sample_rate,
    ))
}

pub fn env_truthy(key: &str) -> bool {
    std::env::var(key)
        .ok()
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

fn debug_dump_enabled() -> bool {
    ["SAIVA_DEBUG_AUDIO", "SAIVA_DEBUG_FRAMES"]
        .iter()
        .any(|key| {
            std::env::var(key)
                .ok()
                .map(|v| {
                    let v = v.trim();
                    v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes")
                })
                .unwrap_or(false)
        })
}

/// When debug audio is enabled, save the audio of a rejected utterance to
/// debug/last_rejected_audio.wav plus last_rejected_audio.txt so rejections
/// can be inspected later.
fn dump_rejected_audio(pcm16: &[i16], decision: &VoiceAuthDecision, backend: Option<&str>) {
    if !debug_dump_enabled() {
        return;
    }
    let VoiceAuthDecision::Rejected {
        reason,
        best_similarity,
        best_candidate,
        duration_ms,
        detail,
    } = decision
    else {
        return;
    };
    let base = std::env::var("SAIVA_RUNTIME_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("saiva"));
    let dir = base.join("debug");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let _ = std::fs::write(
        dir.join("last_rejected_audio.wav"),
        crate::stt::pcm16_to_wav(pcm16, 16_000),
    );
    let activity = audio_prep::speech_activity(pcm16);
    let trimmed = audio_prep::prepare_speaker_pcm(pcm16);
    let peak = pcm16.iter().map(|&s| i32::from(s).abs()).max().unwrap_or(0);
    let score = best_similarity
        .map(|s| format!("{s:.3}"))
        .unwrap_or_else(|| "n/a".to_string());
    let meta = format!(
        "reason={}\nbackend={}\nscore={}\ncandidate={}\nduration_ms={}\ntrimmed_ms={}\nactive_ms={}\nvoiced_ms={}\nspeech_dbfs={:.1}\nnoise_dbfs={:.1}\npeak={}\ndetail={}\n",
        reason.as_str(),
        backend.unwrap_or("unavailable"),
        score,
        best_candidate.as_deref().unwrap_or("n/a"),
        duration_ms,
        trimmed.len() as u64 * 1000 / 16_000,
        activity.active_ms,
        activity.voiced_ms,
        activity.speech_dbfs,
        activity.noise_dbfs,
        peak,
        detail
    );
    let _ = std::fs::write(dir.join("last_rejected_audio.txt"), &meta);
    // Append-only history so consecutive rejections are all inspectable.
    let line = meta.replace('\n', " ");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("rejected_audio.log"))
    {
        use std::io::Write;
        let _ = writeln!(f, "{line}");
    }
}

#[cfg(test)]
mod near_miss_tests {
    use super::*;
    use saiva_core::SpeakerRole;
    use std::collections::VecDeque;

    struct SeqEmbedder {
        outputs: VecDeque<Vec<f32>>,
    }

    impl SpeakerEmbedder for SeqEmbedder {
        fn name(&self) -> &'static str {
            "test-seq"
        }
        fn version(&self) -> u32 {
            1
        }
        fn embed(&mut self, _pcm16: &[i16]) -> Result<Vec<f32>, BrainError> {
            Ok(self.outputs.pop_front().unwrap_or_else(|| vec![1.0, 0.0]))
        }
    }

    fn unit_vec_for_cosine(cos: f32) -> Vec<f32> {
        let sin = (1.0 - cos * cos).max(0.0).sqrt();
        vec![cos, sin]
    }

    fn make_middleware(outputs: Vec<Vec<f32>>) -> VoiceAuthMiddleware {
        let mut store = VoiceprintStore::new();
        store
            .enroll_with_meta(
                "Sai",
                SpeakerRole::Owner,
                vec![vec![1.0, 0.0]],
                Some("test-seq"),
                Some(1),
            )
            .unwrap();
        let cfg = VoiceAuthConfig {
            enabled: true,
            backend: "test-seq".into(),
            model_path: PathBuf::from("unused"),
            store_path: PathBuf::from("unused"),
            threshold: 0.27,
            min_utterance_ms: 700,
            trust_window_secs: 20,
        };
        VoiceAuthMiddleware::with_embedder(
            cfg,
            store,
            Box::new(SeqEmbedder {
                outputs: outputs.into(),
            }),
        )
    }

    const FULL: usize = 16_000; // 1000 ms
    const SHORT: usize = 4_800; // 300 ms

    #[test]
    fn near_miss_same_speaker_preserves_trust_window() {
        let mut mw = make_middleware(vec![unit_vec_for_cosine(0.60), unit_vec_for_cosine(0.22)]);
        let t0 = Instant::now();
        assert!(matches!(
            mw.verify(&vec![2000i16; FULL], t0),
            VoiceAuthDecision::Accepted {
                via: VerifiedVia::Voiceprint,
                ..
            }
        ));
        assert!(matches!(
            mw.verify(&vec![2000i16; FULL], t0 + Duration::from_secs(2)),
            VoiceAuthDecision::Rejected {
                reason: RejectReason::BelowThreshold,
                ..
            }
        ));
        assert!(matches!(
            mw.verify(&vec![2000i16; SHORT], t0 + Duration::from_secs(4)),
            VoiceAuthDecision::Accepted {
                via: VerifiedVia::TrustWindow,
                ..
            }
        ));
    }

    #[test]
    fn low_score_rejection_wipes_trust_window() {
        let mut mw = make_middleware(vec![unit_vec_for_cosine(0.60), unit_vec_for_cosine(0.10)]);
        let t0 = Instant::now();
        assert!(matches!(
            mw.verify(&vec![2000i16; FULL], t0),
            VoiceAuthDecision::Accepted { .. }
        ));
        assert!(matches!(
            mw.verify(&vec![2000i16; FULL], t0 + Duration::from_secs(2)),
            VoiceAuthDecision::Rejected {
                reason: RejectReason::BelowThreshold,
                ..
            }
        ));
        assert!(matches!(
            mw.verify(&vec![2000i16; SHORT], t0 + Duration::from_secs(4)),
            VoiceAuthDecision::Rejected {
                reason: RejectReason::TooShortUnauthenticated,
                ..
            }
        ));
    }

    #[test]
    fn near_miss_never_accepts_the_near_miss_itself() {
        let mut mw = make_middleware(vec![unit_vec_for_cosine(0.60), unit_vec_for_cosine(0.25)]);
        let t0 = Instant::now();
        let _ = mw.verify(&vec![2000i16; FULL], t0);
        let d = mw.verify(&vec![2000i16; FULL], t0 + Duration::from_secs(1));
        assert!(!d.is_accepted(), "near-miss must still be rejected: {d:?}");
        assert_eq!(DEFAULT_VOICE_AUTH_THRESHOLD, 0.27);
    }
}
