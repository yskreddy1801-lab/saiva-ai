use std::path::{Path, PathBuf};

use crate::error::BrainError;
use crate::features::{fbank_80, fbank_80_raw};

/// Pluggable speaker embedding engine returning L2-normalized embeddings.
pub trait SpeakerEmbedder: Send {
    fn name(&self) -> &'static str;
    fn version(&self) -> u32 {
        1
    }
    fn embed(&mut self, pcm16: &[i16]) -> Result<Vec<f32>, BrainError>;
}

/// Normalize a vector in-place to unit L2 norm.
pub fn l2_normalize(v: &mut [f32]) {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 1e-12 {
        for x in v.iter_mut() {
            *x /= norm;
        }
    }
}

/// Cosine similarity between two embeddings in `[-1.0, 1.0]`.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    for (&x, &y) in a.iter().zip(b.iter()) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = (na * nb).sqrt();
    if denom <= 1e-12 {
        0.0
    } else {
        (dot / denom).clamp(-1.0, 1.0)
    }
}

/// Deterministic pure-Rust spectral/MFCC/formant-frame speaker embedder (v2).
///
/// Produces a 68-dimensional L2-normalized embedding from active-speech 80-bin
/// log-mel filterbanks, excluding the C0 DC energy coefficient (which previously
/// dominated 95%+ of the unit vector norm and inflated cross-speaker cosine
/// similarity to ~0.94):
/// - 20 MFCC means (c = 1..=20, group L2-normalized)
/// - 20 MFCC standard deviations (c = 1..=20, centered & group L2-normalized)
/// - 20 first-order delta-MFCC stds (c = 1..=20, centered & group L2-normalized)
/// - 8 formant sub-band energy ratios (zero-mean & group L2-normalized)
#[derive(Debug, Default, Clone)]
pub struct SpectralSpeakerEmbedder;

impl SpectralSpeakerEmbedder {
    pub const DIM: usize = 68;
    pub const VERSION: u32 = 2;

    pub fn new() -> Self {
        Self
    }
}

impl SpeakerEmbedder for SpectralSpeakerEmbedder {
    fn name(&self) -> &'static str {
        "spectral"
    }

    fn version(&self) -> u32 {
        Self::VERSION
    }

    fn embed(&mut self, pcm16: &[i16]) -> Result<Vec<f32>, BrainError> {
        if pcm16.len() < 400 {
            return Err(BrainError::Provider(
                "audio segment too short for spectral speaker embedding".into(),
            ));
        }
        let (fbank, frames) = fbank_80_raw(pcm16);
        if frames == 0 {
            return Err(BrainError::Provider(
                "empty fbank frames for speaker embedding".into(),
            ));
        }
        const N_MELS: usize = 80;
        const N_MFCC: usize = 20;
        const N_BANDS: usize = 8;

        // Filter to active speech frames so silence cannot dilute speaker identity.
        let mut frame_energies = Vec::with_capacity(frames);
        for t in 0..frames {
            let row = &fbank[t * N_MELS..(t + 1) * N_MELS];
            frame_energies.push(row.iter().sum::<f32>() / N_MELS as f32);
        }
        let mut sorted_e = frame_energies.clone();
        sorted_e.sort_by(|a, b| a.total_cmp(b));
        let p90 = sorted_e[(sorted_e.len() * 9 / 10).min(sorted_e.len() - 1)];
        let energy_floor = p90 - 2.5;
        let active_indices: Vec<usize> = frame_energies
            .iter()
            .enumerate()
            .filter_map(|(t, &e)| if e >= energy_floor { Some(t) } else { None })
            .collect();
        let active: Vec<usize> = if active_indices.len() >= 5 {
            active_indices
        } else {
            (0..frames).collect()
        };
        let n_active = active.len();

        // Compute DCT-II MFCC coefficients c = 1..=20 (skipping c = 0 DC energy).
        let mut mfccs = vec![[0.0f32; N_MFCC]; n_active];
        let scale = (2.0 / N_MELS as f32).sqrt();
        for (idx, &t) in active.iter().enumerate() {
            let row = &fbank[t * N_MELS..(t + 1) * N_MELS];
            for (c_idx, coeff) in mfccs[idx].iter_mut().enumerate() {
                let c = (c_idx + 1) as f32;
                let mut sum = 0.0f32;
                for (m, &val) in row.iter().enumerate() {
                    let angle = std::f32::consts::PI * c * (m as f32 + 0.5) / N_MELS as f32;
                    sum += val * angle.cos();
                }
                *coeff = sum * scale;
            }
        }

        // 1. MFCC c=1..=20 means (20 dims)
        let mut means = [0.0f32; N_MFCC];
        for c in 0..N_MFCC {
            means[c] = mfccs.iter().map(|f| f[c]).sum::<f32>() / n_active as f32;
        }
        let mut g_means = means.to_vec();
        l2_normalize(&mut g_means);

        // 2. MFCC c=1..=20 stds (20 dims, centered)
        let mut g_stds = Vec::with_capacity(N_MFCC);
        for c in 0..N_MFCC {
            let var: f32 = mfccs
                .iter()
                .map(|f| {
                    let d = f[c] - means[c];
                    d * d
                })
                .sum::<f32>()
                / n_active.max(1) as f32;
            g_stds.push(var.sqrt());
        }
        let std_mean = g_stds.iter().sum::<f32>() / N_MFCC as f32;
        for v in &mut g_stds {
            *v -= std_mean;
        }
        l2_normalize(&mut g_stds);

        // 3. First-order delta-MFCC stds (20 dims, centered)
        let mut g_deltas = vec![0.0f32; N_MFCC];
        if n_active >= 3 {
            let denom = (n_active - 2) as f32;
            for c in 0..N_MFCC {
                let mut d_mean = 0.0f32;
                for t in 1..(n_active - 1) {
                    d_mean += 0.5 * (mfccs[t + 1][c] - mfccs[t - 1][c]);
                }
                d_mean /= denom;
                let mut d_var = 0.0f32;
                for t in 1..(n_active - 1) {
                    let d = 0.5 * (mfccs[t + 1][c] - mfccs[t - 1][c]) - d_mean;
                    d_var += d * d;
                }
                g_deltas[c] = (d_var / denom).sqrt();
            }
            let dm = g_deltas.iter().sum::<f32>() / N_MFCC as f32;
            for v in &mut g_deltas {
                *v -= dm;
            }
            l2_normalize(&mut g_deltas);
        }

        // 4. Formant / sub-band energy ratios across 8 mel bands (8 dims, zero-mean)
        let mut band_energy = [0.0f32; N_BANDS];
        let bins_per_band = N_MELS / N_BANDS;
        for &t in &active {
            let row = &fbank[t * N_MELS..(t + 1) * N_MELS];
            for (b, energy) in band_energy.iter_mut().enumerate() {
                let start = b * bins_per_band;
                let end = start + bins_per_band;
                let avg = row[start..end].iter().sum::<f32>() / bins_per_band as f32;
                *energy += avg;
            }
        }
        let band_mean = band_energy.iter().sum::<f32>() / (N_BANDS as f32 * n_active as f32);
        let mut g_bands: Vec<f32> = band_energy
            .iter()
            .map(|&e| (e / n_active as f32) - band_mean)
            .collect();
        l2_normalize(&mut g_bands);

        let mut emb = Vec::with_capacity(Self::DIM);
        for v in g_means {
            emb.push(v * 0.55);
        }
        for v in g_stds {
            emb.push(v * 0.18);
        }
        for v in g_deltas {
            emb.push(v * 0.12);
        }
        for v in g_bands {
            emb.push(v * 0.15);
        }
        l2_normalize(&mut emb);
        Ok(emb)
    }
}

/// Local ONNX speaker embedding backend (WeSpeaker / 3D-Speaker / CampPlus).
///
/// Expects a 3D fbank input `[1, T, 80]` and returns a 1D L2-normalized
/// speaker embedding vector.
#[cfg(feature = "native-stt")]
pub struct OnnxSpeakerEmbedder {
    session: ort::session::Session,
    input_name: String,
    output_name: String,
    model_path: PathBuf,
}

#[cfg(feature = "native-stt")]
impl OnnxSpeakerEmbedder {
    pub fn load(path: &Path) -> Result<Self, BrainError> {
        if !path.exists() {
            return Err(BrainError::Provider(format!(
                "voice-auth ONNX speaker model not found at {}. Set SAIVA_VOICE_AUTH_MODEL to a WeSpeaker/CampPlus ONNX file, or set SAIVA_VOICE_AUTH_BACKEND=spectral for offline pure-Rust embeddings.",
                path.display()
            )));
        }
        let session = crate::ort_runtime::load_session(path)?;
        let input_name = session
            .inputs()
            .first()
            .map(|i| i.name().to_string())
            .unwrap_or_else(|| "feats".to_string());
        let output_name = session
            .outputs()
            .first()
            .map(|o| o.name().to_string())
            .unwrap_or_else(|| "embs".to_string());
        Ok(Self {
            session,
            input_name,
            output_name,
            model_path: path.to_path_buf(),
        })
    }

    pub fn model_path(&self) -> &Path {
        &self.model_path
    }
}

#[cfg(feature = "native-stt")]
impl SpeakerEmbedder for OnnxSpeakerEmbedder {
    fn name(&self) -> &'static str {
        "onnx"
    }

    fn embed(&mut self, pcm16: &[i16]) -> Result<Vec<f32>, BrainError> {
        let (fbank, frames) = fbank_80(pcm16);
        if frames == 0 {
            return Err(BrainError::Provider(
                "audio segment produced zero fbank frames".into(),
            ));
        }
        let arr = ndarray::Array3::from_shape_vec((1, frames, 80), fbank)
            .map_err(|e| BrainError::Provider(format!("fbank tensor shape error: {e}")))?;
        let input_tensor = ort::value::Tensor::from_array(arr)
            .map_err(|e| BrainError::Provider(format!("ort tensor error: {e}")))?;
        let outputs = self
            .session
            .run(ort::inputs![self.input_name.as_str() => input_tensor])
            .map_err(|e| BrainError::Provider(format!("speaker ONNX inference failed: {e}")))?;
        let out_val = outputs.get(self.output_name.as_str()).ok_or_else(|| {
            BrainError::Provider(format!(
                "speaker ONNX output '{}' missing",
                self.output_name
            ))
        })?;
        let (_, data) = out_val.try_extract_tensor::<f32>().map_err(|e| {
            BrainError::Provider(format!("failed to extract embedding tensor: {e}"))
        })?;
        let mut emb = data.to_vec();
        if emb.is_empty() {
            return Err(BrainError::Provider(
                "speaker ONNX model returned empty embedding".into(),
            ));
        }
        l2_normalize(&mut emb);
        Ok(emb)
    }
}
