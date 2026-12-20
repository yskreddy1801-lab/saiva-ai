use std::path::{Path, PathBuf};

use crate::error::BrainError;
use crate::features::{fbank_80, fbank_80_raw};

/// Pluggable speaker embedding engine returning L2-normalized embeddings.
pub trait SpeakerEmbedder: Send {
    fn name(&self) -> &'static str;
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

/// Deterministic pure-Rust spectral/MFCC/formant-frame speaker embedder.
///
/// Produces a 64-dimensional L2-normalized embedding from 80-bin log-mel
/// filterbanks: 20 MFCC means, 20 MFCC standard deviations, 16 first-order
/// delta-MFCC means, and 8 formant-band energy ratios. Runs 100% offline with
/// zero external model downloads.
#[derive(Debug, Default, Clone)]
pub struct SpectralSpeakerEmbedder;

impl SpectralSpeakerEmbedder {
    pub const DIM: usize = 64;

    pub fn new() -> Self {
        Self
    }
}

impl SpeakerEmbedder for SpectralSpeakerEmbedder {
    fn name(&self) -> &'static str {
        "spectral"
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
        const N_DELTA: usize = 16;
        const N_BANDS: usize = 8;

        // Compute 20 DCT-II MFCC coefficients per frame.
        let mut mfccs = vec![[0.0f32; N_MFCC]; frames];
        let scale = (2.0 / N_MELS as f32).sqrt();
        for t in 0..frames {
            let row = &fbank[t * N_MELS..(t + 1) * N_MELS];
            for c in 0..N_MFCC {
                let mut sum = 0.0f32;
                for (m, &val) in row.iter().enumerate() {
                    let angle = std::f32::consts::PI * c as f32 * (m as f32 + 0.5) / N_MELS as f32;
                    sum += val * angle.cos();
                }
                mfccs[t][c] = sum * scale;
            }
        }

        let mut emb = Vec::with_capacity(Self::DIM);

        // 1. MFCC mean (20 dims)
        let mut means = [0.0f32; N_MFCC];
        for c in 0..N_MFCC {
            let sum: f32 = mfccs.iter().map(|f| f[c]).sum();
            means[c] = sum / frames as f32;
            emb.push(means[c]);
        }

        // 2. MFCC standard deviation (20 dims)
        for c in 0..N_MFCC {
            let var: f32 = mfccs
                .iter()
                .map(|f| {
                    let d = f[c] - means[c];
                    d * d
                })
                .sum::<f32>()
                / frames.max(1) as f32;
            emb.push(var.sqrt());
        }

        // 3. First-order delta-MFCC mean (16 dims)
        for c in 0..N_DELTA {
            if frames < 3 {
                emb.push(0.0);
            } else {
                let mut sum = 0.0f32;
                for t in 1..(frames - 1) {
                    sum += 0.5 * (mfccs[t + 1][c] - mfccs[t - 1][c]);
                }
                emb.push(sum / (frames - 2) as f32);
            }
        }

        // 4. Formant / sub-band energy ratios across 8 mel bands (8 dims)
        let mut band_energy = [0.0f32; N_BANDS];
        let bins_per_band = N_MELS / N_BANDS;
        for t in 0..frames {
            let row = &fbank[t * N_MELS..(t + 1) * N_MELS];
            for b in 0..N_BANDS {
                let start = b * bins_per_band;
                let end = start + bins_per_band;
                let avg = row[start..end].iter().sum::<f32>() / bins_per_band as f32;
                band_energy[b] += avg;
            }
        }
        let band_mean = band_energy.iter().sum::<f32>() / (N_BANDS as f32 * frames as f32);
        for &e in &band_energy {
            emb.push((e / frames as f32) - band_mean);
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
        let (_, data) = out_val
            .try_extract_tensor::<f32>()
            .map_err(|e| BrainError::Provider(format!("failed to extract embedding tensor: {e}")))?;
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
