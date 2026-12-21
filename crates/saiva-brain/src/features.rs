//! Log-mel frontends for Whisper and NeMo/Canary. Pure Rust, no Python.

const SAMPLE_RATE: f32 = 16_000.0;

/// Whisper log-mel spectrogram shaped `[n_mels, 3000]`.
pub fn whisper_log_mel(pcm16: &[i16], n_mels: usize) -> Vec<f32> {
    let mut audio: Vec<f32> = pcm16.iter().map(|s| *s as f32 / 32768.0).collect();
    const N_SAMPLES: usize = 480_000;
    const N_FRAMES: usize = 3_000;
    if audio.len() > N_SAMPLES {
        audio.truncate(N_SAMPLES);
    } else {
        audio.resize(N_SAMPLES, 0.0);
    }
    let spec = log_mel(
        &audio,
        MelConfig {
            n_fft: 400,
            hop: 160,
            win: 400,
            n_mels,
            preemphasis: None,
            slaney: true,
        },
    );
    let mut out = vec![0.0f32; n_mels * N_FRAMES];
    let frames = spec.first().map(|row| row.len()).unwrap_or(0).min(N_FRAMES);
    let mut max_log = f32::NEG_INFINITY;
    for row in spec.iter().take(n_mels) {
        for value in row.iter().take(frames) {
            max_log = max_log.max(*value);
        }
    }
    let floor = max_log - 8.0;
    for (mel, row) in spec.iter().take(n_mels).enumerate() {
        for t in 0..N_FRAMES {
            let v = if t < frames {
                row[t]
            } else {
                row.last().copied().unwrap_or(-10.0)
            };
            let clamped = v.max(floor);
            out[mel * N_FRAMES + t] = (clamped + 4.0) / 4.0;
        }
    }
    out
}

/// NeMo-style 128-bin log-mel used by Canary. Returns `[128, frames]` and frame count.
pub fn nemo_log_mel(pcm16: &[i16]) -> (Vec<f32>, usize) {
    let audio: Vec<f32> = pcm16.iter().map(|s| *s as f32 / 32768.0).collect();
    let spec = log_mel(
        &audio,
        MelConfig {
            n_fft: 512,
            hop: 160,
            win: 400,
            n_mels: 128,
            preemphasis: Some(0.97),
            slaney: false,
        },
    );
    let frames = spec.first().map(|r| r.len()).unwrap_or(0);
    let mut out = vec![0.0f32; 128 * frames.max(1)];
    for mel in 0..128 {
        let row = spec.get(mel).cloned().unwrap_or_default();
        let mean = if row.is_empty() {
            0.0
        } else {
            row.iter().sum::<f32>() / row.len() as f32
        };
        let var = if row.len() < 2 {
            1.0
        } else {
            row.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / (row.len() as f32 - 1.0)
        };
        let std = var.sqrt().max(1e-5);
        for (t, v) in row.iter().enumerate() {
            out[mel * frames + t] = (v - mean) / std;
        }
    }
    (out, frames.max(1))
}

struct MelConfig {
    n_fft: usize,
    hop: usize,
    win: usize,
    n_mels: usize,
    preemphasis: Option<f32>,
    slaney: bool,
}

fn log_mel(audio: &[f32], cfg: MelConfig) -> Vec<Vec<f32>> {
    let mut wave = audio.to_vec();
    if let Some(pre) = cfg.preemphasis {
        for i in (1..wave.len()).rev() {
            wave[i] -= pre * wave[i - 1];
        }
    }
    let window = hann(cfg.win);
    let n_frames = if wave.len() < cfg.win {
        1
    } else {
        1 + (wave.len() - cfg.win) / cfg.hop
    };
    let n_bins = cfg.n_fft / 2 + 1;
    let filters = mel_filterbank(cfg.n_mels, cfg.n_fft, cfg.slaney);
    let mut spec = vec![vec![0.0f32; n_frames]; cfg.n_mels];
    let mut frame = vec![0.0f32; cfg.n_fft];
    for t in 0..n_frames {
        frame.fill(0.0);
        let start = t * cfg.hop;
        for i in 0..cfg.win {
            let sample = wave.get(start + i).copied().unwrap_or(0.0);
            frame[i] = sample * window[i];
        }
        let power = rfft_power(&frame);
        for (mel, row) in spec.iter_mut().enumerate() {
            let mut sum = 0.0f32;
            for (weight, energy) in filters[mel].iter().zip(power.iter()).take(n_bins) {
                sum += weight * energy;
            }
            row[t] = (sum.max(1e-10)).ln();
        }
    }
    spec
}

fn hann(n: usize) -> Vec<f32> {
    (0..n)
        .map(|i| {
            let x = std::f32::consts::PI * i as f32 / n as f32;
            x.sin().powi(2)
        })
        .collect()
}

fn rfft_power(frame: &[f32]) -> Vec<f32> {
    let n = frame.len();
    let bins = n / 2 + 1;
    if !n.is_power_of_two() || n < 2 {
        let mut out = vec![0.0f32; bins];
        for (k, slot) in out.iter_mut().enumerate() {
            let mut re = 0.0f32;
            let mut im = 0.0f32;
            for (t, sample) in frame.iter().enumerate() {
                let angle = -2.0 * std::f32::consts::PI * (k * t) as f32 / n as f32;
                re += sample * angle.cos();
                im += sample * angle.sin();
            }
            *slot = re * re + im * im;
        }
        return out;
    }

    let mut re = frame.to_vec();
    let mut im = vec![0.0f32; n];
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while (j & bit) != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
        }
    }
    let mut len = 2usize;
    while len <= n {
        let half = len >> 1;
        let step = -2.0 * std::f32::consts::PI / len as f32;
        let wlen_re = step.cos();
        let wlen_im = step.sin();
        let mut i = 0usize;
        while i < n {
            let mut w_re = 1.0f32;
            let mut w_im = 0.0f32;
            for k in 0..half {
                let u_re = re[i + k];
                let u_im = im[i + k];
                let v_re = re[i + k + half] * w_re - im[i + k + half] * w_im;
                let v_im = re[i + k + half] * w_im + im[i + k + half] * w_re;
                re[i + k] = u_re + v_re;
                im[i + k] = u_im + v_im;
                re[i + k + half] = u_re - v_re;
                im[i + k + half] = u_im - v_im;
                let next_re = w_re * wlen_re - w_im * wlen_im;
                let next_im = w_re * wlen_im + w_im * wlen_re;
                w_re = next_re;
                w_im = next_im;
            }
            i += len;
        }
        len <<= 1;
    }
    let mut out = vec![0.0f32; bins];
    for (k, slot) in out.iter_mut().enumerate() {
        *slot = re[k] * re[k] + im[k] * im[k];
    }
    out
}

fn mel_filterbank(n_mels: usize, n_fft: usize, slaney: bool) -> Vec<Vec<f32>> {
    let n_bins = n_fft / 2 + 1;
    let f_max = SAMPLE_RATE / 2.0;
    let mel_min = hz_to_mel(0.0, slaney);
    let mel_max = hz_to_mel(f_max, slaney);
    let mut points = Vec::with_capacity(n_mels + 2);
    for i in 0..(n_mels + 2) {
        let mel = mel_min + (mel_max - mel_min) * i as f32 / (n_mels + 1) as f32;
        points.push(mel_to_hz(mel, slaney));
    }
    let mut filters = vec![vec![0.0f32; n_bins]; n_mels];
    for mel in 0..n_mels {
        let left = points[mel];
        let center = points[mel + 1];
        let right = points[mel + 2];
        for (bin, slot) in filters[mel].iter_mut().enumerate().take(n_bins) {
            let freq = bin as f32 * SAMPLE_RATE / n_fft as f32;
            *slot = if freq >= left && freq <= center && center > left {
                (freq - left) / (center - left)
            } else if freq > center && freq <= right && right > center {
                (right - freq) / (right - center)
            } else {
                0.0
            };
        }
        if slaney {
            let enorm = 2.0 / (right - left).max(1e-6);
            for w in &mut filters[mel] {
                *w *= enorm;
            }
        }
    }
    filters
}

fn hz_to_mel(hz: f32, slaney: bool) -> f32 {
    if slaney {
        let f_sp = 200.0 / 3.0;
        let min_log_hz = 1000.0;
        let min_log_mel = min_log_hz / f_sp;
        let logstep = 6.4f32.ln() / 27.0;
        if hz >= min_log_hz {
            min_log_mel + (hz / min_log_hz).ln() / logstep
        } else {
            hz / f_sp
        }
    } else {
        2595.0 * (1.0 + hz / 700.0).log10()
    }
}

fn mel_to_hz(mel: f32, slaney: bool) -> f32 {
    if slaney {
        let f_sp = 200.0 / 3.0;
        let min_log_hz = 1000.0;
        let min_log_mel = min_log_hz / f_sp;
        let logstep = 6.4f32.ln() / 27.0;
        if mel >= min_log_mel {
            min_log_hz * (logstep * (mel - min_log_mel)).exp()
        } else {
            mel * f_sp
        }
    } else {
        700.0 * (10f32.powf(mel / 2595.0) - 1.0)
    }
}


/// 80-bin log-mel filterbank in `[frames, 80]` row-major layout for speaker
/// embedding ONNX models (WeSpeaker, 3D-Speaker, CampPlus) with per-utterance
/// cepstral mean normalization (CMN).
pub fn fbank_80(pcm16: &[i16]) -> (Vec<f32>, usize) {
    let (mut out, frames) = fbank_80_raw(pcm16);
    if frames == 0 {
        return (out, 0);
    }
    const N_MELS: usize = 80;
    for mel in 0..N_MELS {
        let mut sum = 0.0f32;
        for t in 0..frames {
            sum += out[t * N_MELS + mel];
        }
        let mean = sum / frames as f32;
        for t in 0..frames {
            out[t * N_MELS + mel] -= mean;
        }
    }
    (out, frames)
}

/// Raw (un-normalized) 80-bin log-mel filterbank in `[frames, 80]` layout.
pub fn fbank_80_raw(pcm16: &[i16]) -> (Vec<f32>, usize) {
    const N_MELS: usize = 80;
    if pcm16.is_empty() {
        return (Vec::new(), 0);
    }
    let audio: Vec<f32> = pcm16.iter().map(|s| *s as f32 / 32768.0).collect();
    let spec = log_mel(
        &audio,
        MelConfig {
            n_fft: 512,
            hop: 160,
            win: 400,
            n_mels: N_MELS,
            preemphasis: Some(0.97),
            slaney: false,
        },
    );
    let frames = spec.first().map(|r| r.len()).unwrap_or(0);
    let mut out = vec![0.0f32; frames * N_MELS];
    for (mel, row) in spec.iter().take(N_MELS).enumerate() {
        for (t, &v) in row.iter().take(frames).enumerate() {
            out[t * N_MELS + mel] = v;
        }
    }
    (out, frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whisper_features_are_80_by_3000() {
        let pcm = vec![0i16; 16_000];
        let feat = whisper_log_mel(&pcm, 80);
        assert_eq!(feat.len(), 80 * 3000);
        let turbo = whisper_log_mel(&pcm, 128);
        assert_eq!(turbo.len(), 128 * 3000);
    }

    #[test]
    fn nemo_features_are_128_mel() {
        let pcm = vec![100i16; 16_000];
        let (feat, frames) = nemo_log_mel(&pcm);
        assert_eq!(feat.len(), 128 * frames);
        assert!(frames > 50);
    }


    #[test]
    fn speaker_fbank_is_gain_invariant_for_quiet_mic_audio() {
        // Voiced harmonic signal with a little aspiration noise, at a normal
        // level and scaled down to a quiet microphone (~-35 dBFS). CMN removes
        // the log-energy offset, so the speaker features stay the same apart
        // from a few spectral-valley bins affected by int16 quantization.
        let n = 16_000 * 3 / 2;
        let mut seed = 7u32;
        let mut noise: Vec<f32> = (0..n)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
            })
            .collect();
        for i in (1..n - 1).rev() {
            noise[i] = (noise[i - 1] + noise[i] + noise[i + 1]) / 3.0;
        }
        let base: Vec<f32> = (0..n)
            .map(|i| {
                let t = i as f32 / 16_000.0;
                let env = 0.6 + 0.4 * (2.0 * std::f32::consts::PI * 3.0 * t).sin();
                let harm: f32 = (1..=30)
                    .map(|h| {
                        (2.0 * std::f32::consts::PI * 120.0 * h as f32 * t).sin() / h as f32
                    })
                    .sum();
                env * (harm + 0.15 * noise[i])
            })
            .collect();
        let peak = base.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        let normal: Vec<i16> = base.iter().map(|v| (v / peak * 18_000.0) as i16).collect();
        let rms = |x: &[i16]| {
            (x.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>() / x.len() as f64).sqrt()
        };
        let target_rms = 32768.0 * 10f64.powf(-35.0 / 20.0);
        let g = target_rms / rms(&normal);
        let quiet: Vec<i16> = normal.iter().map(|&v| (v as f64 * g).round() as i16).collect();
        let quiet_db = 20.0 * (rms(&quiet) / 32768.0).log10();
        assert!((quiet_db + 35.0).abs() < 0.5, "quiet rms {quiet_db} dBFS");
        let (a, fa) = fbank_80(&normal);
        let (b, fb) = fbank_80(&quiet);
        assert_eq!(fa, fb);
        let mut diffs: Vec<f32> = a.iter().zip(b.iter()).map(|(x, y)| (x - y).abs()).collect();
        diffs.sort_by(|x, y| x.partial_cmp(y).unwrap());
        let median = diffs[diffs.len() / 2];
        let p99 = diffs[diffs.len() * 99 / 100];
        assert!(median < 0.02, "quiet-mic fbank median diff {median}");
        assert!(p99 < 0.25, "quiet-mic fbank p99 diff {p99}");
    }

}
