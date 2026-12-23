//! Native ONNX ASR engines for the SHA-256-verified local catalog.

use std::path::Path;

use ndarray::{Array1, Array2, Array3, Array4};
use ort::value::Tensor;

use crate::error::BrainError;
use crate::features::{nemo_log_mel, whisper_log_mel};
use crate::ort_runtime::load_session;
use crate::tokenizer::{SpmVocab, WhisperTokenizer};

pub enum NativeEngine {
    Parakeet(ParakeetEngine),
    Whisper(WhisperEngine),
    Canary(CanaryEngine),
}

impl NativeEngine {
    pub fn load_with_lang(
        model_id: &str,
        dir: &Path,
        language: Option<String>,
    ) -> Result<Self, BrainError> {
        let lang = crate::config::normalize_stt_language(language.as_deref()).or_else(|| {
            let env_lang = std::env::var("SAIVA_STT_LANG").ok();
            crate::config::normalize_stt_language(env_lang.as_deref())
        });
        match model_id {
            "parakeet:v3" => Ok(Self::Parakeet(ParakeetEngine::load(dir)?)),
            "whisper:small" => Ok(Self::Whisper(WhisperEngine::load(dir, 80, false, lang)?)),
            "whisper:turbo" => Ok(Self::Whisper(WhisperEngine::load(dir, 128, true, lang)?)),
            "canary:180m-flash" => Ok(Self::Canary(CanaryEngine::load(dir)?)),
            other => Err(BrainError::UnknownBinding(other.into())),
        }
    }

    pub fn transcribe(&mut self, pcm16: &[i16]) -> Result<String, BrainError> {
        match self {
            Self::Parakeet(engine) => engine.transcribe(pcm16),
            Self::Whisper(engine) => engine.transcribe(pcm16),
            Self::Canary(engine) => engine.transcribe(pcm16),
        }
    }
}

pub struct ParakeetEngine {
    preprocessor: ort::session::Session,
    encoder: ort::session::Session,
    decoder: ort::session::Session,
    vocab: SpmVocab,
    blank: i32,
}

impl ParakeetEngine {
    fn load(dir: &Path) -> Result<Self, BrainError> {
        let vocab = SpmVocab::load(&dir.join("vocab.txt"))?;
        let blank = vocab.id("<blk>").unwrap_or(8192) as i32;
        Ok(Self {
            preprocessor: load_session(&dir.join("nemo128.onnx"))?,
            encoder: load_session(&dir.join("encoder-model.int8.onnx"))?,
            decoder: load_session(&dir.join("decoder_joint-model.int8.onnx"))?,
            vocab,
            blank,
        })
    }

    fn transcribe(&mut self, pcm16: &[i16]) -> Result<String, BrainError> {
        if pcm16.is_empty() {
            return Ok(String::new());
        }
        let wave: Vec<f32> = pcm16.iter().map(|s| *s as f32 / 32768.0).collect();
        let waveforms = Array2::from_shape_vec((1, wave.len()), wave)
            .map_err(|e| BrainError::Provider(e.to_string()))?;
        let lens = Array1::from_vec(vec![pcm16.len() as i64]);
        let (features, feat_len) = {
            let outputs = self
                .preprocessor
                .run(ort::inputs! {
                    "waveforms" => tensor(waveforms)?,
                    "waveforms_lens" => tensor(lens)?,
                })
                .map_err(|e| BrainError::Provider(e.to_string()))?;
            let (shape, data) = outputs["features"]
                .try_extract_tensor::<f32>()
                .map_err(|e| BrainError::Provider(e.to_string()))?;
            let feat_len = outputs["features_lens"]
                .try_extract_tensor::<i64>()
                .ok()
                .and_then(|(_, d)| d.first().copied())
                .unwrap_or_else(|| shape.get(2).copied().unwrap_or(0));
            let dims: Vec<usize> = shape.iter().map(|d| *d as usize).collect();
            let array = Array3::from_shape_vec((dims[0], dims[1], dims[2]), data.to_vec())
                .map_err(|e| BrainError::Provider(e.to_string()))?;
            (array, feat_len)
        };
        let length = Array1::from_vec(vec![feat_len]);
        let (encoded, enc_len) = {
            let outputs = self
                .encoder
                .run(ort::inputs! {
                    "audio_signal" => tensor(features)?,
                    "length" => tensor(length)?,
                })
                .map_err(|e| BrainError::Provider(e.to_string()))?;
            let (shape, data) = outputs["outputs"]
                .try_extract_tensor::<f32>()
                .map_err(|e| BrainError::Provider(e.to_string()))?;
            let enc_len = outputs["encoded_lengths"]
                .try_extract_tensor::<i64>()
                .ok()
                .and_then(|(_, d)| d.first().copied())
                .unwrap_or_else(|| shape.get(2).copied().unwrap_or(0))
                as usize;
            let dims: Vec<usize> = shape.iter().map(|d| *d as usize).collect();
            (data.to_vec(), (dims, enc_len))
        };
        let (dims, enc_len) = enc_len;
        let hidden = dims.get(1).copied().unwrap_or(1024);
        let time = dims.get(2).copied().unwrap_or(0).min(enc_len.max(1));
        let mut tokens = Vec::new();
        let mut prev = self.blank;
        let mut state1 = Array3::<f32>::zeros((2, 1, 640));
        let mut state2 = Array3::<f32>::zeros((2, 1, 640));
        let mut t = 0usize;
        let mut emitted = 0usize;
        let mut steps = 0usize;
        while t < time && steps < time * 10 + 8 {
            steps += 1;
            let mut frame = vec![0.0f32; hidden];
            for h in 0..hidden {
                frame[h] = encoded[h * dims[2] + t];
            }
            let encoder_outputs = Array3::from_shape_vec((1, hidden, 1), frame)
                .map_err(|e| BrainError::Provider(e.to_string()))?;
            let targets = Array2::from_shape_vec((1, 1), vec![prev])
                .map_err(|e| BrainError::Provider(e.to_string()))?;
            let target_length = Array1::from_vec(vec![1i32]);
            let outputs = self
                .decoder
                .run(ort::inputs! {
                    "encoder_outputs" => tensor(encoder_outputs)?,
                    "targets" => tensor(targets)?,
                    "target_length" => tensor(target_length)?,
                    "input_states_1" => tensor(state1.clone())?,
                    "input_states_2" => tensor(state2.clone())?,
                })
                .map_err(|e| BrainError::Provider(e.to_string()))?;
            let (_, logits) = outputs["outputs"]
                .try_extract_tensor::<f32>()
                .map_err(|e| BrainError::Provider(e.to_string()))?;
            let vocab = (self.blank as usize) + 1;
            let token = argmax(&logits[..vocab.min(logits.len())]) as i32;
            let dur_logits = if logits.len() > vocab {
                &logits[vocab..]
            } else {
                &[]
            };
            let duration = if dur_logits.is_empty() {
                1
            } else {
                argmax(dur_logits)
            };
            let step = tdt_step(token, self.blank, duration, emitted, 10);
            if step.emit {
                tokens.push(token as u32);
                prev = token;
                if let Ok((shape, data)) = outputs["output_states_1"].try_extract_tensor::<f32>() {
                    state1 = array3_from(shape, data)?;
                }
                if let Ok((shape, data)) = outputs["output_states_2"].try_extract_tensor::<f32>() {
                    state2 = array3_from(shape, data)?;
                }
            }
            t += step.advance;
            emitted = step.emitted;
        }
        Ok(self.vocab.decode(&tokens))
    }
}

/// Build the initial Whisper decoder token prompt without hardcoding `<|en|>`.
/// Uses an explicit language token when `SAIVA_STT_LANG` is configured, or the
/// auto-detected language token from the first decoder step on `<|startoftranscript|>`.
pub(crate) fn whisper_initial_tokens(
    sot: u32,
    transcribe: u32,
    notimestamps: u32,
    explicit_lang_token: Option<u32>,
    detected_lang_token: Option<u32>,
) -> Vec<i64> {
    let mut ids = vec![sot as i64];
    if let Some(lang) = explicit_lang_token.or(detected_lang_token) {
        ids.push(lang as i64);
    }
    ids.push(transcribe as i64);
    ids.push(notimestamps as i64);
    ids
}

pub struct WhisperEngine {
    encoder: ort::session::Session,
    decoder: ort::session::Session,
    tokenizer: WhisperTokenizer,
    n_mels: usize,
    turbo: bool,
    language: Option<String>,
}

impl WhisperEngine {
    fn load(
        dir: &Path,
        n_mels: usize,
        turbo: bool,
        language: Option<String>,
    ) -> Result<Self, BrainError> {
        Ok(Self {
            encoder: load_session(&dir.join("onnx/encoder_model_int8.onnx"))?,
            decoder: load_session(&dir.join("onnx/decoder_model_int8.onnx"))?,
            tokenizer: WhisperTokenizer::load(&dir.join("tokenizer.json"))?,
            n_mels,
            turbo,
            language: crate::config::normalize_stt_language(language.as_deref()),
        })
    }

    fn detect_language_token(
        &mut self,
        hidden: &Array3<f32>,
        sot: u32,
        transcribe: u32,
    ) -> Option<u32> {
        let input_ids = Array2::from_shape_vec((1, 1), vec![sot as i64]).ok()?;
        let outputs = self
            .decoder
            .run(ort::inputs! {
                "input_ids" => tensor(input_ids).ok()?,
                "encoder_hidden_states" => tensor(hidden.clone()).ok()?,
            })
            .ok()?;
        let (shape, logits) = outputs["logits"].try_extract_tensor::<f32>().ok()?;
        let vocab = *shape.last().unwrap_or(&0) as usize;
        if vocab == 0 || logits.len() < vocab {
            return None;
        }
        let last = &logits[logits.len() - vocab..];
        let start = (sot as usize).saturating_add(1).min(vocab);
        let end = (transcribe as usize).min(vocab);
        if start >= end {
            return None;
        }
        let rel = argmax(&last[start..end]);
        Some((start + rel) as u32)
    }

    fn transcribe(&mut self, pcm16: &[i16]) -> Result<String, BrainError> {
        if pcm16.is_empty() {
            return Ok(String::new());
        }
        let feat = whisper_log_mel(pcm16, self.n_mels);
        let input = Array3::from_shape_vec((1, self.n_mels, 3000), feat)
            .map_err(|e| BrainError::Provider(e.to_string()))?;
        let hidden = {
            let outputs = self
                .encoder
                .run(ort::inputs! { "input_features" => tensor(input)? })
                .map_err(|e| BrainError::Provider(e.to_string()))?;
            let name = first_output_name(&outputs, &["last_hidden_state", "hidden_states"]);
            let (shape, data) = outputs[name]
                .try_extract_tensor::<f32>()
                .map_err(|e| BrainError::Provider(e.to_string()))?;
            array3_from(shape, data)?
        };
        let sot = self
            .tokenizer
            .special_id("<|startoftranscript|>")
            .unwrap_or(50258);
        let transcribe = self
            .tokenizer
            .special_id("<|transcribe|>")
            .unwrap_or(if self.turbo { 50360 } else { 50359 });
        let notimestamps = self
            .tokenizer
            .special_id("<|notimestamps|>")
            .unwrap_or(if self.turbo { 50364 } else { 50363 });
        let eos = self.tokenizer.special_id("<|endoftext|>").unwrap_or(50257);
        let explicit_lang = self
            .language
            .as_deref()
            .and_then(|code| self.tokenizer.special_id(&format!("<|{code}|>")));
        let detected_lang = if explicit_lang.is_none() {
            self.detect_language_token(&hidden, sot, transcribe)
        } else {
            None
        };
        let mut ids =
            whisper_initial_tokens(sot, transcribe, notimestamps, explicit_lang, detected_lang);
        for _ in 0..224 {
            let input_ids = Array2::from_shape_vec((1, ids.len()), ids.clone())
                .map_err(|e| BrainError::Provider(e.to_string()))?;
            let outputs = self
                .decoder
                .run(ort::inputs! {
                    "input_ids" => tensor(input_ids)?,
                    "encoder_hidden_states" => tensor(hidden.clone())?,
                })
                .map_err(|e| BrainError::Provider(e.to_string()))?;
            let (shape, logits) = outputs["logits"]
                .try_extract_tensor::<f32>()
                .map_err(|e| BrainError::Provider(e.to_string()))?;
            let vocab = *shape.last().unwrap_or(&0) as usize;
            if vocab == 0 {
                break;
            }
            let last = &logits[logits.len() - vocab..];
            let next = argmax(last) as i64;
            if next == eos as i64 {
                break;
            }
            ids.push(next);
        }
        let tokens: Vec<u32> = ids.into_iter().map(|id| id as u32).collect();
        Ok(self.tokenizer.decode(&tokens))
    }
}

pub struct CanaryEngine {
    encoder: ort::session::Session,
    decoder: ort::session::Session,
    vocab: SpmVocab,
}

impl CanaryEngine {
    fn load(dir: &Path) -> Result<Self, BrainError> {
        Ok(Self {
            encoder: load_session(&dir.join("encoder-model.int8.onnx"))?,
            decoder: load_session(&dir.join("decoder-model.int8.onnx"))?,
            vocab: SpmVocab::load(&dir.join("vocab.txt"))?,
        })
    }

    fn transcribe(&mut self, pcm16: &[i16]) -> Result<String, BrainError> {
        if pcm16.is_empty() {
            return Ok(String::new());
        }
        let (feat, frames) = nemo_log_mel(pcm16);
        let features = Array3::from_shape_vec((1, 128, frames), feat)
            .map_err(|e| BrainError::Provider(e.to_string()))?;
        let length = Array1::from_vec(vec![frames as i64]);
        let (embeddings, mask) = {
            let outputs = self
                .encoder
                .run(ort::inputs! {
                    "audio_signal" => tensor(features)?,
                    "length" => tensor(length)?,
                })
                .map_err(|e| BrainError::Provider(e.to_string()))?;
            let (eshape, edata) = outputs["encoder_embeddings"]
                .try_extract_tensor::<f32>()
                .map_err(|e| BrainError::Provider(e.to_string()))?;
            let embeddings = array3_from(eshape, edata)?;
            let mask = extract_mask(&outputs)?;
            (embeddings, mask)
        };
        let prompt = canary_prompt(&self.vocab)?;
        let eos = self.vocab.id("<|endoftext|>").unwrap_or(3) as i64;
        let mut mems = Array4::<f32>::zeros((8, 1, 0, 1024));
        let mut input_ids = Array2::from_shape_vec((1, prompt.len()), prompt.clone())
            .map_err(|e| BrainError::Provider(e.to_string()))?;
        let mut tokens = Vec::new();
        for step in 0..512 {
            let outputs = self
                .decoder
                .run(ort::inputs! {
                    "input_ids" => tensor(input_ids.clone())?,
                    "encoder_embeddings" => tensor(embeddings.clone())?,
                    "encoder_mask" => tensor(mask.clone())?,
                    "decoder_mems" => tensor(mems.clone())?,
                })
                .map_err(|e| BrainError::Provider(e.to_string()))?;
            let (shape, logits) = outputs["logits"]
                .try_extract_tensor::<f32>()
                .map_err(|e| BrainError::Provider(e.to_string()))?;
            let vocab = *shape.last().unwrap_or(&0) as usize;
            if vocab == 0 {
                break;
            }
            let next = argmax(&logits[logits.len() - vocab..]) as i64;
            if next == eos {
                break;
            }
            tokens.push(next as u32);
            if let Ok((mshape, mdata)) =
                outputs["decoder_hidden_states"].try_extract_tensor::<f32>()
            {
                mems = array4_from(mshape, mdata)?;
            }
            input_ids = Array2::from_shape_vec((1, 1), vec![next])
                .map_err(|e| BrainError::Provider(e.to_string()))?;
            let _ = step;
        }
        Ok(self.vocab.decode(&tokens))
    }
}

fn canary_prompt(vocab: &SpmVocab) -> Result<Vec<i64>, BrainError> {
    let names = [
        "<|startofcontext|>",
        "<|startoftranscript|>",
        "<|emo:undefined|>",
        "<|en|>",
        "<|en|>",
        "<|pnc|>",
        "<|noitn|>",
        "<|notimestamp|>",
        "<|nodiarize|>",
    ];
    let mut ids = Vec::new();
    if vocab
        .token_to_id
        .values()
        .filter(|id| {
            vocab
                .id_to_token
                .get(**id as usize)
                .is_some_and(|t| t == " ")
        })
        .count()
        == 1
    {
        if let Some(space) = vocab.id(" ") {
            ids.push(space as i64);
        }
    }
    for name in names {
        let id = vocab
            .id(name)
            .ok_or_else(|| BrainError::Provider(format!("canary vocab missing {name}")))?;
        ids.push(id as i64);
    }
    Ok(ids)
}

fn extract_mask(outputs: &ort::session::SessionOutputs<'_>) -> Result<Array2<i64>, BrainError> {
    if let Ok((shape, data)) = outputs["encoder_mask"].try_extract_tensor::<i64>() {
        let dims: Vec<usize> = shape.iter().map(|d| *d as usize).collect();
        return Array2::from_shape_vec((dims[0], dims[1]), data.to_vec())
            .map_err(|e| BrainError::Provider(e.to_string()));
    }
    if let Ok((shape, data)) = outputs["encoder_mask"].try_extract_tensor::<f32>() {
        let dims: Vec<usize> = shape.iter().map(|d| *d as usize).collect();
        let ints: Vec<i64> = data.iter().map(|v| i64::from(*v > 0.5)).collect();
        return Array2::from_shape_vec((dims[0], dims[1]), ints)
            .map_err(|e| BrainError::Provider(e.to_string()));
    }
    Err(BrainError::Provider(
        "canary encoder_mask had an unexpected dtype".into(),
    ))
}

fn array3_from(shape: &[i64], data: &[f32]) -> Result<Array3<f32>, BrainError> {
    let dims: Vec<usize> = shape.iter().map(|d| (*d).max(0) as usize).collect();
    if dims.len() != 3 {
        return Err(BrainError::Provider(format!(
            "expected rank-3 tensor, got {dims:?}"
        )));
    }
    Array3::from_shape_vec((dims[0], dims[1], dims[2]), data.to_vec())
        .map_err(|e| BrainError::Provider(e.to_string()))
}

fn array4_from(shape: &[i64], data: &[f32]) -> Result<Array4<f32>, BrainError> {
    let dims: Vec<usize> = shape.iter().map(|d| (*d).max(0) as usize).collect();
    if dims.len() != 4 {
        return Err(BrainError::Provider(format!(
            "expected rank-4 tensor, got {dims:?}"
        )));
    }
    Array4::from_shape_vec((dims[0], dims[1], dims[2], dims[3]), data.to_vec())
        .map_err(|e| BrainError::Provider(e.to_string()))
}

fn first_output_name<'a>(
    outputs: &ort::session::SessionOutputs<'_>,
    names: &'a [&'a str],
) -> &'a str {
    for name in names {
        if outputs.contains_key(*name) {
            return name;
        }
    }
    names[0]
}

fn tensor<T, D>(array: ndarray::Array<T, D>) -> Result<Tensor<T>, BrainError>
where
    T: ort::value::PrimitiveTensorElementType + std::fmt::Debug + Clone + 'static,
    D: ndarray::Dimension,
    ndarray::Array<T, D>: ort::value::OwnedTensorArrayData<T>,
{
    Tensor::from_array(array).map_err(|e| BrainError::Provider(e.to_string()))
}

/// Greedy TDT step: duration 0 can emit another token on the same encoder frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TdtStep {
    pub emit: bool,
    pub advance: usize,
    pub emitted: usize,
}

pub fn tdt_step(
    token: i32,
    blank: i32,
    duration: usize,
    emitted: usize,
    max_tokens_per_step: usize,
) -> TdtStep {
    let emit = token != blank;
    let emitted = if emit { emitted + 1 } else { emitted };
    if duration > 0 || token == blank || emitted >= max_tokens_per_step {
        TdtStep {
            emit,
            advance: duration.max(1),
            emitted: 0,
        }
    } else {
        TdtStep {
            emit,
            advance: 0,
            emitted,
        }
    }
}

fn argmax(values: &[f32]) -> usize {
    let mut best = 0usize;
    let mut score = f32::NEG_INFINITY;
    for (i, v) in values.iter().enumerate() {
        if *v > score {
            score = *v;
            best = i;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tdt_duration_zero_can_emit_without_advancing() {
        let stay = tdt_step(12, 8192, 0, 0, 10);
        assert!(stay.emit);
        assert_eq!(stay.advance, 0);
        assert_eq!(stay.emitted, 1);

        let blank = tdt_step(8192, 8192, 0, 1, 10);
        assert!(!blank.emit);
        assert_eq!(blank.advance, 1);

        let jump = tdt_step(7, 8192, 3, 0, 10);
        assert!(jump.emit);
        assert_eq!(jump.advance, 3);
        assert_eq!(jump.emitted, 0);
    }

    #[test]
    fn native_engine_routes_catalog_ids() {
        assert!(NativeEngine::load_with_lang("missing:model", Path::new("/tmp"), None).is_err());
    }
}

#[cfg(test)]
mod whisper_lang_tests {
    use super::*;

    #[test]
    fn whisper_auto_detect_does_not_hardcode_english() {
        // Without explicit or detected language, <|en|> (50259) is not forced.
        let ids = whisper_initial_tokens(50258, 50360, 50364, None, None);
        assert_eq!(ids, vec![50258, 50360, 50364]);
        assert!(!ids.contains(&50259));

        // When auto-detection selects Telugu (<|te|>, e.g. 50299), it is used.
        let detected = whisper_initial_tokens(50258, 50360, 50364, None, Some(50299));
        assert_eq!(detected, vec![50258, 50299, 50360, 50364]);

        // Explicit SAIVA_STT_LANG overrides detected language.
        let explicit = whisper_initial_tokens(50258, 50360, 50364, Some(50299), Some(50259));
        assert_eq!(explicit, vec![50258, 50299, 50360, 50364]);
    }
}
