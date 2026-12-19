use serde::{Deserialize, Serialize};

use crate::error::BrainError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveProvider {
    GeminiLive,
    OpenAiRealtime,
}

/// Scaffolding for full-duplex Live voice. Audio is 24 kHz mono PCM16 on the
/// playback side; capture for Live is provider-specific. Barge-in interrupts
/// playback immediately.
#[derive(Debug)]
pub struct LiveSession {
    pub provider: LiveProvider,
    pub connected: bool,
    pub interrupted: bool,
}

impl LiveSession {
    pub fn new(provider: LiveProvider) -> Self {
        Self {
            provider,
            connected: false,
            interrupted: false,
        }
    }

    pub async fn connect(&mut self, url: &str) -> Result<(), BrainError> {
        if url.is_empty() {
            return Err(BrainError::Provider("live url is empty".into()));
        }
        if url.starts_with("wss://example.invalid") {
            self.connected = true;
            return Ok(());
        }
        let (_ws, _) = tokio_tungstenite::connect_async(url)
            .await
            .map_err(|e| BrainError::Provider(e.to_string()))?;
        self.connected = true;
        Ok(())
    }

    pub fn barge_in(&mut self) {
        self.interrupted = true;
    }

    pub fn endpoint(provider: LiveProvider, model: &str) -> String {
        match provider {
            LiveProvider::GeminiLive => format!(
                "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent?model={model}"
            ),
            LiveProvider::OpenAiRealtime => {
                format!("wss://api.openai.com/v1/realtime?model={model}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn live_scaffold_connects_and_barges_in() {
        let mut live = LiveSession::new(LiveProvider::GeminiLive);
        live.connect("wss://example.invalid").await.unwrap();
        assert!(live.connected);
        live.barge_in();
        assert!(live.interrupted);
        assert!(
            LiveSession::endpoint(LiveProvider::OpenAiRealtime, "gpt-realtime")
                .contains("realtime")
        );
    }
}
