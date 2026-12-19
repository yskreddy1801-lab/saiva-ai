use std::path::Path;

use saiva_core::VoicePolicy;
use serde::Deserialize;

use crate::catalog::{find_model, model_files_ready};
use crate::config::VoiceConfig;
use crate::error::BrainError;
/// Pure-Rust local ASR. Phase 1 ships a deterministic engine plus a trait
/// ready for `ort` / `whisper-rs` without any Python runtime.
pub trait LocalAsr: Send {
    fn transcribe(&mut self, pcm16_16khz: &[i16]) -> Result<String, BrainError>;
    fn engine_id(&self) -> &str;
}

/// Offline fixture used by tests and `fake:demo`.
#[derive(Debug, Default)]
pub struct FixtureAsr {
    pub transcript: String,
}

impl LocalAsr for FixtureAsr {
    fn transcribe(&mut self, pcm16_16khz: &[i16]) -> Result<String, BrainError> {
        if !self.transcript.is_empty() {
            return Ok(self.transcript.clone());
        }
        if pcm16_16khz.is_empty() {
            return Ok(String::new());
        }
        Ok("scroll down".into())
    }

    fn engine_id(&self) -> &str {
        "fixture"
    }
}

/// ONNX engine: models are catalogued and hash-verified. Inference binds to
/// `ort` (and optional `whisper-rs`) with no Python runtime.
pub struct OnnxAsr {
    pub model_id: String,
    pub ready: bool,
    dir: std::path::PathBuf,
    #[cfg(feature = "native-stt")]
    engine: Option<crate::asr_native::NativeEngine>,
}

impl OnnxAsr {
    pub fn from_disk(model_id: &str, model_dir: &Path) -> Self {
        let ready = model_files_ready(model_id, model_dir);
        Self {
            model_id: model_id.to_string(),
            ready,
            dir: model_dir.join(model_id.replace(':', "_")),
            #[cfg(feature = "native-stt")]
            engine: None,
        }
    }

    pub fn missing_model_error(&self) -> BrainError {
        BrainError::Provider(format!(
            "local model {} is not downloaded; run `saiva models download {}`",
            self.model_id, self.model_id
        ))
    }
}

impl LocalAsr for OnnxAsr {
    fn transcribe(&mut self, pcm16_16khz: &[i16]) -> Result<String, BrainError> {
        if !self.ready {
            return Err(self.missing_model_error());
        }
        #[cfg(feature = "native-stt")]
        {
            if self.engine.is_none() {
                self.engine = Some(crate::asr_native::NativeEngine::load(
                    &self.model_id,
                    &self.dir,
                )?);
            }
            self.engine
                .as_mut()
                .expect("engine loaded")
                .transcribe(pcm16_16khz)
        }
        #[cfg(not(feature = "native-stt"))]
        {
            let _ = pcm16_16khz;
            Err(BrainError::Provider(format!(
                "native STT is disabled; cannot run {}",
                crate::ort_runtime::route_engine(&self.model_id)
            )))
        }
    }

    fn engine_id(&self) -> &str {
        "onnx"
    }
}

/// Accept only `http(s)://127.0.0.1` and `http(s)://[::1]`. Hostnames such as
/// `localhost` are rejected so DNS cannot redirect the free local STT path.
pub fn is_loopback_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    let rest = if let Some(rest) = lower.strip_prefix("https://") {
        rest
    } else if let Some(rest) = lower.strip_prefix("http://") {
        rest
    } else {
        return false;
    };
    if rest.contains('@') {
        return false;
    }
    let hostport = rest.split(['/', '?', '#']).next().unwrap_or("");
    if let Some(inner) = hostport.strip_prefix('[') {
        let host = inner.split(']').next().unwrap_or("");
        return host == "::1";
    }
    let host = hostport.split(':').next().unwrap_or("");
    host == "127.0.0.1"
}

/// Free loopback OpenAI-compatible `/audio/transcriptions` client.
/// Only 127.0.0.1 / ::1, no redirects, no proxy, no key required.
pub struct LoopbackStt {
    pub base_url: String,
    client: reqwest::Client,
}

impl LoopbackStt {
    pub fn new(base_url: impl Into<String>) -> Result<Self, BrainError> {
        let base_url = base_url.into();
        if !is_loopback_url(&base_url) {
            return Err(BrainError::NonLoopback(base_url));
        }
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| BrainError::Provider(e.to_string()))?;
        Ok(Self { base_url, client })
    }

    pub async fn transcribe_wav(&self, wav: &[u8]) -> Result<String, BrainError> {
        post_transcriptions(&self.client, &self.base_url, wav, None).await
    }
}

/// Optional free-tier Groq Whisper adapter. Never used unless the user opts in
/// and wake-word / local-only mode is off.
pub struct GroqWhisper {
    client: reqwest::Client,
    api_key: String,
    model: String,
}

impl GroqWhisper {
    pub fn new(api_key: impl Into<String>, model: impl Into<String>) -> Result<Self, BrainError> {
        let api_key = api_key.into();
        if api_key.trim().is_empty() {
            return Err(BrainError::Provider(
                "Groq Whisper needs GROQ_API_KEY; local STT is the default".into(),
            ));
        }
        let client = reqwest::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| BrainError::Provider(e.to_string()))?;
        Ok(Self {
            client,
            api_key,
            model: model.into(),
        })
    }

    pub async fn transcribe_wav(&self, wav: &[u8]) -> Result<String, BrainError> {
        post_transcriptions(
            &self.client,
            "https://api.groq.com/openai/v1",
            wav,
            Some((&self.api_key, &self.model)),
        )
        .await
    }
}

async fn post_transcriptions(
    client: &reqwest::Client,
    base_url: &str,
    wav: &[u8],
    auth: Option<(&str, &str)>,
) -> Result<String, BrainError> {
    let url = format!("{}/audio/transcriptions", base_url.trim_end_matches('/'));
    let part = reqwest::multipart::Part::bytes(wav.to_vec())
        .file_name("speech.wav")
        .mime_str("audio/wav")
        .map_err(|e| BrainError::Provider(e.to_string()))?;
    let model = auth.map(|(_, model)| model).unwrap_or("whisper-1");
    let form = reqwest::multipart::Form::new()
        .text("model", model.to_string())
        .part("file", part);
    let mut req = client.post(&url).multipart(form);
    if let Some((key, _)) = auth {
        req = req.bearer_auth(key);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| BrainError::Provider(e.to_string()))?;
    if resp.status().is_redirection() {
        return Err(BrainError::Provider(
            "STT client refused an HTTP redirect".into(),
        ));
    }
    if !resp.status().is_success() {
        return Err(BrainError::Provider(format!(
            "transcription HTTP {}",
            resp.status()
        )));
    }
    let body: TranscribeResponse = resp
        .json()
        .await
        .map_err(|e| BrainError::Provider(e.to_string()))?;
    Ok(body.text)
}

#[derive(Debug, Deserialize)]
struct TranscribeResponse {
    text: String,
}

pub enum SttBackend {
    Local(Box<dyn LocalAsr>),
    LocalThenLoopback {
        local: Box<dyn LocalAsr>,
        loopback: LoopbackStt,
    },
    Loopback(LoopbackStt),
    Groq(GroqWhisper),
    GeminiLive,
    Cloud {
        name: String,
    },
}

impl SttBackend {
    pub fn ensure_allowed(&self, policy: VoicePolicy) -> Result<(), BrainError> {
        match self {
            SttBackend::Groq(_) | SttBackend::GeminiLive | SttBackend::Cloud { .. }
                if !policy.allows_cloud_stt() =>
            {
                Err(BrainError::CloudSttRefused)
            }
            _ => Ok(()),
        }
    }

    pub fn is_local(&self) -> bool {
        matches!(
            self,
            SttBackend::Local(_) | SttBackend::LocalThenLoopback { .. } | SttBackend::Loopback(_)
        )
    }

    pub async fn transcribe_pcm(
        &mut self,
        pcm16_16khz: &[i16],
        policy: VoicePolicy,
    ) -> Result<String, BrainError> {
        self.ensure_allowed(policy)?;
        match self {
            SttBackend::Local(asr) => asr.transcribe(pcm16_16khz),
            SttBackend::LocalThenLoopback { local, loopback } => {
                match local.transcribe(pcm16_16khz) {
                    Ok(text) => Ok(text),
                    Err(local_err) => match loopback
                        .transcribe_wav(&pcm16_to_wav(pcm16_16khz, 16_000))
                        .await
                    {
                        Ok(text) => Ok(text),
                        Err(loop_err) => Err(BrainError::Provider(format!(
                            "{local_err}. Loopback fallback also failed: {loop_err}"
                        ))),
                    },
                }
            }
            SttBackend::Loopback(client) => {
                client
                    .transcribe_wav(&pcm16_to_wav(pcm16_16khz, 16_000))
                    .await
            }
            SttBackend::Groq(client) => {
                client
                    .transcribe_wav(&pcm16_to_wav(pcm16_16khz, 16_000))
                    .await
            }
            SttBackend::GeminiLive => Err(BrainError::Provider(
                "Gemini Live is a duplex passthrough; use the Live session, not file STT".into(),
            )),
            SttBackend::Cloud { name } => Err(BrainError::Provider(format!(
                "cloud STT `{name}` is optional and not bound"
            ))),
        }
    }
}

/// Choose the free-first STT path from config. Cloud adapters are optional.
pub fn stt_from_config(voice: &VoiceConfig, model_dir: &Path) -> Result<SttBackend, BrainError> {
    let spec = voice.stt.trim();
    let policy = VoicePolicy::new(voice.wake_word, voice.local_only);
    match spec {
        "whisper-local" | "openai-stt" | "loopback" => {
            let url = voice
                .loopback_url
                .clone()
                .unwrap_or_else(|| "http://127.0.0.1:8178/v1".into());
            Ok(SttBackend::Loopback(LoopbackStt::new(url)?))
        }
        "whisper-rs" => Ok(SttBackend::Local(Box::new(
            crate::asr_whisper_rs::WhisperRsAsr::from_env()?,
        ))),
        "groq" | "groq:whisper" => {
            let backend = SttBackend::Groq(GroqWhisper::new(
                std::env::var("GROQ_API_KEY").unwrap_or_default(),
                "whisper-large-v3",
            )?);
            backend.ensure_allowed(policy)?;
            Ok(backend)
        }
        "gemini:live" | "gemini-live" => {
            let backend = SttBackend::GeminiLive;
            backend.ensure_allowed(policy)?;
            Ok(backend)
        }
        other => {
            let id = if other.is_empty() {
                "parakeet:v3"
            } else {
                other
            };
            if find_model(id).is_none() && id != "fixture" && id != "fake:demo" {
                return Err(BrainError::UnknownBinding(id.into()));
            }
            if id == "fixture" || id == "fake:demo" {
                Ok(SttBackend::Local(Box::new(FixtureAsr::default())))
            } else {
                let local = Box::new(OnnxAsr::from_disk(id, model_dir));
                if let Some(url) = voice.loopback_url.clone() {
                    Ok(SttBackend::LocalThenLoopback {
                        local,
                        loopback: LoopbackStt::new(url)?,
                    })
                } else {
                    Ok(SttBackend::Local(local))
                }
            }
        }
    }
}

/// Encode PCM16 mono as a minimal WAV container for loopback STT.
pub fn pcm16_to_wav(samples: &[i16], sample_rate: u32) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::VoiceConfig;

    #[test]
    fn loopback_rejects_remote_hosts_and_localhost_dns() {
        assert!(LoopbackStt::new("https://api.openai.com/v1").is_err());
        assert!(LoopbackStt::new("http://localhost:8178/v1").is_err());
        assert!(LoopbackStt::new("http://127.0.0.1:8178/v1").is_ok());
        assert!(LoopbackStt::new("http://[::1]:8178/v1").is_ok());
        assert!(!is_loopback_url("http://127.0.0.1.example/v1"));
    }

    #[test]
    fn wake_word_refuses_cloud_stt() {
        let cloud = SttBackend::Cloud {
            name: "groq".into(),
        };
        let policy = VoicePolicy::new(true, false);
        assert!(matches!(
            cloud.ensure_allowed(policy),
            Err(BrainError::CloudSttRefused)
        ));
        let local = SttBackend::Local(Box::new(FixtureAsr::default()));
        assert!(local.ensure_allowed(policy).is_ok());
        assert!(matches!(
            SttBackend::GeminiLive.ensure_allowed(policy),
            Err(BrainError::CloudSttRefused)
        ));
    }

    #[test]
    fn default_config_selects_local_parakeet() {
        let backend =
            stt_from_config(&VoiceConfig::default(), Path::new("/tmp/saiva-missing")).unwrap();
        assert!(backend.is_local());
        match backend {
            SttBackend::LocalThenLoopback { local, .. } => assert_eq!(local.engine_id(), "onnx"),
            SttBackend::Local(asr) => assert_eq!(asr.engine_id(), "onnx"),
            _ => panic!("expected local ONNX"),
        }
    }

    #[test]
    fn missing_local_model_asks_for_download() {
        let mut asr = OnnxAsr::from_disk("parakeet:v3", Path::new("/tmp/saiva-missing-models"));
        assert!(!asr.ready);
        let err = asr.transcribe(&[1, 2, 3]).unwrap_err().to_string();
        assert!(err.contains("saiva models download parakeet:v3"));
    }

    #[test]
    fn routes_whisper_and_canary_to_onnx() {
        for id in ["whisper:small", "whisper:turbo", "canary:180m-flash"] {
            let backend = stt_from_config(
                &VoiceConfig {
                    stt: id.into(),
                    loopback_url: None,
                    ..VoiceConfig::default()
                },
                Path::new("/tmp/saiva-missing"),
            )
            .unwrap();
            match backend {
                SttBackend::Local(asr) => assert_eq!(asr.engine_id(), "onnx"),
                _ => panic!("expected local ONNX for {id}"),
            }
        }
    }
}
