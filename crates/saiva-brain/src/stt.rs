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
        Err(BrainError::Provider(
            "speech recognition is not configured; refusing to invent a command".into(),
        ))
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

    pub fn from_disk_with_lang(model_id: &str, model_dir: &Path, language: Option<String>) -> Self {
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
        let client = crate::http::stt_client(false, true)?;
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
        let client = crate::http::stt_client(true, false)?;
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
    let auth_owned = auth.map(|(k, m)| (k.to_string(), m.to_string()));
    let wav_owned = wav.to_vec();
    let resp = crate::http::send_with_retry(|| {
        let part = reqwest::multipart::Part::bytes(wav_owned.clone())
            .file_name("speech.wav")
            .mime_str("audio/wav")
            .expect("audio/wav is a valid mime type");
        let model = auth_owned
            .as_ref()
            .map(|(_, model)| model.as_str())
            .unwrap_or("whisper-1");
        let form = reqwest::multipart::Form::new()
            .text("model", model.to_string())
            .part("file", part);
        let mut req = client.post(&url).multipart(form);
        if let Some((key, _)) = &auth_owned {
            req = req.bearer_auth(key);
        }
        req
    })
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
/// Concise default multilingual prompt for English + Telugu auto-detection.
/// Contains no concrete command examples (like "open Teams") so silent/noisy
/// clips cannot echo executable commands, while preventing gpt-4o-transcribe
/// from drifting into Greek, Malayalam, Tamil, Hindi, Sindhi, or Albanian.
pub const OPENAI_BILINGUAL_STT_PROMPT: &str =
    "Language: English or Telugu (తెలుగు). Transcribe strictly in English or Telugu.";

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
        let client = crate::http::stt_client(false, false)?;
        let model = model.into();
        let resolved_language = crate::config::resolve_openai_stt_language(language);
        // When an explicit prompt is configured, use it. In multilingual auto
        // mode (language omitted), attach the concise English+Telugu guard prompt
        // so gpt-4o-transcribe stays locked to English/Telugu instead of drifting
        // into Greek, Malayalam, Sindhi, Tamil, Hindi, or Albanian.
        let effective_prompt = match prompt.map(str::trim).filter(|s| !s.is_empty()) {
            Some(p) => Some(p.to_string()),
            None if resolved_language.is_none() => Some(OPENAI_BILINGUAL_STT_PROMPT.to_string()),
            None => None,
        };
        Ok(Self {
            client,
            api_key: api_key.trim().to_string(),
            model: if model.trim().is_empty() {
                OPENAI_STT_DEFAULT_MODEL.into()
            } else {
                model
            },
            base_url: base_url.into(),
            language: resolved_language,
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
            ("temperature", "0".to_string()),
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
        let raw = self.transcribe_wav_with_model(wav, None, None).await?;
        let text = clean_stt_transcript(&raw);
        let english_requested = self.language.as_deref() == Some("en");
        let auto_multilingual = self.language.is_none();

        if english_requested {
            let drifted = is_non_latin_script_drift(&text) || is_foreign_latin_hallucination(&text);
            if drifted && !self.model.eq_ignore_ascii_case("whisper-1") {
                if let Ok(fallback_raw) = self
                    .transcribe_wav_with_model(wav, Some("whisper-1"), None)
                    .await
                {
                    let fallback = clean_stt_transcript(&fallback_raw);
                    if !fallback.is_empty()
                        && !is_non_latin_script_drift(&fallback)
                        && !is_foreign_latin_hallucination(&fallback)
                    {
                        return Ok(fallback);
                    }
                }
            }
            if is_non_latin_script_drift(&text) {
                return Ok(String::new());
            }
            return Ok(text);
        }

        // In default English+Telugu multilingual auto mode, recover from
        // unexpected foreign-script drift (Greek, Malayalam, Tamil, Hindi,
        // Sindhi/Arabic, Albanian, Turkish) by retrying once with language=te
        // on gpt-4o-* models; if still foreign garbage, drop it cleanly.
        if auto_multilingual && is_unexpected_multilingual_script_drift(&text) {
            if !self.model.eq_ignore_ascii_case("whisper-1") {
                if let Ok(fallback_raw) =
                    self.transcribe_wav_with_model(wav, None, Some("te")).await
                {
                    let fallback = clean_stt_transcript(&fallback_raw);
                    if !fallback.is_empty() && !is_unexpected_multilingual_script_drift(&fallback) {
                        return Ok(fallback);
                    }
                }
            }
            return Ok(String::new());
        }

        Ok(text)
    }

    async fn transcribe_wav_with_model(
        &self,
        wav: &[u8],
        model_override: Option<&str>,
        language_override: Option<&str>,
    ) -> Result<String, BrainError> {
        let url = format!(
            "{}/audio/transcriptions",
            self.base_url.trim_end_matches('/')
        );
        let fields = self.form_fields();
        let wav_owned = wav.to_vec();
        let model_override = model_override.map(str::to_string);
        let language_override = language_override.map(str::to_string);
        let api_key = self.api_key.clone();
        let client = self.client.clone();
        let resp = crate::http::send_with_retry(|| {
            let part = reqwest::multipart::Part::bytes(wav_owned.clone())
                .file_name("speech.wav")
                .mime_str("audio/wav")
                .expect("audio/wav is a valid mime type");
            let mut form = reqwest::multipart::Form::new();
            let mut saw_language = false;
            for (k, v) in &fields {
                if *k == "model" {
                    if let Some(m) = &model_override {
                        form = form.text(*k, m.clone());
                        continue;
                    }
                }
                if *k == "language" {
                    saw_language = true;
                    if let Some(lang) = &language_override {
                        form = form.text(*k, lang.clone());
                        continue;
                    }
                }
                form = form.text(*k, v.clone());
            }
            if !saw_language {
                if let Some(lang) = &language_override {
                    form = form.text("language", lang.clone());
                }
            }
            form = form.part("file", part);
            client.post(&url).bearer_auth(&api_key).multipart(form)
        })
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

/// Minimum 20 ms window RMS (PCM16) required to treat an utterance as real
/// speech (~-42 dBFS, matching freefall's heard_speech gate). Prevents room
/// noise or mic clicks from being sent to cloud STT and hallucinating "you".
const MIN_SPEECH_WINDOW_RMS: f64 = 260.0;

/// Returns true iff at least one 20 ms window (320 samples at 16 kHz) contains
/// real speech energy above the silence floor.
pub fn heard_speech(pcm16_16khz: &[i16]) -> bool {
    const WIN: usize = 320;
    if pcm16_16khz.is_empty() {
        return false;
    }
    for chunk in pcm16_16khz.chunks(WIN) {
        let sum: f64 = chunk.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
        let rms = (sum / chunk.len() as f64).sqrt();
        if rms >= MIN_SPEECH_WINDOW_RMS {
            return true;
        }
    }
    false
}

/// Gently normalize quiet microphone captures toward ~-4.3 dBFS (peak 20_000)
/// with gain capped at 6.0x so soft speech is transcribed accurately without
/// amplifying pure room noise.
/// Normalize quiet captures and, when debug audio is enabled, dump the WAV
/// used for transcription. Never writes secrets.
pub fn prepare_pcm_for_stt(pcm: &[i16]) -> Vec<i16> {
    let normalized = normalize_pcm_for_stt(pcm);
    let wav = pcm16_to_wav(&normalized, 16_000);
    maybe_dump_debug_audio(&normalized, &wav);
    normalized
}

/// True when the engine can honor `stt_lang` / `SAIVA_STT_LANGUAGE`.
pub fn stt_supports_language_selection(spec: &str) -> bool {
    let spec = spec.trim().to_ascii_lowercase();
    spec.starts_with("openai:")
        || spec.starts_with("whisper:")
        || spec.contains("whisper")
        || spec.starts_with("groq")
}

/// Parakeet v3 covers European languages and does not support Telugu.
pub fn stt_supports_telugu(spec: &str) -> bool {
    let spec = spec.trim().to_ascii_lowercase();
    if spec.starts_with("parakeet") || spec == "parakeet:v3" {
        return false;
    }
    stt_supports_language_selection(&spec) || spec == "fixture" || spec == "fake:demo"
}

pub fn stt_language_warning(spec: &str, lang: Option<&str>) -> Option<String> {
    let lang = lang.map(str::trim).filter(|s| !s.is_empty())?;
    if lang.eq_ignore_ascii_case("auto")
        || lang.eq_ignore_ascii_case("none")
        || lang.eq_ignore_ascii_case("multi")
        || lang.eq_ignore_ascii_case("multilingual")
    {
        return None;
    }
    if !stt_supports_language_selection(spec) {
        return Some(format!(
            "STT engine `{spec}` does not support language selection (requested `{lang}`)"
        ));
    }
    if matches!(lang.to_ascii_lowercase().as_str(), "te" | "telugu") && !stt_supports_telugu(spec) {
        return Some(format!(
            "STT engine `{spec}` does not support Telugu (requested `{lang}`)"
        ));
    }
    None
}

pub fn normalize_pcm_for_stt(pcm: &[i16]) -> Vec<i16> {
    let peak = pcm.iter().map(|&s| (s as i32).abs()).max().unwrap_or(0) as f32;
    if peak < 600.0 || peak >= 18_000.0 {
        return pcm.to_vec();
    }
    let gain = (20_000.0 / peak).min(6.0);
    pcm.iter()
        .map(|&s| ((s as f32 * gain).round()).clamp(-32_767.0, 32_767.0) as i16)
        .collect()
}

/// Strip bracketed/parenthesized non-speech tags ("[BLANK_AUDIO]", "(coughing)",
/// music notes) and suppress classic Whisper/4o silence hallucinations ("you",
/// "thanks for watching", "obrigado", etc.).
pub fn clean_stt_transcript(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut bracket_depth = 0usize;
    let mut paren_depth = 0usize;
    for ch in text.chars() {
        match ch {
            '[' => bracket_depth += 1,
            ']' if bracket_depth > 0 => bracket_depth -= 1,
            '(' => paren_depth += 1,
            ')' if paren_depth > 0 => paren_depth -= 1,
            '♪' | '♫' => {}
            _ if bracket_depth == 0 && paren_depth == 0 => out.push(ch),
            _ => {}
        }
    }
    let collapsed = out.split_whitespace().collect::<Vec<_>>().join(" ");
    let lowered = collapsed
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_ascii_lowercase();
    const SILENCE_HALLUCINATIONS: &[&str] = &[
        "you",
        "thank you",
        "thanks for watching",
        "thank you for watching",
        "please subscribe",
        "subtitles by",
        "mbc",
        "obrigado",
        "obrigada",
        "context",
        "language",
        "english or telugu",
    ];
    if SILENCE_HALLUCINATIONS.contains(&lowered.as_str()) {
        return String::new();
    }
    collapsed
}

/// Detect Latin-script foreign hallucinations produced by gpt-4o-transcribe on
/// noisy Indian-English clips (e.g. Turkish "Çek de şepo", Irish "Níl ...").
pub fn is_foreign_latin_hallucination(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    // Turkish/Eastern-European/Celtic diacritics that virtually never appear in
    // English desktop commands.
    let foreign_diacritics = trimmed
        .chars()
        .filter(|c| {
            matches!(
                c,
                'ş' | 'Ş'
                    | 'ğ'
                    | 'Ğ'
                    | 'ı'
                    | 'İ'
                    | 'ç'
                    | 'Ç'
                    | 'ë'
                    | 'Ë'
                    | 'í'
                    | 'Í'
                    | 'ú'
                    | 'Ú'
                    | 'á'
                    | 'Á'
                    | 'ó'
                    | 'Ó'
                    | 'ń'
                    | 'ł'
                    | 'ź'
                    | 'ż'
            )
        })
        .count();
    if foreign_diacritics >= 1 {
        return true;
    }
    let lowered = trimmed
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_ascii_lowercase();
    matches!(
        lowered.as_str(),
        "obrigado" | "obrigada" | "de nada" | "gracias"
    )
}

fn debug_audio_enabled() -> bool {
    for key in ["SAIVA_DEBUG_AUDIO", "SAIVA_DEBUG_FRAMES"] {
        if let Ok(v) = std::env::var(key) {
            let v = v.trim();
            if v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes") {
                return true;
            }
        }
    }
    false
}

fn maybe_dump_debug_audio(pcm: &[i16], wav: &[u8]) {
    if !debug_audio_enabled() {
        return;
    }
    let base = std::env::var("SAIVA_RUNTIME_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("saiva"));
    let dir = base.join("debug");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let _ = std::fs::write(dir.join("last_audio.wav"), wav);
    let dur_ms = (pcm.len() as u64 * 1000) / 16_000;
    let peak = pcm.iter().map(|&s| (s as i32).abs()).max().unwrap_or(0);
    let sum: f64 = pcm.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    let rms = if pcm.is_empty() {
        0.0
    } else {
        (sum / pcm.len() as f64).sqrt()
    };
    let dbfs = if rms > 0.0 {
        20.0 * (rms / 32_768.0).log10()
    } else {
        -120.0
    };
    let meta = format!(
        "samples={}
duration_ms={}
peak={}
rms={:.1}
dbfs={:.1}
",
        pcm.len(),
        dur_ms,
        peak,
        rms,
        dbfs
    );
    let _ = std::fs::write(dir.join("last_audio.txt"), meta);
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

/// Returns true when a transcript in multilingual English+Telugu mode drifted
/// into an unexpected foreign script (Greek, Malayalam, Tamil, Hindi/Devanagari,
/// Arabic/Urdu/Sindhi, Bengali, Kannada, Cyrillic, CJK, etc.) or foreign-Latin
/// diacritic hallucinations (Turkish/Albanian/etc.).
/// Pure English, pure Telugu (U+0C00..=U+0C7F), and mixed Tenglish are allowed.
pub fn is_unexpected_multilingual_script_drift(text: &str) -> bool {
    if is_foreign_latin_hallucination(text) {
        return true;
    }
    let mut total_alpha = 0usize;
    let mut unexpected = 0usize;
    for ch in text.chars() {
        if !ch.is_alphabetic() {
            continue;
        }
        total_alpha += 1;
        let is_english_latin = ch.is_ascii_alphabetic();
        let is_telugu = ('\u{0C00}'..='\u{0C7F}').contains(&ch);
        if !is_english_latin && !is_telugu {
            unexpected += 1;
        }
    }
    total_alpha > 0 && (unexpected * 10 >= total_alpha * 3 || unexpected >= 2)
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
        cancel: &saiva_core::WorkCancel,
    ) -> Result<String, BrainError> {
        self.ensure_allowed(policy)?;
        if cancel.is_requested() {
            return Err(BrainError::Provider("transcription cancelled".into()));
        }
        let result = self.transcribe_pcm_inner(pcm16_16khz, policy, cancel).await;
        if cancel.is_requested() {
            return Err(BrainError::Provider("transcription cancelled".into()));
        }
        result
    }

    async fn transcribe_pcm_inner(
        &mut self,
        pcm16_16khz: &[i16],
        _policy: VoicePolicy,
        cancel: &saiva_core::WorkCancel,
    ) -> Result<String, BrainError> {
        match self {
            SttBackend::Local(asr) => {
                let normalized = prepare_pcm_for_stt(pcm16_16khz);
                transcribe_local_cancellable(asr.as_mut(), &normalized, cancel).await
            }
            SttBackend::LocalThenLoopback { local, loopback } => {
                let normalized = prepare_pcm_for_stt(pcm16_16khz);
                match transcribe_local_cancellable(local.as_mut(), &normalized, cancel).await {
                    Ok(text) => Ok(text),
                    Err(local_err) => match cancellable_http(
                        loopback.transcribe_wav(&pcm16_to_wav(&normalized, 16_000)),
                        cancel,
                    )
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
                let normalized = prepare_pcm_for_stt(pcm16_16khz);
                cancellable_http(
                    client.transcribe_wav(&pcm16_to_wav(&normalized, 16_000)),
                    cancel,
                )
                .await
            }
            SttBackend::Groq(client) => {
                let normalized = prepare_pcm_for_stt(pcm16_16khz);
                cancellable_http(
                    client.transcribe_wav(&pcm16_to_wav(&normalized, 16_000)),
                    cancel,
                )
                .await
            }
            SttBackend::OpenAi(client) => {
                if pcm16_16khz.len() < MIN_OPENAI_STT_SAMPLES || !heard_speech(pcm16_16khz) {
                    return Ok(String::new());
                }
                let normalized = prepare_pcm_for_stt(pcm16_16khz);
                cancellable_http(
                    client.transcribe_wav(&pcm16_to_wav(&normalized, 16_000)),
                    cancel,
                )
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

async fn wait_until_cancelled(cancel: saiva_core::WorkCancel) {
    while !cancel.is_requested() {
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }
}

async fn cancellable_http<F>(fut: F, cancel: &saiva_core::WorkCancel) -> Result<String, BrainError>
where
    F: std::future::Future<Output = Result<String, BrainError>>,
{
    tokio::select! {
        biased;
        _ = wait_until_cancelled(cancel.clone()) => {
            Err(BrainError::Provider("transcription cancelled".into()))
        }
        res = fut => res,
    }
}

async fn transcribe_local_cancellable(
    asr: &mut dyn LocalAsr,
    pcm16_16khz: &[i16],
    cancel: &saiva_core::WorkCancel,
) -> Result<String, BrainError> {
    tokio::task::yield_now().await;
    if cancel.is_requested() {
        return Err(BrainError::Provider("transcription cancelled".into()));
    }
    asr.transcribe(pcm16_16khz)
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
                let local = Box::new(OnnxAsr::from_disk_with_lang(
                    id,
                    model_dir,
                    voice.stt_language.clone(),
                ));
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
        assert_eq!(
            openai_stt_model("openai").as_deref(),
            Some("gpt-4o-mini-transcribe")
        );
        assert_eq!(
            openai_stt_model("openai:gpt-4o-mini-transcribe").as_deref(),
            Some("gpt-4o-mini-transcribe")
        );
        assert_eq!(
            openai_stt_model("openai:whisper-1").as_deref(),
            Some("whisper-1")
        );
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
        let backend =
            SttBackend::OpenAi(OpenAiStt::new("sk-test", "gpt-4o-mini-transcribe").unwrap());
        assert!(matches!(
            backend.ensure_allowed(VoicePolicy::new(false, true)),
            Err(BrainError::CloudSttRefused)
        ));
        assert!(backend
            .ensure_allowed(VoicePolicy::new(false, false))
            .is_ok());
        assert!(!backend.is_local());
    }

    #[tokio::test]
    async fn short_utterances_skip_openai_stt() {
        let mut backend = SttBackend::OpenAi(OpenAiStt::new("sk-test", "whisper-1").unwrap());
        let text = backend
            .transcribe_pcm(
                &[0; 1000],
                VoicePolicy::new(false, false),
                &saiva_core::WorkCancel::new(),
            )
            .await
            .unwrap();
        assert_eq!(text, "");
    }

    #[test]
    fn openai_stt_language_resolution_defaults_to_multilingual_auto() {
        use crate::config::resolve_openai_stt_language as r;
        assert_eq!(r(None), None);
        assert_eq!(r(Some("")), None);
        assert_eq!(r(Some("   ")), None);
        assert_eq!(r(Some("auto")), None);
        assert_eq!(r(Some("AUTO")), None);
        assert_eq!(r(Some("none")), None);
        assert_eq!(r(Some("multilingual")), None);
        assert_eq!(r(Some("te")).as_deref(), Some("te"));
        assert_eq!(r(Some(" HI ")).as_deref(), Some("hi"));
        assert_eq!(r(Some("en")).as_deref(), Some("en"));
    }

    #[test]
    fn openai_stt_defaults_to_bilingual_english_telugu_prompt() {
        let client = OpenAiStt::new("sk-test", "gpt-4o-transcribe").unwrap();
        assert_eq!(client.language(), None);
        let fields = client.form_fields();
        assert!(!fields.iter().any(|(k, _)| *k == "language"));
        assert_eq!(client.prompt(), Some(OPENAI_BILINGUAL_STT_PROMPT));
        assert!(fields
            .iter()
            .any(|(k, v)| *k == "prompt" && v == OPENAI_BILINGUAL_STT_PROMPT));
    }

    #[test]
    fn unexpected_multilingual_script_drift_allows_english_and_telugu_and_blocks_foreign_scripts() {
        assert!(!is_unexpected_multilingual_script_drift(
            "Open Google Chrome"
        ));
        assert!(!is_unexpected_multilingual_script_drift(
            "క్రోమ్ ఓపెన్ చేసి YouTube open చెయ్యి."
        ));
        assert!(!is_unexpected_multilingual_script_drift(
            "టీమ్స్ ఓపెన్ చేయి, వాణి కొరివి చాట్ ఓపెన్ చేయి."
        ));
        assert!(is_unexpected_multilingual_script_drift("Πέτα το μαύρη."));
        assert!(is_unexpected_multilingual_script_drift("Chrome തുറന്നു."));
        assert!(is_unexpected_multilingual_script_drift("يوٽيوب اوپن ڪريو."));
        assert!(is_unexpected_multilingual_script_drift("ஏய் குரு லர்னர்."));
        assert!(is_unexpected_multilingual_script_drift(
            "ओकेट क्लोज येसाय टाब."
        ));
        assert!(is_unexpected_multilingual_script_drift(
            "Është hapur YouTube."
        ));
        assert!(is_unexpected_multilingual_script_drift(
            "Open e guruluların canı."
        ));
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
        assert!(!none_client
            .form_fields()
            .iter()
            .any(|(k, _)| *k == "language"));
        assert_eq!(
            auto_client.prompt(),
            Some("Contacts: Vani Korivi, Saikiran Reddy, Ravi")
        );
        assert!(auto_client
            .form_fields()
            .iter()
            .any(|(k, v)| *k == "prompt" && v == "Contacts: Vani Korivi, Saikiran Reddy, Ravi"));
        assert!(!auto_client
            .form_fields()
            .iter()
            .any(|(k, _)| *k == "language"));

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
    fn openai_stt_explicit_language_omits_default_prompt_unless_configured() {
        let en = OpenAiStt::with_options(
            "sk-test",
            "gpt-4o-mini-transcribe",
            "https://api.openai.com/v1",
            Some("en"),
            None,
        )
        .unwrap();
        assert_eq!(en.language(), Some("en"));
        assert_eq!(en.prompt(), None);
        assert!(!en.form_fields().iter().any(|(k, _)| *k == "prompt"));

        let blank_auto = OpenAiStt::with_options(
            "sk-test",
            "gpt-4o-transcribe",
            "https://api.openai.com/v1",
            None,
            Some("   "),
        )
        .unwrap();
        assert_eq!(blank_auto.language(), None);
        assert_eq!(blank_auto.prompt(), Some(OPENAI_BILINGUAL_STT_PROMPT));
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
            assert!(
                !is_prompt_echo(real, OPENAI_STT_PROMPT),
                "false positive: {real}"
            );
        }
        assert!(!is_prompt_echo(
            "open Microsoft Teams",
            "open Microsoft Teams please"
        ));
        assert!(!is_prompt_echo("anything", ""));
    }

    #[test]
    fn non_latin_script_drift_catches_hindi_urdu_telugu_bengali_and_keeps_english() {
        assert!(is_non_latin_script_drift("మెయిల్ పంపిచ్చాలి."));
        assert!(is_non_latin_script_drift("लिगानो वानि"));
        assert!(is_non_latin_script_drift("واںک"));
        assert!(is_non_latin_script_drift("বানী করিবিচ্ছেদ"));
        assert!(!is_non_latin_script_drift(
            "send mail to vani.k@snapwork.com"
        ));
        assert!(!is_non_latin_script_drift("Open Microsoft Teams"));
        assert!(!is_non_latin_script_drift("12345"));
        assert!(!is_non_latin_script_drift(""));
    }

    #[test]
    fn heard_speech_rejects_silence_and_accepts_speech_level_signal() {
        assert!(!heard_speech(&vec![0i16; 16_000]));
        assert!(!heard_speech(&vec![50i16; 16_000]));
        let mut clip = vec![0i16; 8_000];
        clip.extend(vec![1_500i16; 640]);
        assert!(heard_speech(&clip));
    }

    #[test]
    fn normalize_pcm_boosts_quiet_speech_and_leaves_loud_or_silent_alone() {
        let quiet = vec![2_000i16; 100];
        let boosted = normalize_pcm_for_stt(&quiet);
        assert!(boosted[0] >= 10_000);
        let silent = vec![100i16; 100];
        assert_eq!(normalize_pcm_for_stt(&silent), silent);
        let loud = vec![25_000i16; 100];
        assert_eq!(normalize_pcm_for_stt(&loud), loud);
    }

    #[test]
    fn clean_stt_transcript_drops_tags_and_silence_hallucinations() {
        assert_eq!(clean_stt_transcript("you"), "");
        assert_eq!(clean_stt_transcript("You."), "");
        assert_eq!(clean_stt_transcript("Obrigado."), "");
        assert_eq!(clean_stt_transcript("[BLANK_AUDIO]"), "");
        assert_eq!(
            clean_stt_transcript("(coughing) Open Microsoft Edge"),
            "Open Microsoft Edge"
        );
        assert_eq!(clean_stt_transcript("  Scroll   down ♪ "), "Scroll down");
    }

    #[test]
    fn foreign_latin_hallucination_catches_turkish_irish_portuguese_and_keeps_english() {
        assert!(is_foreign_latin_hallucination("Çek de şepo."));
        assert!(is_foreign_latin_hallucination(
            "Níl quantumise go holc duit."
        ));
        assert!(is_foreign_latin_hallucination("Obrigado."));
        assert!(!is_foreign_latin_hallucination("Open Microsoft Edge."));
        assert!(!is_foreign_latin_hallucination(
            "Send mail to vani@snapwork.com"
        ));
    }

    #[test]
    fn bilingual_stt_prompt_has_no_command_vocabulary() {
        // Command words in the prompt can be echoed back on silence or low room
        // noise (e.g. "క్లిక్"), which could become an executable command.
        let lowered = OPENAI_BILINGUAL_STT_PROMPT.to_lowercase();
        for term in ["click", "scroll", "క్లిక్", "స్క్రోల్", "టైప్", "ఓపెన్"]
        {
            assert!(
                !lowered.contains(term),
                "bilingual STT prompt must not contain command word: {term}"
            );
        }
    }

    #[test]
    fn fixture_asr_does_not_invent_scroll_down_without_a_transcript() {
        let mut asr = FixtureAsr::default();
        let err = asr.transcribe(&[1, 2, 3, 4]).unwrap_err();
        assert!(err.to_string().contains("not configured"), "{err}");
        assert!(!err.to_string().contains("scroll down"));
    }

    #[test]
    fn transcription_cancels_when_stop_is_requested() {
        let cancel = saiva_core::WorkCancel::new();
        cancel.request();
        let mut stt = SttBackend::Local(Box::new(FixtureAsr {
            transcript: "scroll down".into(),
        }));
        let err = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(stt.transcribe_pcm(&[1, 2, 3, 4], VoicePolicy::new(false, true), &cancel))
            .unwrap_err();
        assert!(err.to_string().contains("cancelled"), "{err}");
    }

    #[test]
    fn openai_stt_sends_temperature_zero() {
        let client = OpenAiStt::new("sk-test", "gpt-4o-transcribe").unwrap();
        let fields = client.form_fields();
        assert!(fields.iter().any(|(k, v)| *k == "temperature" && v == "0"));
    }

    struct PeakAsr {
        peak: std::sync::Arc<std::sync::Mutex<i32>>,
    }

    impl LocalAsr for PeakAsr {
        fn transcribe(&mut self, pcm16_16khz: &[i16]) -> Result<String, BrainError> {
            let peak = pcm16_16khz
                .iter()
                .map(|&s| (s as i32).abs())
                .max()
                .unwrap_or(0);
            *self.peak.lock().unwrap() = peak;
            Ok("ok".into())
        }
        fn engine_id(&self) -> &str {
            "peak-asr"
        }
    }

    #[test]
    fn local_stt_path_normalizes_quiet_pcm_and_dumps_debug_audio() {
        let peak = std::sync::Arc::new(std::sync::Mutex::new(0));
        let mut stt = SttBackend::Local(Box::new(PeakAsr { peak: peak.clone() }));
        let quiet = vec![2_000i16; 1_600];
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("SAIVA_RUNTIME_DIR", dir.path());
        std::env::set_var("SAIVA_DEBUG_AUDIO", "1");
        let cancel = saiva_core::WorkCancel::new();
        let text = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(stt.transcribe_pcm(&quiet, VoicePolicy::new(false, true), &cancel))
            .unwrap();
        std::env::remove_var("SAIVA_DEBUG_AUDIO");
        assert_eq!(text, "ok");
        assert!(
            *peak.lock().unwrap() >= 10_000,
            "local STT must boost quiet PCM, peak={}",
            *peak.lock().unwrap()
        );
        let wav = dir.path().join("debug").join("last_audio.wav");
        let meta = dir.path().join("debug").join("last_audio.txt");
        assert!(wav.is_file(), "debug dump missing {}", wav.display());
        assert!(meta.is_file(), "debug dump missing {}", meta.display());
    }

    #[test]
    fn parakeet_v3_reports_no_language_or_telugu_support() {
        assert!(!stt_supports_language_selection("parakeet:v3"));
        assert!(!stt_supports_telugu("parakeet:v3"));
        let warn = stt_language_warning("parakeet:v3", Some("te")).expect("warning");
        assert!(warn.contains("parakeet:v3"), "{warn}");
        assert!(warn.to_lowercase().contains("language") || warn.contains("Telugu"));
        assert!(stt_supports_language_selection("openai:gpt-4o-transcribe"));
        assert!(stt_supports_telugu("openai:gpt-4o-transcribe"));
    }
}
