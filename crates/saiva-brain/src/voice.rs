use std::time::Instant;

use saiva_core::{ActiveSpeaker, DesktopBackends, Session, VoiceGate, VoiceGateEvent, VoicePolicy};

use crate::config::VoiceConfig;
use crate::error::BrainError;
use crate::stt::{stt_from_config, FixtureAsr, SttBackend};
use crate::voice_auth::{VerifiedVia, VoiceAuthDecision, VoiceAuthMiddleware, VoiceAuthStatus};

/// Result of pushing PCM through VoiceGate. Utterance PCM is transcribed by
/// the caller so loopback / optional cloud STT can stay async.
#[derive(Debug, Default)]
pub struct VoicePush {
    pub events: Vec<VoiceGateEvent>,
    pub utterance: Option<Vec<i16>>,
    pub speculative: Option<String>,
}

/// Result of authorizing an utterance through VoiceAuthMiddleware (when enabled)
/// before invoking STT.
#[derive(Debug, Clone)]
pub enum AuthorizedTranscript {
    Authorized {
        text: String,
        speaker: Option<ActiveSpeaker>,
        similarity: Option<f32>,
        via: Option<VerifiedVia>,
        duration_ms: u64,
    },
    Rejected(VoiceAuthDecision),
}

/// Voice-first turn helper: VoiceGate events drive Listening / barge-in,
/// optional local Voice Authorization, speculative STT, retraction, and
/// interruption-aware TTS.
pub struct VoicePipeline {
    pub gate: VoiceGate,
    pub policy: VoicePolicy,
    pub stt: SttBackend,
    pub speculative: Option<String>,
    pub voice_auth: Option<VoiceAuthMiddleware>,
    pub cancel: saiva_core::WorkCancel,
}

impl VoicePipeline {
    pub fn free_default() -> Self {
        Self {
            gate: VoiceGate::new(),
            policy: VoicePolicy::new(false, true),
            stt: SttBackend::Local(Box::new(FixtureAsr {
                // Explicit fixture/demo path used by tests and SAIVA_STT=fixture.
                transcript: "scroll down".into(),
            })),
            speculative: None,
            voice_auth: None,
            cancel: saiva_core::WorkCancel::new(),
        }
    }

    pub fn from_config(
        voice: &VoiceConfig,
        model_dir: &std::path::Path,
    ) -> Result<Self, BrainError> {
        Ok(Self {
            gate: VoiceGate::new(),
            policy: VoicePolicy::new(voice.wake_word, voice.local_only),
            stt: stt_from_config(voice, model_dir)?,
            speculative: None,
            voice_auth: None,
            cancel: saiva_core::WorkCancel::new(),
        })
    }

    pub fn set_voice_auth(&mut self, auth: Option<VoiceAuthMiddleware>) {
        self.voice_auth = auth;
    }

    pub fn voice_auth_status(&self, fallback_enrolled: usize) -> VoiceAuthStatus {
        match &self.voice_auth {
            Some(auth) => auth.status(),
            None => VoiceAuthStatus::disabled(fallback_enrolled),
        }
    }

    pub fn push_pcm(
        &mut self,
        samples: &[i16],
        session: &mut Session,
        backends: &mut DesktopBackends,
    ) -> Result<VoicePush, BrainError> {
        let events = self.gate.push(samples);
        let mut utterance = None;
        for event in &events {
            match event {
                VoiceGateEvent::SpeechStarted => {
                    let was_acting = session.state == saiva_core::SessionState::Acting;
                    session.barge_in();
                    if was_acting {
                        let _ = backends.input.release_held();
                        let _ = backends.hud.clear_guide();
                        let _ = backends.hud.clear_target_cue();
                    }
                    backends.hud.show_pill(session.hud_pill())?;
                    backends.audio.interrupt_playback()?;
                    backends.speech.interrupt()?;
                }
                VoiceGateEvent::Speculative { pcm } => {
                    // When voice authorization is enabled, never send unverified
                    // speculative speech to STT.
                    if self.voice_auth.is_some() {
                        continue;
                    }
                    self.stt.ensure_allowed(self.policy)?;
                    match &mut self.stt {
                        SttBackend::Local(asr) => {
                            if let Ok(text) = asr.transcribe(pcm) {
                                self.speculative = Some(text);
                            }
                        }
                        SttBackend::LocalThenLoopback { local, .. } => {
                            if let Ok(text) = local.transcribe(pcm) {
                                self.speculative = Some(text);
                            }
                        }
                        _ => {}
                    }
                }
                VoiceGateEvent::RetractSpeculative => {
                    self.speculative = None;
                }
                VoiceGateEvent::Utterance { pcm } => {
                    utterance = Some(pcm.clone());
                    self.speculative = None;
                    session.think();
                    backends.hud.show_pill(session.hud_pill())?;
                }
            }
        }
        Ok(VoicePush {
            events,
            utterance,
            speculative: self.speculative.clone(),
        })
    }

    pub async fn transcribe_utterance(&mut self, pcm: &[i16]) -> Result<String, BrainError> {
        self.stt
            .transcribe_pcm(pcm, self.policy, &self.cancel)
            .await
    }

    /// Gate `pcm` through `VoiceAuthMiddleware` (if enabled) BEFORE calling STT.
    /// Rejected audio never reaches `self.stt`.
    pub async fn transcribe_authorized_utterance(
        &mut self,
        pcm: &[i16],
    ) -> Result<AuthorizedTranscript, BrainError> {
        self.transcribe_authorized_utterance_at(pcm, Instant::now())
            .await
    }

    pub async fn transcribe_authorized_utterance_at(
        &mut self,
        pcm: &[i16],
        now: Instant,
    ) -> Result<AuthorizedTranscript, BrainError> {
        let duration_ms = (pcm.len() as u64 * 1000) / saiva_core::SAMPLE_RATE_HZ as u64;
        if let Some(auth) = self.voice_auth.as_mut() {
            match auth.verify(pcm, now) {
                VoiceAuthDecision::Accepted {
                    speaker,
                    similarity,
                    via,
                    duration_ms,
                } => {
                    let text = self
                        .stt
                        .transcribe_pcm(pcm, self.policy, &self.cancel)
                        .await?;
                    Ok(AuthorizedTranscript::Authorized {
                        text,
                        speaker: Some(speaker),
                        similarity: Some(similarity),
                        via: Some(via),
                        duration_ms,
                    })
                }
                rejected @ VoiceAuthDecision::Rejected { .. } => {
                    Ok(AuthorizedTranscript::Rejected(rejected))
                }
            }
        } else {
            let text = self
                .stt
                .transcribe_pcm(pcm, self.policy, &self.cancel)
                .await?;
            Ok(AuthorizedTranscript::Authorized {
                text,
                speaker: None,
                similarity: None,
                via: None,
                duration_ms,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use saiva_core::{tone, ExecutionMode, FakeDesktop, HudPill, ONSET_WINDOWS, WINDOW_SAMPLES};

    #[test]
    fn barge_in_interrupts_playback_and_sets_listening() {
        let fake = FakeDesktop::default();
        let mut backends = fake.into_backends();
        backends.audio.play_pcm16(&[0, 1, 2]).unwrap();
        backends.speech.speak("hello").unwrap();
        let mut session = Session::new(ExecutionMode::Drive);
        session.think();
        let mut pipe = VoicePipeline::free_default();
        let pcm = tone(WINDOW_SAMPLES * (ONSET_WINDOWS + 2), 5_000);
        pipe.push_pcm(&pcm, &mut session, &mut backends).unwrap();
        assert_eq!(session.hud_pill(), HudPill::Listening);
        assert!(!backends.speech.is_speaking());
    }

    #[test]
    fn barge_in_while_acting_pauses_session_and_interrupts_playback() {
        let fake = FakeDesktop::default();
        let mut backends = fake.into_backends();
        backends.speech.speak("working").unwrap();
        let mut session = Session::new(ExecutionMode::Drive);
        session.state = saiva_core::SessionState::Acting;
        let mut pipe = VoicePipeline::free_default();
        let pcm = tone(WINDOW_SAMPLES * (ONSET_WINDOWS + 2), 5_000);
        pipe.push_pcm(&pcm, &mut session, &mut backends).unwrap();
        assert_eq!(session.state, saiva_core::SessionState::Paused);
        assert!(!backends.speech.is_speaking());
    }

    #[tokio::test]
    async fn free_default_transcribes_locally() {
        let mut pipe = VoicePipeline::free_default();
        let text = pipe.transcribe_utterance(&[1, 2, 3, 4]).await.unwrap();
        assert_eq!(text, "scroll down");
    }
}
