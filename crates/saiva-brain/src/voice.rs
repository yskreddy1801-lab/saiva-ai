use saiva_core::{DesktopBackends, Session, VoiceGate, VoiceGateEvent, VoicePolicy};

use crate::config::VoiceConfig;
use crate::error::BrainError;
use crate::stt::{stt_from_config, FixtureAsr, SttBackend};

/// Result of pushing PCM through VoiceGate. Utterance PCM is transcribed by
/// the caller so loopback / optional cloud STT can stay async.
#[derive(Debug, Default)]
pub struct VoicePush {
    pub events: Vec<VoiceGateEvent>,
    pub utterance: Option<Vec<i16>>,
    pub speculative: Option<String>,
}

/// Voice-first turn helper: VoiceGate events drive Listening / barge-in,
/// speculative STT, retraction, and interruption-aware TTS.
pub struct VoicePipeline {
    pub gate: VoiceGate,
    pub policy: VoicePolicy,
    pub stt: SttBackend,
    pub speculative: Option<String>,
}

impl VoicePipeline {
    pub fn free_default() -> Self {
        Self {
            gate: VoiceGate::new(),
            policy: VoicePolicy::new(false, true),
            stt: SttBackend::Local(Box::new(FixtureAsr {
                transcript: String::new(),
            })),
            speculative: None,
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
        })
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
                    session.barge_in();
                    backends.hud.show_pill(session.hud_pill())?;
                    backends.audio.interrupt_playback()?;
                    backends.speech.interrupt()?;
                }
                VoiceGateEvent::Speculative { pcm } => {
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
        self.stt.transcribe_pcm(pcm, self.policy).await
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

    #[tokio::test]
    async fn free_default_transcribes_locally() {
        let mut pipe = VoicePipeline::free_default();
        let text = pipe.transcribe_utterance(&[1, 2, 3, 4]).await.unwrap();
        assert_eq!(text, "scroll down");
    }
}
