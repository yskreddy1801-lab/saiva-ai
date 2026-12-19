//! Vocab / tokenizer helpers for local ASR decode.

use std::collections::HashMap;
use std::path::Path;

use serde::Deserialize;

use crate::error::BrainError;

/// SentencePiece-style `token id` vocabulary used by Parakeet and Canary.
#[derive(Debug, Clone)]
pub struct SpmVocab {
    pub id_to_token: Vec<String>,
    pub token_to_id: HashMap<String, u32>,
}

impl SpmVocab {
    pub fn load(path: &Path) -> Result<Self, BrainError> {
        let text = std::fs::read_to_string(path).map_err(|e| BrainError::Io(e.to_string()))?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Self, BrainError> {
        let mut pairs = Vec::new();
        for line in text.lines() {
            let line = line.trim_end();
            if line.is_empty() {
                continue;
            }
            let Some((token, id)) = line.rsplit_once(' ') else {
                return Err(BrainError::Provider(format!("bad vocab line `{line}`")));
            };
            let id: u32 = id
                .parse()
                .map_err(|_| BrainError::Provider(format!("bad vocab id in `{line}`")))?;
            pairs.push((id, token.to_string()));
        }
        let max = pairs.iter().map(|(id, _)| *id).max().unwrap_or(0) as usize;
        let mut id_to_token = vec![String::new(); max + 1];
        let mut token_to_id = HashMap::new();
        for (id, token) in pairs {
            token_to_id.entry(token.clone()).or_insert(id);
            if let Some(slot) = id_to_token.get_mut(id as usize) {
                *slot = token;
            }
        }
        Ok(Self {
            id_to_token,
            token_to_id,
        })
    }

    pub fn id(&self, token: &str) -> Option<u32> {
        self.token_to_id.get(token).copied()
    }

    pub fn decode(&self, ids: &[u32]) -> String {
        let mut out = String::new();
        for id in ids {
            let Some(token) = self.id_to_token.get(*id as usize) else {
                continue;
            };
            if token.starts_with('<') && token.ends_with('>') {
                continue;
            }
            out.push_str(&token.replace('\u{2581}', " "));
        }
        collapse_space_before_punct(out.trim())
    }
}

fn collapse_space_before_punct(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == ' ' {
            if let Some(next) = chars.peek() {
                if next.is_ascii_punctuation() {
                    continue;
                }
            }
        }
        out.push(ch);
    }
    out
}

/// Whisper byte-level BPE tokenizer loaded from `tokenizer.json`.
#[derive(Debug, Clone)]
pub struct WhisperTokenizer {
    id_to_token: Vec<String>,
    special_from: u32,
    byte_decoder: HashMap<char, u8>,
}

#[derive(Deserialize)]
struct TokenizerJson {
    model: TokenizerModel,
    #[serde(default)]
    added_tokens: Vec<AddedToken>,
}

#[derive(Deserialize)]
struct TokenizerModel {
    vocab: HashMap<String, u32>,
}

#[derive(Deserialize)]
struct AddedToken {
    id: u32,
    content: String,
}

impl WhisperTokenizer {
    pub fn load(path: &Path) -> Result<Self, BrainError> {
        let text = std::fs::read_to_string(path).map_err(|e| BrainError::Io(e.to_string()))?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Self, BrainError> {
        let parsed: TokenizerJson =
            serde_json::from_str(text).map_err(|e| BrainError::Provider(e.to_string()))?;
        let mut max = parsed.model.vocab.values().copied().max().unwrap_or(0);
        for tok in &parsed.added_tokens {
            max = max.max(tok.id);
        }
        let mut id_to_token = vec![String::new(); max as usize + 1];
        for (token, id) in parsed.model.vocab {
            if let Some(slot) = id_to_token.get_mut(id as usize) {
                *slot = token;
            }
        }
        let mut special_from = u32::MAX;
        for tok in parsed.added_tokens {
            special_from = special_from.min(tok.id);
            if let Some(slot) = id_to_token.get_mut(tok.id as usize) {
                *slot = tok.content;
            }
        }
        if special_from == u32::MAX {
            special_from = 50257;
        }
        Ok(Self {
            id_to_token,
            special_from,
            byte_decoder: gpt2_byte_decoder(),
        })
    }

    pub fn special_id(&self, token: &str) -> Option<u32> {
        self.id_to_token
            .iter()
            .position(|t| t == token)
            .map(|i| i as u32)
    }

    pub fn decode(&self, ids: &[u32]) -> String {
        let mut bytes = Vec::new();
        for id in ids {
            if *id >= self.special_from {
                continue;
            }
            let Some(token) = self.id_to_token.get(*id as usize) else {
                continue;
            };
            for ch in token.chars() {
                if let Some(b) = self.byte_decoder.get(&ch) {
                    bytes.push(*b);
                } else {
                    let mut buf = [0u8; 4];
                    bytes.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
            }
        }
        String::from_utf8_lossy(&bytes).trim().to_string()
    }
}

fn gpt2_byte_decoder() -> HashMap<char, u8> {
    let mut bs: Vec<u8> = (b'!'..=b'~').collect();
    bs.extend(0xA1u8..=0xAC);
    bs.extend(0xAEu8..=0xFF);
    let mut cs: Vec<u32> = bs.iter().map(|b| u32::from(*b)).collect();
    let mut n = 0u32;
    for b in 0u8..=255 {
        if !bs.contains(&b) {
            bs.push(b);
            cs.push(256 + n);
            n += 1;
        }
    }
    bs.into_iter()
        .zip(cs)
        .filter_map(|(b, c)| char::from_u32(c).map(|ch| (ch, b)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spm_vocab_decodes_sentencepiece_pieces() {
        let vocab =
            SpmVocab::parse("<unk> 0\n\u{2581}scroll 1\n\u{2581}down 2\n<blk> 3\n").unwrap();
        assert_eq!(vocab.decode(&[1, 2]), "scroll down");
        assert_eq!(vocab.id("<blk>"), Some(3));
    }

    #[test]
    fn whisper_decode_skips_special_tokens() {
        let json = r#"{
            "model": {"vocab": {"h": 0, "i": 1}},
            "added_tokens": [{"id": 2, "content": "<|endoftext|>"}]
        }"#;
        let tok = WhisperTokenizer::parse(json).unwrap();
        assert_eq!(tok.decode(&[0, 1, 2]), "hi");
        assert_eq!(tok.special_id("<|endoftext|>"), Some(2));
    }
}
