//! Optional `whisper-rs` adapter. Off by default because it compiles C++.
//! Enable with `--features whisper-rs` and point `SAIVA_WHISPER_GGML` at a
//! local ggml model. Catalog ONNX models still run through `ort`.

use crate::error::BrainError;
use crate::stt::LocalAsr;

pub struct WhisperRsAsr {
    #[cfg(feature = "whisper-rs")]
    ctx: whisper_rs::WhisperContext,
}

impl WhisperRsAsr {
    pub fn from_env() -> Result<Self, BrainError> {
        #[cfg(feature = "whisper-rs")]
        {
            let path = std::env::var("SAIVA_WHISPER_GGML").map_err(|_| {
                BrainError::Provider(
                    "whisper-rs needs SAIVA_WHISPER_GGML pointing at a local ggml model".into(),
                )
            })?;
            let ctx = whisper_rs::WhisperContext::new_with_params(
                &path,
                whisper_rs::WhisperContextParameters::default(),
            )
            .map_err(|e| BrainError::Provider(e.to_string()))?;
            Ok(Self { ctx })
        }
        #[cfg(not(feature = "whisper-rs"))]
        {
            Err(BrainError::Provider(
                "whisper-rs is feature-gated; rebuild with `--features whisper-rs` or use the default ort ONNX path".into(),
            ))
        }
    }
}

impl LocalAsr for WhisperRsAsr {
    fn transcribe(&mut self, pcm16_16khz: &[i16]) -> Result<String, BrainError> {
        #[cfg(feature = "whisper-rs")]
        {
            let mut state = self
                .ctx
                .create_state()
                .map_err(|e| BrainError::Provider(e.to_string()))?;
            let mut params =
                whisper_rs::FullParams::new(whisper_rs::SamplingStrategy::Greedy { best_of: 1 });
            params.set_language(Some("en"));
            params.set_print_progress(false);
            params.set_print_special(false);
            params.set_print_realtime(false);
            let audio: Vec<f32> = pcm16_16khz.iter().map(|s| *s as f32 / 32768.0).collect();
            state
                .full(params, &audio)
                .map_err(|e| BrainError::Provider(e.to_string()))?;
            let mut text = String::new();
            for i in 0..state.full_n_segments() {
                if let Some(seg) = state.get_segment(i) {
                    text.push_str(&seg.to_str_lossy().unwrap_or_default());
                }
            }
            Ok(text.trim().to_string())
        }
        #[cfg(not(feature = "whisper-rs"))]
        {
            let _ = pcm16_16khz;
            Err(BrainError::Provider(
                "whisper-rs is feature-gated and was not compiled in".into(),
            ))
        }
    }

    fn engine_id(&self) -> &str {
        "whisper-rs"
    }
}
