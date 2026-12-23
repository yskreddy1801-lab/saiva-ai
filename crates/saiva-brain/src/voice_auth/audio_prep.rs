//! Speech-activity analysis and silence trimming for speaker embeddings.
//!
//! Voice-gate utterances carry pre-roll and trailing silence, and push-to-talk
//! clips can contain long silent stretches. Silence and steady background hiss
//! shift the cepstral-mean-normalized fbank and dilute the speaker embedding,
//! which lowers same-speaker cosine scores. These helpers measure how much
//! usable speech a clip contains and trim leading/trailing non-speech.

/// Analysis window: 20 ms at 16 kHz.
const WIN: usize = 320;
/// Context kept around the detected speech span (100 ms).
const MARGIN_WINS: usize = 5;
/// Frames more than this far below the loud reference are treated as non-speech.
const REL_DROP_DB: f64 = 35.0;
/// Absolute floor: frames quieter than this are never speech (-54 dBFS).
const ABS_FLOOR_DB: f64 = -54.0;

/// Summary of speech activity inside a 16 kHz PCM16 clip.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpeechActivity {
    /// Total clip duration in milliseconds.
    pub duration_ms: u64,
    /// Duration of frames classified as speech, in milliseconds.
    pub active_ms: u64,
    /// Duration of active frames that are periodic (voiced), in milliseconds.
    pub voiced_ms: u64,
    /// Loud reference level (90th percentile frame RMS) in dBFS.
    pub speech_dbfs: f64,
    /// Quiet reference level (10th percentile frame RMS) in dBFS.
    pub noise_dbfs: f64,
    first_active: Option<usize>,
    last_active: Option<usize>,
}

impl SpeechActivity {
    /// True when the clip contains enough speech to enroll a voiceprint.
    pub fn usable_for_enrollment(&self) -> bool {
        self.active_ms >= 700 && self.voiced_ms >= 300 && self.speech_dbfs >= -45.0
    }
}

fn dbfs(rms: f64) -> f64 {
    if rms > 0.0 {
        20.0 * (rms / 32768.0).log10()
    } else {
        -120.0
    }
}

fn frame_rms(frame: &[i16]) -> f64 {
    if frame.is_empty() {
        return 0.0;
    }
    let sum: f64 = frame.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    (sum / frame.len() as f64).sqrt()
}

/// Normalized autocorrelation voicing strength in the 70-400 Hz pitch range.
fn voicing(frame: &[i16]) -> f64 {
    if frame.len() < 64 {
        return 0.0;
    }
    let mean = frame.iter().map(|&s| f64::from(s)).sum::<f64>() / frame.len() as f64;
    let x: Vec<f64> = frame.iter().map(|&s| f64::from(s) - mean).collect();
    let r0: f64 = x.iter().map(|v| v * v).sum();
    if r0 <= 1e-6 {
        return 0.0;
    }
    let min_lag = 40usize; // 400 Hz
    let max_lag = 228usize.min(x.len() - 1); // 70 Hz
    let mut best = 0.0f64;
    for lag in min_lag..=max_lag {
        let mut acc = 0.0;
        for i in lag..x.len() {
            acc += x[i] * x[i - lag];
        }
        best = best.max(acc / r0);
    }
    best
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return -120.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// Classify 20 ms frames as speech / voiced speech.
fn classify(pcm: &[i16]) -> (Vec<bool>, Vec<bool>, f64, f64) {
    let frames: Vec<&[i16]> = pcm.chunks(WIN).filter(|c| c.len() >= WIN / 2).collect();
    let levels: Vec<f64> = frames.iter().map(|f| dbfs(frame_rms(f))).collect();
    let mut sorted = levels.clone();
    sorted.sort_by(f64::total_cmp);
    let speech = percentile(&sorted, 0.90);
    let noise = percentile(&sorted, 0.10);
    let mut thr = (speech - REL_DROP_DB).max(ABS_FLOOR_DB);
    // Loud stationary background: also require frames to stand above the floor.
    if speech - noise < REL_DROP_DB {
        thr = thr.max(noise + 6.0).min(speech - 3.0);
    }
    let active: Vec<bool> = levels
        .iter()
        .map(|&l| l >= thr && l > ABS_FLOOR_DB)
        .collect();
    let voiced: Vec<bool> = frames
        .iter()
        .zip(active.iter())
        .map(|(f, &a)| a && voicing(f) >= 0.45)
        .collect();
    (active, voiced, speech, noise)
}

/// Measure speech activity in a 16 kHz PCM16 clip.
pub fn speech_activity(pcm: &[i16]) -> SpeechActivity {
    let (active, voiced, speech_dbfs, noise_dbfs) = classify(pcm);
    let first_active = active.iter().position(|&a| a);
    let last_active = active.iter().rposition(|&a| a);
    SpeechActivity {
        duration_ms: pcm.len() as u64 * 1000 / 16_000,
        active_ms: active.iter().filter(|&&a| a).count() as u64 * 20,
        voiced_ms: voiced.iter().filter(|&&v| v).count() as u64 * 20,
        speech_dbfs,
        noise_dbfs,
        first_active,
        last_active,
    }
}

/// Subtract the clip mean so a DC bias cannot shift fbank / embedding scores.
/// Constant / near-silent clips are left unchanged so a DC-only buffer is not
/// wiped to zeros.
pub fn remove_dc(pcm: &[i16]) -> Vec<i16> {
    if pcm.is_empty() {
        return Vec::new();
    }
    let mean = pcm.iter().map(|&s| i32::from(s)).sum::<i32>() / pcm.len() as i32;
    let cleaned: Vec<i16> = pcm
        .iter()
        .map(|&s| (i32::from(s) - mean).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16)
        .collect();
    let rms = {
        let sum: f64 = cleaned.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
        (sum / cleaned.len() as f64).sqrt()
    };
    if rms < 30.0 {
        pcm.to_vec()
    } else {
        cleaned
    }
}

/// Keep voiced 20 ms frames (plus one neighbour of context). Unvoiced /
/// silence frames dilute WeSpeaker-style pooling on long 5–9 s utterances.
/// Falls back to the original clip when too little voiced audio remains.
pub fn extract_voiced_pcm(pcm: &[i16]) -> Vec<i16> {
    let (_active, voiced, _, _) = classify(pcm);
    if voiced.iter().all(|&v| !v) {
        return pcm.to_vec();
    }
    let mut keep = vec![false; voiced.len()];
    for (i, &v) in voiced.iter().enumerate() {
        if v {
            keep[i] = true;
            if i > 0 {
                keep[i - 1] = true;
            }
            if i + 1 < keep.len() {
                keep[i + 1] = true;
            }
        }
    }
    let mut out = Vec::new();
    for (i, frame) in pcm.chunks(WIN).enumerate() {
        if keep.get(i).copied().unwrap_or(false) {
            out.extend_from_slice(frame);
        }
    }
    if out.len() < 16_000 * 300 / 1000 {
        pcm.to_vec()
    } else {
        out
    }
}

/// Shared enrollment / verification prep: DC removal, silence trim, voiced keep.
pub fn prepare_speaker_pcm(pcm: &[i16]) -> Vec<i16> {
    let dc = remove_dc(pcm);
    let trimmed = trim_silence(&dc);
    extract_voiced_pcm(&trimmed)
}

/// Sliding windows over prepared PCM. Short clips stay a single window.
pub const EMBED_WINDOW_SAMPLES: usize = 16_000 * 2500 / 1000;
pub const EMBED_HOP_SAMPLES: usize = 16_000 * 1250 / 1000;
pub const EMBED_WINDOW_TRIGGER_SAMPLES: usize = 16_000 * 3500 / 1000;

pub fn speaker_embed_windows(pcm: &[i16]) -> Vec<&[i16]> {
    if pcm.len() <= EMBED_WINDOW_TRIGGER_SAMPLES {
        return vec![pcm];
    }
    let mut windows = Vec::new();
    let mut start = 0usize;
    while start < pcm.len() {
        let end = (start + EMBED_WINDOW_SAMPLES).min(pcm.len());
        if end - start >= 16_000 * 700 / 1000 {
            windows.push(&pcm[start..end]);
        }
        if end == pcm.len() {
            break;
        }
        start += EMBED_HOP_SAMPLES;
    }
    if windows.is_empty() {
        windows.push(pcm);
    }
    windows
}

/// Trim leading and trailing non-speech, keeping 100 ms of context on each side.
/// Internal pauses are preserved. Returns the original clip when no speech is
/// detected or when trimming would leave less than 300 ms.
pub fn trim_silence(pcm: &[i16]) -> Vec<i16> {
    let act = speech_activity(pcm);
    let (Some(first), Some(last)) = (act.first_active, act.last_active) else {
        return pcm.to_vec();
    };
    let start = first.saturating_sub(MARGIN_WINS) * WIN;
    let end = ((last + 1 + MARGIN_WINS) * WIN).min(pcm.len());
    if start >= end || end - start < 16_000 * 300 / 1000 {
        return pcm.to_vec();
    }
    pcm[start..end].to_vec()
}

/// Minimum cosine similarity between an enrollment sample and at least one
/// other enrollment sample of the same speaker.
/// Only true outliers (noise bursts, non-speech, another voice) fall below
/// this. The same speaker recorded in another language (for example English
/// and Telugu enrollment phrases) can have pairwise cosine around 0.35-0.55,
/// so those samples must be kept.
pub const ENROLL_CONSISTENCY_MIN: f32 = 0.25;

/// Indices of enrollment samples that are consistent with the others.
///
/// A sample is an outlier when its similarity to every other sample is below
/// the consistency minimum (for example a noise burst or another voice captured
/// during enrollment). With fewer than two samples, all indices are kept.
pub fn consistent_enrollment_indices(embeddings: &[Vec<f32>]) -> Vec<usize> {
    if embeddings.len() < 2 {
        return (0..embeddings.len()).collect();
    }
    (0..embeddings.len())
        .filter(|&i| {
            (0..embeddings.len()).any(|j| {
                j != i
                    && crate::voice_auth::cosine_similarity(&embeddings[i], &embeddings[j])
                        >= ENROLL_CONSISTENCY_MIN
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(ms: u64, f0: f32, amp: f32) -> Vec<i16> {
        let n = (16_000 * ms / 1000) as usize;
        (0..n)
            .map(|i| {
                let t = i as f32 / 16_000.0;
                let s = 0.6 * (2.0 * std::f32::consts::PI * f0 * t).sin()
                    + 0.3 * (2.0 * std::f32::consts::PI * 2.0 * f0 * t).sin()
                    + 0.1 * (2.0 * std::f32::consts::PI * 3.0 * f0 * t).sin();
                (s * amp) as i16
            })
            .collect()
    }

    fn noise(ms: u64, amp: i16, seed: u32) -> Vec<i16> {
        let n = (16_000 * ms / 1000) as usize;
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (((s >> 16) as i32 % (2 * i32::from(amp) + 1)) - i32::from(amp)) as i16
            })
            .collect()
    }

    #[test]
    fn trim_removes_leading_and_trailing_silence_but_keeps_speech() {
        let mut clip = vec![0i16; 16_000];
        clip.extend(tone(1500, 130.0, 6000.0));
        clip.extend(vec![0i16; 16_000]);
        let trimmed = trim_silence(&clip);
        let ms = trimmed.len() * 1000 / 16_000;
        assert!((1500..=1800).contains(&ms), "trimmed ms {ms}");
    }

    #[test]
    fn silence_and_hiss_are_rejected_for_enrollment() {
        let silence = noise(2000, 20, 7);
        assert!(!speech_activity(&silence).usable_for_enrollment());
        let hiss = noise(2000, 1500, 11);
        let act = speech_activity(&hiss);
        assert!(!act.usable_for_enrollment(), "{act:?}");
        let mut speech = vec![0i16; 4800];
        speech.extend(tone(1600, 125.0, 7000.0));
        speech.extend(vec![0i16; 4000]);
        let act = speech_activity(&speech);
        assert!(act.usable_for_enrollment(), "{act:?}");
    }

    #[test]
    fn outlier_enrollment_sample_is_dropped() {
        let a = vec![1.0f32, 0.0, 0.0];
        let b = vec![0.95f32, 0.1, 0.0];
        let outlier = vec![0.0f32, 0.0, 1.0];
        let keep = consistent_enrollment_indices(&[outlier, a, b]);
        assert_eq!(keep, vec![1, 2]);
        let keep_all = consistent_enrollment_indices(&[vec![1.0, 0.0], vec![0.9, 0.1]]);
        assert_eq!(keep_all, vec![0, 1]);
    }

    /// Unit vector whose cosine with [1, 0, 0] is c.
    fn at_cos(c: f32) -> Vec<f32> {
        vec![c, (1.0 - c * c).sqrt(), 0.0]
    }

    #[test]
    fn mixed_language_same_speaker_samples_are_kept() {
        // English enrollment phrases agree strongly; a Telugu phrase from the
        // same speaker may only reach ~0.35-0.55 against the English ones.
        let en_a = vec![1.0f32, 0.0, 0.0];
        let en_b = at_cos(0.63);
        let te_a = at_cos(0.36);
        let te_b = at_cos(0.45);
        let keep = consistent_enrollment_indices(&[en_a.clone(), en_b, te_a, te_b]);
        assert_eq!(keep, vec![0, 1, 2, 3]);
        // Two samples, one English and one Telugu, at 0.35: neither is dropped.
        let keep_two = consistent_enrollment_indices(&[en_a, at_cos(0.35)]);
        assert_eq!(keep_two, vec![0, 1]);
    }

    #[test]
    fn noise_sample_below_quarter_similarity_is_still_dropped() {
        let a = vec![1.0f32, 0.0, 0.0];
        let b = at_cos(0.63);
        // Orthogonal to both speech samples (cosine 0), like enrollment sample 0 (~0.05).
        let noise = vec![0.0f32, 0.0, 1.0];
        let keep = consistent_enrollment_indices(&[noise, a, b]);
        assert_eq!(keep, vec![1, 2]);
        const {
            assert!(ENROLL_CONSISTENCY_MIN <= 0.25);
        }
    }

    #[test]
    fn dc_bias_is_removed_without_changing_length() {
        let mut clip = tone(800, 140.0, 5000.0);
        for s in &mut clip {
            *s = s.saturating_add(1200);
        }
        let cleaned = remove_dc(&clip);
        assert_eq!(cleaned.len(), clip.len());
        let mean = cleaned.iter().map(|&s| i32::from(s)).sum::<i32>() / cleaned.len() as i32;
        assert!(mean.abs() <= 1, "residual DC {mean}");
    }

    #[test]
    fn voiced_extract_drops_internal_silence_and_keeps_speech() {
        let mut clip = tone(900, 130.0, 7000.0);
        clip.extend(vec![0i16; 16_000]);
        clip.extend(tone(900, 130.0, 7000.0));
        let voiced = extract_voiced_pcm(&clip);
        assert!(voiced.len() < clip.len());
        assert!(voiced.len() >= 16_000);
        let prepared = prepare_speaker_pcm(&clip);
        assert!(prepared.len() <= clip.len());
    }

    #[test]
    fn long_utterances_are_split_into_overlapping_windows() {
        let pcm = tone(8000, 125.0, 6000.0);
        let windows = speaker_embed_windows(&pcm);
        assert!(
            windows.len() >= 3,
            "expected several windows, got {}",
            windows.len()
        );
        assert!(windows.iter().all(|w| w.len() <= EMBED_WINDOW_SAMPLES));
        let short_pcm = tone(1500, 125.0, 6000.0);
        let short = speaker_embed_windows(&short_pcm);
        assert_eq!(short.len(), 1);
    }
}
