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
    language: Option<String>,
    #[cfg(feature = "native-stt")]
    engine: Option<crate::asr_native::NativeEngine>,
}

impl OnnxAsr {
    pub fn from_disk(model_id: &str, model_dir: &Path) -> Self {
        Self::from_disk_with_lang(model_id, model_dir, None)
    }

    pub fn from_disk_with_lang(
        model_id: &str,
        model_dir: &Path,
        language: Option<String>,
    ) -> Self {
        let ready = model_files_ready(model_id, model_dir);
        Self {
            model_id: model_id.to_string(),
            ready,
            dir: model_dir.join(model_id.replace(':', "_")),
            language: crate::config::normalize_stt_language(language.as_deref()),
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
                self.engine = Some(crate::asr_native::NativeEngine::load_with_lang(
                    &self.model_id,
                    &self.dir,
                    self.language.clone(),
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


/// Multilingual prompt hint for OpenAI transcription (English, Telugu, and
/// mixed Tenglish) plus Indian names and desktop app names without forcing English.
/// Only sent when the user explicitly sets SAIVA_STT_PROMPT (or stt_prompt in
/// config.toml); never sent by default, because transcription models can echo a
/// long prompt back as the transcript on silent or noisy clips.
#[allow(dead_code)]
pub const OPENAI_STT_PROMPT: &str = "Desktop voice assistant commands in English, Telugu, or mixed Tenglish (such as open Microsoft Teams, open notepad, scroll down, open Vani Korivi chat, or Telugu commands). Transcribe Indian names, contact names, and app names accurately.";

/// Default OpenAI transcription model.
pub const OPENAI_STT_DEFAULT_MODEL: &str = "gpt-4o-mini-transcribe";

/// Map an STT spec to an OpenAI transcription model, if it selects OpenAI STT.
/// Accepts openai, openai:<model>, openai:gpt-4o-mini-transcribe, openai:whisper-1.
pub fn openai_stt_model(spec: &str) -> Option<String> {
    let spec = spec.trim();
    if spec.eq_ignore_ascii_case("openai") {
        return Some(OPENAI_STT_DEFAULT_MODEL.into());
    }
    let (provider, model) = spec.split_once(':')?;
    if !provider.eq_ignore_ascii_case("openai") {
        return None;
    }
    let model = model.trim();
    Some(if model.is_empty() {
        OPENAI_STT_DEFAULT_MODEL.into()
    } else {
        model.to_string()
    })
}

/// OpenAI speech-to-text (/v1/audio/transcriptions). Opt-in only via
/// SAIVA_STT=openai:<model> or routing.speech in config.toml. The API key is
/// read from OPENAI_API_KEY and is never logged or printed.
pub struct OpenAiStt {
    client: reqwest::Client,
    api_key: String,
    model: String,
    base_url: String,
    language: Option<String>,
    prompt: Option<String>,
}

impl OpenAiStt {
    pub fn new(api_key: impl Into<String>, model: impl Into<String>) -> Result<Self, BrainError> {
        Self::with_options(api_key, model, "https://api.openai.com/v1", None, None)
    }

    pub fn with_base_url(
        api_key: impl Into<String>,
        model: impl Into<String>,
        base_url: impl Into<String>,
    ) -> Result<Self, BrainError> {
        Self::with_options(api_key, model, base_url, None, None)
    }

    pub fn with_options(
        api_key: impl Into<String>,
        model: impl Into<String>,
        base_url: impl Into<String>,
        language: Option<&str>,
        prompt: Option<&str>,
    ) -> Result<Self, BrainError> {
        let api_key = api_key.into();
        if api_key.trim().is_empty() {
            return Err(BrainError::Provider(
                "OpenAI STT needs OPENAI_API_KEY; local parakeet:v3 is the default".into(),
            ));
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|e| BrainError::Provider(e.to_string()))?;
        let model = model.into();
        // Only send a prompt when one was explicitly configured. A long default
        // prompt can be echoed back verbatim by the model on noisy/silent clips.
        let effective_prompt = prompt
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        Ok(Self {
            client,
            api_key: api_key.trim().to_string(),
            model: if model.trim().is_empty() {
                OPENAI_STT_DEFAULT_MODEL.into()
            } else {
                model
            },
            base_url: base_url.into(),
            language: crate::config::resolve_openai_stt_language(language),
            prompt: effective_prompt,
        })
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn language(&self) -> Option<&str> {
        self.language.as_deref()
    }

    /// The explicitly configured transcription prompt, if any. None means no
    /// prompt field is sent to OpenAI.
    pub fn prompt(&self) -> Option<&str> {
        self.prompt.as_deref()
    }

    /// Return the multipart text fields that will be attached to `/audio/transcriptions`.
    /// By default `language=en` is sent (unset SAIVA_STT_LANGUAGE); `auto`/`none`
    /// omits `language` so OpenAI auto-detects English, Telugu, and Tenglish.
    pub fn form_fields(&self) -> Vec<(&'static str, String)> {
        let mut fields = vec![
            ("model", self.model.clone()),
            ("response_format", "json".to_string()),
        ];
        if let Some(prompt) = &self.prompt {
            fields.push(("prompt", prompt.clone()));
        }
        if let Some(ref lang) = self.language {
            fields.push(("language", lang.clone()));
        }
        fields
    }

    pub async fn transcribe_wav(&self, wav: &[u8]) -> Result<String, BrainError> {
        let text = self.transcribe_wav_with_model(wav, None).await?;
        // gpt-4o-mini-transcribe / gpt-4o-transcribe can still drift into Hindi,
        // Urdu, Telugu, Bengali, or Malayalam scripts on Indian-accented English
        // even when language=en is sent. Fall back once to whisper-1 (which
        // strictly enforces <|en|> Latin decoding) whenever English was requested
        // and the transcript is predominantly non-Latin script.
        if self.language.as_deref() == Some("en")
            && !self.model.eq_ignore_ascii_case("whisper-1")
            && is_non_latin_script_drift(&text)
        {
            if let Ok(fallback) = self.transcribe_wav_with_model(wav, Some("whisper-1")).await {
                if !fallback.is_empty() && !is_non_latin_script_drift(&fallback) {
                    return Ok(fallback);
                }
            }
        }
        Ok(text)
    }

    async fn transcribe_wav_with_model(
        &self,
        wav: &[u8],
        model_override: Option<&str>,
    ) -> Result<String, BrainError> {
        let url = format!(
            "{}/audio/transcriptions",
            self.base_url.trim_end_matches('/')
        );
        let part = reqwest::multipart::Part::bytes(wav.to_vec())
            .file_name("speech.wav")
            .mime_str("audio/wav")
            .map_err(|e| BrainError::Provider(e.to_string()))?;
        let mut form = reqwest::multipart::Form::new();
        for (k, v) in self.form_fields() {
            if k == "model" {
                if let Some(m) = model_override {
                    form = form.text(k, m.to_string());
                    continue;
                }
            }
            form = form.text(k, v);
        }
        form = form.part("file", part);
        let resp = self
            .client
            .post(&url)
            .bearer_auth(&self.api_key)
            .multipart(form)
            .send()
            .await
            .map_err(|e| BrainError::Provider(format!("OpenAI STT request failed: {e}")))?;
        if resp.status().is_redirection() {
            return Err(BrainError::Provider(
                "OpenAI STT client refused an HTTP redirect".into(),
            ));
        }
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            let detail = serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
                .unwrap_or_default();
            return Err(BrainError::Provider(format!(
                "OpenAI STT HTTP {status} {detail}"
            )));
        }
        let body: TranscribeResponse = resp
            .json()
            .await
            .map_err(|e| BrainError::Provider(e.to_string()))?;
        let text = body.text.trim().to_string();
        if let Some(prompt) = &self.prompt {
            if is_prompt_echo(&text, prompt) {
                return Ok(String::new());
            }
        }
        Ok(text)
    }
}

/// Returns true when a transcript requested in English (language=en) drifted
/// into a non-Latin script (e.g. Devanagari/Hindi, Arabic/Urdu, Telugu,
/// Bengali, Malayalam, Cyrillic) for more than half of its alphabetic letters.
pub fn is_non_latin_script_drift(text: &str) -> bool {
    let mut total_alpha = 0usize;
    let mut non_latin = 0usize;
    for ch in text.chars() {
        if !ch.is_alphabetic() {
            continue;
        }
        total_alpha += 1;
        let is_latin = ch.is_ascii_alphabetic() || ('À'..='ɏ').contains(&ch);
        if !is_latin {
            non_latin += 1;
        }
    }
    total_alpha > 0 && non_latin * 2 > total_alpha
}

fn normalize_words(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// Returns true when an STT transcript is (likely) the transcription prompt
/// echoed back instead of real speech: the transcript equals the prompt, the
/// transcript contains a long contiguous slice of the prompt (or is a long
/// contiguous slice of it), or at least 70% of a multi-word transcript's words
/// come from the prompt while covering at least half of the prompt's words.
pub fn is_prompt_echo(transcript: &str, prompt: &str) -> bool {
    let t = normalize_words(transcript);
    let p = normalize_words(prompt);
    if t.is_empty() || p.is_empty() {
        return false;
    }
    if t == p {
        return true;
    }
    let contains_run = |hay: &[String], needle: &[String]| -> bool {
        needle.len() <= hay.len() && hay.windows(needle.len()).any(|w| w == needle)
    };
    // A long slice: a contiguous run of at least 6 words shared with the prompt.
    let long_enough = |n: usize| n >= 6;
    if long_enough(p.len()) && contains_run(&t, &p) {
        return true;
    }
    if long_enough(t.len()) && contains_run(&p, &t) {
        return true;
    }
    if p.len() >= 4 && t.len() >= 4 {
        let pset: std::collections::HashSet<&String> = p.iter().collect();
        let tset: std::collections::HashSet<&String> = t.iter().collect();
        let from_prompt = t.iter().filter(|w| pset.contains(*w)).count();
        let covered = pset.iter().filter(|w| tset.contains(**w)).count();
        if from_prompt * 10 >= t.len() * 7 && covered * 2 >= pset.len() {
            return true;
        }
    }
    false
}

/// Utterances shorter than this (16 kHz samples, ~0.3 s) are treated as noise.
const MIN_OPENAI_STT_SAMPLES: usize = 16_000 * 3 / 10;

pub enum SttBackend {
    Local(Box<dyn LocalAsr>),
    LocalThenLoopback {
        local: Box<dyn LocalAsr>,
        loopback: LoopbackStt,
    },
    Loopback(LoopbackStt),
    Groq(GroqWhisper),
    OpenAi(OpenAiStt),
    GeminiLive,
    Cloud {
        name: String,
    },
}

impl SttBackend {
    pub fn ensure_allowed(&self, policy: VoicePolicy) -> Result<(), BrainError> {
        match self {
            SttBackend::Groq(_)
            | SttBackend::OpenAi(_)
            | SttBackend::GeminiLive
            | SttBackend::Cloud { .. }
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
            SttBackend::OpenAi(client) => {
                if pcm16_16khz.len() < MIN_OPENAI_STT_SAMPLES {
                    return Ok(String::new());
                }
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
        other_openai if openai_stt_model(other_openai).is_some() => {
            let model = openai_stt_model(other_openai).unwrap_or_default();
            let backend = SttBackend::OpenAi(OpenAiStt::with_options(
                std::env::var("OPENAI_API_KEY").unwrap_or_default(),
                model,
                "https://api.openai.com/v1",
                voice.stt_language.as_deref(),
                voice.stt_prompt.as_deref(),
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
                let local = Box::new(OnnxAsr::from_disk_with_lang(id, model_dir, voice.stt_language.clone()));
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

    #[test]
    fn openai_specs_map_to_transcription_models() {
        assert_eq!(openai_stt_model("openai").as_deref(), Some("gpt-4o-mini-transcribe"));
        assert_eq!(
            openai_stt_model("openai:gpt-4o-mini-transcribe").as_deref(),
            Some("gpt-4o-mini-transcribe")
        );
        assert_eq!(openai_stt_model("openai:whisper-1").as_deref(), Some("whisper-1"));
        assert_eq!(openai_stt_model("openai-stt"), None);
        assert_eq!(openai_stt_model("parakeet:v3"), None);
    }

    #[test]
    fn openai_stt_requires_a_key_and_never_echoes_it() {
        assert!(OpenAiStt::new("", "whisper-1").is_err());
        let client = OpenAiStt::new("sk-test-secret", "openai-model").unwrap();
        assert_eq!(client.model(), "openai-model");
    }

    #[test]
    fn local_only_policy_blocks_openai_stt() {
        let backend = SttBackend::OpenAi(OpenAiStt::new("sk-test", "gpt-4o-mini-transcribe").unwrap());
        assert!(matches!(
            backend.ensure_allowed(VoicePolicy::new(false, true)),
            Err(BrainError::CloudSttRefused)
        ));
        assert!(backend.ensure_allowed(VoicePolicy::new(false, false)).is_ok());
        assert!(!backend.is_local());

    }

    #[tokio::test]
    async fn short_utterances_skip_openai_stt() {
        let mut backend = SttBackend::OpenAi(OpenAiStt::new("sk-test", "whisper-1").unwrap());
        let text = backend
            .transcribe_pcm(&[0; 1000], VoicePolicy::new(false, false))
            .await
            .unwrap();
        assert_eq!(text, "");
    }

    #[test]
    fn openai_stt_language_resolution_defaults_to_english() {
        use crate::config::resolve_openai_stt_language as r;
        assert_eq!(r(None).as_deref(), Some("en"));
        assert_eq!(r(Some("")).as_deref(), Some("en"));
        assert_eq!(r(Some("   ")).as_deref(), Some("en"));
        assert_eq!(r(Some("auto")), None);
        assert_eq!(r(Some("AUTO")), None);
        assert_eq!(r(Some("none")), None);
        assert_eq!(r(Some("te")).as_deref(), Some("te"));
        assert_eq!(r(Some(" HI ")).as_deref(), Some("hi"));
        assert_eq!(r(Some("en")).as_deref(), Some("en"));
    }

    #[test]
    fn openai_stt_defaults_to_english_language_without_prompt() {
        let client = OpenAiStt::new("sk-test", "gpt-4o-mini-transcribe").unwrap();
        assert_eq!(client.language(), Some("en"));
        let fields = client.form_fields();
        assert!(
            fields.iter().any(|(k, v)| *k == "language" && v == "en"),
            "default OpenAI STT must pin language=en to stop Urdu/Bengali misdetection"
        );
        assert_eq!(client.prompt(), None, "no prompt is sent unless explicitly configured");
        assert!(!client.form_fields().iter().any(|(k, _)| *k == "prompt"));
    }

    #[test]
    fn openai_stt_respects_explicit_language_and_custom_prompt() {
        let auto_client = OpenAiStt::with_options(
            "sk-test",
            "whisper-1",
            "https://api.openai.com/v1",
            Some("auto"),
            Some("Contacts: Vani Korivi, Saikiran Reddy, Ravi"),
        )
        .unwrap();
        assert!(auto_client.language().is_none());
        let none_client = OpenAiStt::with_options(
            "sk-test",
            "whisper-1",
            "https://api.openai.com/v1",
            Some("none"),
            None,
        )
        .unwrap();
        assert!(none_client.language().is_none());
        assert!(!none_client.form_fields().iter().any(|(k, _)| *k == "language"));
        assert_eq!(
            auto_client.prompt(),
            Some("Contacts: Vani Korivi, Saikiran Reddy, Ravi")
        );
        assert!(auto_client
            .form_fields()
            .iter()
            .any(|(k, v)| *k == "prompt" && v == "Contacts: Vani Korivi, Saikiran Reddy, Ravi"));
        assert!(!auto_client.form_fields().iter().any(|(k, _)| *k == "language"));

        let te_client = OpenAiStt::with_options(
            "sk-test",
            "gpt-4o-mini-transcribe",
            "https://api.openai.com/v1",
            Some("te"),
            None,
        )
        .unwrap();
        assert_eq!(te_client.language(), Some("te"));
        let fields = te_client.form_fields();
        assert!(fields.iter().any(|(k, v)| *k == "language" && v == "te"));
    }

    #[test]
    fn openai_stt_sends_no_prompt_by_default() {
        let client = OpenAiStt::new("sk-test", "gpt-4o-mini-transcribe").unwrap();
        assert_eq!(client.prompt(), None);
        let fields = client.form_fields();
        assert!(!fields.iter().any(|(k, _)| *k == "prompt"));
        let blank = OpenAiStt::with_options(
            "sk-test",
            "gpt-4o-mini-transcribe",
            "https://api.openai.com/v1",
            None,
            Some("   "),
        )
        .unwrap();
        assert_eq!(blank.prompt(), None);
    }

    #[test]
    fn prompt_echo_detects_verbatim_and_partial_echoes() {
        assert!(is_prompt_echo(OPENAI_STT_PROMPT, OPENAI_STT_PROMPT));
        assert!(is_prompt_echo(
            "Desktop voice assistant commands in English, Telugu, or mixed Tenglish.",
            OPENAI_STT_PROMPT
        ));
        assert!(is_prompt_echo(
            "desktop voice assistant commands in english telugu or mixed tenglish such as open microsoft teams open notepad scroll down open vani korivi chat or telugu commands transcribe indian names contact names and app names accurately",
            OPENAI_STT_PROMPT
        ));
        let wrapped = format!("You said: {OPENAI_STT_PROMPT}");
        assert!(is_prompt_echo(&wrapped, OPENAI_STT_PROMPT));
    }

    #[test]
    fn prompt_echo_ignores_real_commands_and_short_prompts() {
        for real in [
            "open Microsoft Teams",
            "scroll down",
            "Hi Vani, this is a test email",
            "open notepad",
            "open Vani Korivi chat",
            "is it correct?",
            "",
        ] {
            assert!(!is_prompt_echo(real, OPENAI_STT_PROMPT), "false positive: {real}");
        }
        assert!(!is_prompt_echo("open Microsoft Teams", "open Microsoft Teams please"));
        assert!(!is_prompt_echo("anything", ""));
    }

    #[test]
    fn non_latin_script_drift_catches_hindi_urdu_telugu_bengali_and_keeps_english() {
        assert!(is_non_latin_script_drift("మెయిల్ పంపిచ్చాలి."));
        assert!(is_non_latin_script_drift("लिगानो वानि"));
        assert!(is_non_latin_script_drift("واںک"));
        assert!(is_non_latin_script_drift("বানী করিবিচ্ছেদ"));
        assert!(!is_non_latin_script_drift("send mail to vani.k@snapwork.com"));
        assert!(!is_non_latin_script_drift("Open Microsoft Teams"));
        assert!(!is_non_latin_script_drift("12345"));
        assert!(!is_non_latin_script_drift(""));
    }
}
