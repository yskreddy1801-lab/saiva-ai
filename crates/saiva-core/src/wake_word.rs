//! Opt-in local wake-word gate.
//!
//! Two modes exist:
//! - **Phrase mode** (shipped): VoiceGate + local STT (`parakeet:v3`) transcribes
//!   short utterances and matches a configured wake phrase with normalized /
//!   fuzzy matching, cooldown, and re-arm. This uses more idle CPU than a
//!   dedicated keyword-spotting model.
//! - **KWS model mode** (seam only): a future dedicated ONNX keyword spotter
//!   (for example openWakeWord). No model weights are bundled.
//!
//! Wake-word listening stays **off** by default so out-of-the-box idle CPU
//! stays low.

use std::time::{Duration, Instant};

/// Default wake phrase when `voice.wake_word` is enabled without a custom phrase.
pub const DEFAULT_WAKE_PHRASE: &str = "hey saiva";
/// Minimum gap between two accepted wake events.
pub const DEFAULT_WAKE_COOLDOWN_MS: u64 = 1_500;

/// Result of feeding one local transcript into the wake gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeDecision {
    /// Phrase did not match; stay armed and keep listening.
    Ignore,
    /// Phrase matched and the gate fired. Command listening may start.
    Wake,
    /// Phrase matched but cooldown has not elapsed.
    Cooldown,
    /// Gate is disarmed (task running, paused, or cancelled).
    Disarmed,
}

/// Dedicated keyword-spotting model seam. Implementations must not require
/// bundled weights; a missing model reports `model_ready() == false`.
pub trait KeywordSpotter: Send {
    fn model_ready(&self) -> bool;
    /// Return a confidence in `0.0..=1.0` when the wake keyword is detected.
    fn detect(&mut self, pcm_16k: &[i16]) -> Option<f32>;
}

/// Placeholder used until a dedicated KWS ONNX model is installed by the user.
#[derive(Debug, Default)]
pub struct NoKwsModel;

impl KeywordSpotter for NoKwsModel {
    fn model_ready(&self) -> bool {
        false
    }

    fn detect(&mut self, _pcm_16k: &[i16]) -> Option<f32> {
        None
    }
}

/// Local VAD+STT wake-phrase gate with cooldown and cancel-safe arming.
#[derive(Debug, Clone)]
pub struct WakePhraseGate {
    phrase: String,
    cooldown: Duration,
    armed: bool,
    last_wake: Option<Instant>,
}

impl Default for WakePhraseGate {
    fn default() -> Self {
        Self::new(DEFAULT_WAKE_PHRASE, DEFAULT_WAKE_COOLDOWN_MS)
    }
}

impl WakePhraseGate {
    pub fn new(phrase: &str, cooldown_ms: u64) -> Self {
        let phrase = normalize_phrase(phrase);
        Self {
            phrase: if phrase.is_empty() {
                DEFAULT_WAKE_PHRASE.to_string()
            } else {
                phrase
            },
            cooldown: Duration::from_millis(cooldown_ms.max(250)),
            armed: true,
            last_wake: None,
        }
    }

    pub fn phrase(&self) -> &str {
        &self.phrase
    }

    pub fn armed(&self) -> bool {
        self.armed
    }

    pub fn arm(&mut self) {
        self.armed = true;
    }

    /// Disarm without treating it as a wake. Used on Stop / Pause / cancel.
    pub fn disarm(&mut self) {
        self.armed = false;
    }

    pub fn matches(&self, transcript: &str) -> bool {
        phrase_matches(transcript, &self.phrase)
    }

    pub fn consider(&mut self, transcript: &str, now: Instant) -> WakeDecision {
        if !self.armed {
            return WakeDecision::Disarmed;
        }
        if !self.matches(transcript) {
            return WakeDecision::Ignore;
        }
        if let Some(prev) = self.last_wake {
            if now.saturating_duration_since(prev) < self.cooldown {
                return WakeDecision::Cooldown;
            }
        }
        self.last_wake = Some(now);
        // Stay disarmed until the command turn finishes and the caller re-arms.
        self.armed = false;
        WakeDecision::Wake
    }
}

/// Lowercase, strip punctuation, and collapse whitespace so STT variants match.
pub fn normalize_phrase(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_space = true;
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_string()
}

/// True when `transcript` contains the wake phrase, allowing one-edit typos
/// on tokens of length >= 4 (for example "saiva" / "sai va" / "hey siva").
pub fn phrase_matches(transcript: &str, phrase: &str) -> bool {
    let hay = normalize_phrase(transcript);
    let needle = normalize_phrase(phrase);
    if hay.is_empty() || needle.is_empty() {
        return false;
    }
    if hay == needle || hay.contains(&needle) {
        return true;
    }
    let hay_compact = hay.replace(' ', "");
    let needle_compact = needle.replace(' ', "");
    if hay_compact.contains(&needle_compact) || fuzzy_token_eq(&hay_compact, &needle_compact) {
        return true;
    }
    let hay_tokens: Vec<&str> = hay.split_whitespace().collect();
    let needle_tokens: Vec<&str> = needle.split_whitespace().collect();
    if needle_tokens.is_empty() || hay_tokens.len() < needle_tokens.len() {
        return false;
    }
    hay_tokens.windows(needle_tokens.len()).any(|window| {
        window
            .iter()
            .zip(needle_tokens.iter())
            .all(|(a, b)| fuzzy_token_eq(a, b))
    })
}

fn fuzzy_token_eq(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if long.len() < 4 {
        return false;
    }
    levenshtein(short, long) <= 1
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Status payload for CLI / daemon so docs can distinguish the two modes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeWordStatus {
    pub enabled: bool,
    pub phrase_mode_supported: bool,
    pub kws_model_ready: bool,
    pub phrase: String,
    pub cpu_note: &'static str,
}

impl WakeWordStatus {
    pub fn from_config(enabled: bool, phrase: &str, kws_ready: bool) -> Self {
        Self {
            enabled,
            phrase_mode_supported: true,
            kws_model_ready: kws_ready,
            phrase: if phrase.trim().is_empty() {
                DEFAULT_WAKE_PHRASE.to_string()
            } else {
                phrase.trim().to_string()
            },
            cpu_note: "Local VAD+STT wake-phrase mode uses more idle CPU than a dedicated keyword-spotting model. Leave wake_word off unless you want always-on local listening.",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_strips_punct_and_case() {
        assert_eq!(normalize_phrase("Hey, SaiVa!"), "hey saiva");
        assert_eq!(normalize_phrase("  HEY   SAIVA  "), "hey saiva");
    }

    #[test]
    fn fuzzy_match_accepts_common_stt_variants() {
        assert!(phrase_matches("hey saiva", "hey saiva"));
        assert!(phrase_matches("Hey SaiVa, open notepad", "hey saiva"));
        assert!(phrase_matches("hey siva", "hey saiva"));
        assert!(phrase_matches("hey sai va", "hey saiva"));
        assert!(!phrase_matches("scroll down", "hey saiva"));
        assert!(!phrase_matches("hello there", "hey saiva"));
    }

    #[test]
    fn cooldown_and_rearm_and_cancel_disarm() {
        let mut gate = WakePhraseGate::new("hey saiva", 1_000);
        let t0 = Instant::now();
        assert_eq!(gate.consider("hey saiva", t0), WakeDecision::Wake);
        assert!(!gate.armed());
        assert_eq!(
            gate.consider("hey saiva", t0 + Duration::from_millis(100)),
            WakeDecision::Disarmed
        );
        gate.arm();
        assert_eq!(
            gate.consider("hey saiva", t0 + Duration::from_millis(200)),
            WakeDecision::Cooldown
        );
        gate.arm();
        assert_eq!(
            gate.consider("hey saiva", t0 + Duration::from_millis(1_200)),
            WakeDecision::Wake
        );
        gate.disarm();
        assert_eq!(
            gate.consider("hey saiva", Instant::now()),
            WakeDecision::Disarmed
        );
    }

    #[test]
    fn missing_kws_model_is_not_ready() {
        let mut kws = NoKwsModel;
        assert!(!kws.model_ready());
        assert!(kws.detect(&[0, 1, 2]).is_none());
        let status = WakeWordStatus::from_config(false, "hey saiva", false);
        assert!(status.phrase_mode_supported);
        assert!(!status.kws_model_ready);
        assert!(!status.enabled);
    }
}
