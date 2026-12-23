//! PCM helpers shared by WASAPI capture and VoiceGate tests.

/// Linear resample of mono PCM16 to `dst_hz`.
pub fn resample_mono_i16(input: &[i16], src_hz: u32, dst_hz: u32) -> Vec<i16> {
    if input.is_empty() || src_hz == 0 || dst_hz == 0 {
        return Vec::new();
    }
    if src_hz == dst_hz {
        return input.to_vec();
    }
    let out_len = ((input.len() as u64) * u64::from(dst_hz) / u64::from(src_hz)).max(1) as usize;
    let mut out = Vec::with_capacity(out_len);
    let ratio = src_hz as f64 / dst_hz as f64;
    for i in 0..out_len {
        let src = i as f64 * ratio;
        let idx = src.floor() as usize;
        let frac = (src - idx as f64) as f32;
        let a = input[idx.min(input.len() - 1)] as f32;
        let b = input[(idx + 1).min(input.len() - 1)] as f32;
        out.push((a + (b - a) * frac).round() as i16);
    }
    out
}

/// Mix interleaved PCM16 down to mono by averaging channels.
pub fn downmix_to_mono(interleaved: &[i16], channels: u16) -> Vec<i16> {
    let channels = channels.max(1) as usize;
    if channels == 1 {
        return interleaved.to_vec();
    }
    interleaved
        .chunks(channels)
        .map(|frame| {
            let sum: i32 = frame.iter().map(|s| i32::from(*s)).sum();
            (sum / frame.len() as i32) as i16
        })
        .collect()
}

/// Convert captured device audio into 16 kHz mono frames for VoiceGate.
pub fn to_voice_gate_pcm(interleaved: &[i16], channels: u16, src_hz: u32) -> Vec<i16> {
    let mono = downmix_to_mono(interleaved, channels);
    resample_mono_i16(&mono, src_hz, crate::SAMPLE_RATE_HZ)
}

/// Live-mic / PTT capture is capped so a stalled consumer cannot grow RAM
/// without bound. Oldest samples are dropped first.
pub const MAX_CAPTURE_SAMPLES: usize = 16_000 * 8;
/// Push-to-talk recordings keep at most 60 s of 16 kHz PCM.
pub const MAX_PTT_SAMPLES: usize = 16_000 * 60;

/// Append `extra` to `buf`, dropping the oldest samples when `max` is exceeded.
pub fn extend_bounded_pcm(buf: &mut Vec<i16>, extra: &[i16], max: usize) {
    if max == 0 {
        buf.clear();
        return;
    }
    if extra.len() >= max {
        buf.clear();
        buf.extend_from_slice(&extra[extra.len() - max..]);
        return;
    }
    let overflow = buf.len().saturating_add(extra.len()).saturating_sub(max);
    if overflow > 0 {
        buf.drain(..overflow.min(buf.len()));
    }
    buf.extend_from_slice(extra);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{tone, VoiceGate, VoiceGateEvent, ONSET_WINDOWS, WINDOW_SAMPLES};

    #[test]
    fn resample_48k_to_16k_thirds_the_length() {
        let input: Vec<i16> = (0..480).map(|i| (i % 50) as i16).collect();
        let out = resample_mono_i16(&input, 48_000, 16_000);
        assert_eq!(out.len(), 160);
    }

    #[test]
    fn stereo_downmix_and_resample_feeds_voice_gate() {
        let mono = tone(WINDOW_SAMPLES * (ONSET_WINDOWS + 4) * 3, 6_000);
        let mut stereo = Vec::new();
        for s in &mono {
            stereo.push(*s);
            stereo.push(*s);
        }
        let pcm = to_voice_gate_pcm(&stereo, 2, 48_000);
        let mut gate = VoiceGate::new();
        let events = gate.push(&pcm);
        assert!(events
            .iter()
            .any(|e| matches!(e, VoiceGateEvent::SpeechStarted)));
    }

    #[test]
    fn bounded_pcm_drops_oldest_samples_when_over_cap() {
        let mut buf = vec![1i16, 2, 3, 4];
        extend_bounded_pcm(&mut buf, &[5, 6, 7], 5);
        assert_eq!(buf, vec![3, 4, 5, 6, 7]);
        extend_bounded_pcm(&mut buf, &[8, 9, 10, 11, 12, 13], 4);
        assert_eq!(buf, vec![10, 11, 12, 13]);
        extend_bounded_pcm(&mut buf, &[1], 0);
        assert!(buf.is_empty());
        const {
            assert!(MAX_CAPTURE_SAMPLES == 16_000 * 8);
            assert!(MAX_PTT_SAMPLES == 16_000 * 60);
        }
    }
}
