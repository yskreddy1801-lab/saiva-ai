//! Adaptive pure-Rust VoiceGate VAD.
//!
//! 16 kHz PCM16, 80 ms pre-roll, adaptive noise floor, early speculative
//! transcription on a short pause, retraction if speech resumes, and
//! barge-in `SpeechStarted`.

use std::collections::VecDeque;

pub const SAMPLE_RATE_HZ: u32 = 16_000;
pub const WINDOW_SAMPLES: usize = 160; // 10 ms
pub const PREROLL_SAMPLES: usize = 6_400; // 400 ms (must exceed ONSET_WINDOWS so attack consonants are never clipped)
pub const ONSET_WINDOWS: usize = 10; // 100 ms voiced
pub const MAX_INTRA_WORD_GAP_WINDOWS: usize = 10; // 100 ms
pub const SPECULATIVE_PAUSE_WINDOWS: usize = 28; // 280 ms
pub const END_PAUSE_WINDOWS: usize = 70; // 700 ms
pub const TAIL_KEEP_WINDOWS: usize = 25; // 250 ms trailing silence kept after speech end
pub const FLOOR_MIN: f64 = 160.0;
pub const FLOOR_MAX: f64 = 512.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceGateEvent {
    SpeechStarted,
    Speculative { pcm: Vec<i16> },
    RetractSpeculative,
    Utterance { pcm: Vec<i16> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Speaking,
    Speculative,
}

/// Streaming VAD that never leaves the local process.
#[derive(Debug)]
pub struct VoiceGate {
    preroll: VecDeque<i16>,
    utterance: Vec<i16>,
    window: Vec<i16>,
    floor: f64,
    quiet_windows: u32,
    voiced_run: usize,
    gap_run: usize,
    pause_run: usize,
    phase: Phase,
    speculative_emitted: bool,
}

impl Default for VoiceGate {
    fn default() -> Self {
        Self::new()
    }
}

impl VoiceGate {
    pub fn new() -> Self {
        Self {
            preroll: VecDeque::with_capacity(PREROLL_SAMPLES),
            utterance: Vec::new(),
            window: Vec::with_capacity(WINDOW_SAMPLES),
            floor: FLOOR_MIN,
            quiet_windows: 0,
            voiced_run: 0,
            gap_run: 0,
            pause_run: 0,
            phase: Phase::Idle,
            speculative_emitted: false,
        }
    }

    pub fn noise_floor(&self) -> f64 {
        self.floor
    }

    pub fn push(&mut self, samples: &[i16]) -> Vec<VoiceGateEvent> {
        let mut events = Vec::new();
        for &s in samples {
            self.window.push(s);
            if self.window.len() == WINDOW_SAMPLES {
                let window = std::mem::take(&mut self.window);
                self.consume_window(&window, &mut events);
                self.window = Vec::with_capacity(WINDOW_SAMPLES);
            }
        }
        events
    }

    fn consume_window(&mut self, window: &[i16], events: &mut Vec<VoiceGateEvent>) {
        let rms = rms(window);
        let voiced = rms > self.threshold();
        self.push_preroll(window);

        match self.phase {
            Phase::Idle => {
                if voiced {
                    self.voiced_run += 1;
                    self.gap_run = 0;
                    if self.voiced_run >= ONSET_WINDOWS {
                        self.phase = Phase::Speaking;
                        self.utterance = self.preroll.iter().copied().collect();
                        self.pause_run = 0;
                        self.speculative_emitted = false;
                        events.push(VoiceGateEvent::SpeechStarted);
                    }
                } else {
                    if self.voiced_run > 0 {
                        self.gap_run += 1;
                        if self.gap_run > MAX_INTRA_WORD_GAP_WINDOWS {
                            self.voiced_run = 0;
                            self.gap_run = 0;
                        }
                    }
                    self.adapt_floor(rms);
                }
            }
            Phase::Speaking | Phase::Speculative => {
                self.utterance.extend_from_slice(window);
                if voiced {
                    if self.phase == Phase::Speculative {
                        events.push(VoiceGateEvent::RetractSpeculative);
                        self.phase = Phase::Speaking;
                        self.speculative_emitted = false;
                    }
                    self.pause_run = 0;
                } else {
                    self.pause_run += 1;
                    if !self.speculative_emitted && self.pause_run >= SPECULATIVE_PAUSE_WINDOWS {
                        self.phase = Phase::Speculative;
                        self.speculative_emitted = true;
                        events.push(VoiceGateEvent::Speculative {
                            pcm: self.utterance.clone(),
                        });
                    }
                    if self.pause_run >= END_PAUSE_WINDOWS {
                        let mut pcm = std::mem::take(&mut self.utterance);
                        let trim_samples =
                            END_PAUSE_WINDOWS.saturating_sub(TAIL_KEEP_WINDOWS) * WINDOW_SAMPLES;
                        if pcm.len() > trim_samples + WINDOW_SAMPLES {
                            pcm.truncate(pcm.len() - trim_samples);
                        }
                        events.push(VoiceGateEvent::Utterance { pcm });
                        self.phase = Phase::Idle;
                        self.voiced_run = 0;
                        self.gap_run = 0;
                        self.pause_run = 0;
                        self.speculative_emitted = false;
                    }
                }
            }
        }
    }

    fn threshold(&self) -> f64 {
        (self.floor * 2.4).max(self.floor + 80.0)
    }

    fn adapt_floor(&mut self, rms: f64) {
        self.quiet_windows = self.quiet_windows.saturating_add(1);
        let alpha = if self.quiet_windows < 20 { 0.2 } else { 0.05 };
        let next = self.floor * (1.0 - alpha) + rms * alpha;
        self.floor = next.clamp(FLOOR_MIN, FLOOR_MAX);
    }

    fn push_preroll(&mut self, window: &[i16]) {
        for &s in window {
            if self.preroll.len() == PREROLL_SAMPLES {
                self.preroll.pop_front();
            }
            self.preroll.push_back(s);
        }
    }
}

fn rms(window: &[i16]) -> f64 {
    if window.is_empty() {
        return 0.0;
    }
    let sum: f64 = window.iter().map(|s| f64::from(*s) * f64::from(*s)).sum();
    (sum / window.len() as f64).sqrt()
}

/// Wake-word mode forces local-only STT. Cloud adapters must refuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoicePolicy {
    pub wake_word: bool,
    pub local_only: bool,
}

impl VoicePolicy {
    pub fn new(wake_word: bool, local_only: bool) -> Self {
        Self {
            wake_word,
            local_only: local_only || wake_word,
        }
    }

    pub fn allows_cloud_stt(self) -> bool {
        !self.local_only
    }
}

pub fn tone(samples: usize, amplitude: i16) -> Vec<i16> {
    (0..samples)
        .map(|i| {
            let t = i as f32 / SAMPLE_RATE_HZ as f32;
            ((t * 440.0 * std::f32::consts::TAU).sin() * amplitude as f32) as i16
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn silence(samples: usize) -> Vec<i16> {
        vec![0; samples]
    }

    #[test]
    fn onset_emits_speech_started_with_preroll() {
        let mut gate = VoiceGate::new();
        let mut events = gate.push(&silence(PREROLL_SAMPLES));
        events.extend(gate.push(&tone(WINDOW_SAMPLES * (ONSET_WINDOWS + 1), 4_000)));
        assert!(events
            .iter()
            .any(|e| matches!(e, VoiceGateEvent::SpeechStarted)));
    }

    #[test]
    fn short_pause_emits_speculative_then_retracts_if_speech_resumes() {
        let mut gate = VoiceGate::new();
        gate.push(&tone(WINDOW_SAMPLES * (ONSET_WINDOWS + 2), 4_000));
        let spec = gate.push(&silence(WINDOW_SAMPLES * SPECULATIVE_PAUSE_WINDOWS));
        assert!(spec
            .iter()
            .any(|e| matches!(e, VoiceGateEvent::Speculative { .. })));
        let resume = gate.push(&tone(WINDOW_SAMPLES * 4, 4_000));
        assert!(resume
            .iter()
            .any(|e| matches!(e, VoiceGateEvent::RetractSpeculative)));
    }

    #[test]
    fn long_pause_completes_utterance() {
        let mut gate = VoiceGate::new();
        gate.push(&tone(WINDOW_SAMPLES * (ONSET_WINDOWS + 2), 4_000));
        let end = gate.push(&silence(WINDOW_SAMPLES * END_PAUSE_WINDOWS));
        assert!(end
            .iter()
            .any(|e| matches!(e, VoiceGateEvent::Utterance { pcm } if !pcm.is_empty())));
    }

    #[test]
    fn preroll_preserves_leading_unvoiced_attack_before_onset() {
        let mut gate = VoiceGate::new();
        // 200 ms of quiet unvoiced consonant attack (below threshold) with distinct marker
        let mut lead = vec![123i16; WINDOW_SAMPLES * 20];
        lead.extend(tone(WINDOW_SAMPLES * (ONSET_WINDOWS + 5), 5_000));
        lead.extend(silence(WINDOW_SAMPLES * END_PAUSE_WINDOWS));
        let events = gate.push(&lead);
        let utt = events
            .into_iter()
            .find_map(|e| match e {
                VoiceGateEvent::Utterance { pcm } => Some(pcm),
                _ => None,
            })
            .expect("expected Utterance");
        assert!(
            utt.iter().take(WINDOW_SAMPLES * 25).any(|&s| s == 123),
            "400ms preroll must preserve leading unvoiced consonant samples before onset"
        );
    }

    #[test]
    fn wake_word_forces_local_only() {
        let policy = VoicePolicy::new(true, false);
        assert!(policy.local_only);
        assert!(!policy.allows_cloud_stt());
        assert!(VoicePolicy::new(false, false).allows_cloud_stt());
    }
}
