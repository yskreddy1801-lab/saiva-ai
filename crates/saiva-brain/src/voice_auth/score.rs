//! Shared speaker-embedding path for enrollment, verification, and CLI scoring.

use crate::error::BrainError;
use crate::voice_auth::audio_prep::{prepare_speaker_pcm, speaker_embed_windows};
use crate::voice_auth::embedder::{l2_normalize, SpeakerEmbedder};
use crate::voice_auth::store::VoiceprintStore;

/// Embed a 16 kHz utterance after shared prep. Long clips (>3.5 s) are split
/// into overlapping 2.5 s windows and the L2-normalized embeddings are averaged
/// so a single long window cannot dominate the score.
pub fn embed_speaker_utterance(
    embedder: &mut dyn SpeakerEmbedder,
    pcm16: &[i16],
) -> Result<Vec<f32>, BrainError> {
    let prepared = prepare_speaker_pcm(pcm16);
    let windows = speaker_embed_windows(&prepared);
    if windows.len() == 1 {
        return embedder.embed(windows[0]);
    }
    let mut acc: Option<Vec<f32>> = None;
    for window in windows {
        let mut emb = embedder.embed(window)?;
        l2_normalize(&mut emb);
        match &mut acc {
            Some(sum) => {
                if sum.len() != emb.len() {
                    return Err(BrainError::Provider(
                        "speaker embedding dimension changed across windows".into(),
                    ));
                }
                for (slot, value) in sum.iter_mut().zip(emb.iter()) {
                    *slot += *value;
                }
            }
            None => acc = Some(emb),
        }
    }
    let mut avg = acc.ok_or_else(|| BrainError::Provider("no embedding windows".into()))?;
    l2_normalize(&mut avg);
    Ok(avg)
}

/// Similarity of `pcm` against every enrolled profile, plus min/median/max.
#[derive(Debug, Clone)]
pub struct VoiceScoreReport {
    pub duration_ms: u64,
    pub threshold: f32,
    pub scores: Vec<(String, f32)>,
    pub best_name: Option<String>,
    pub best_similarity: Option<f32>,
    pub min: Option<f32>,
    pub median: Option<f32>,
    pub max: Option<f32>,
}

pub fn score_against_store(
    embedder: &mut dyn SpeakerEmbedder,
    store: &VoiceprintStore,
    pcm16: &[i16],
    threshold: f32,
) -> Result<VoiceScoreReport, BrainError> {
    let duration_ms = pcm16.len() as u64 * 1000 / 16_000;
    let emb = embed_speaker_utterance(embedder, pcm16)?;
    let mut scores = Vec::new();
    for profile in store.profiles() {
        if profile.centroid.len() != emb.len() {
            continue;
        }
        if let Some(backend) = profile.backend.as_deref() {
            if !backend.eq_ignore_ascii_case(embedder.name()) {
                continue;
            }
        }
        let sim = crate::voice_auth::store_score(profile, &emb);
        scores.push((profile.name.clone(), sim));
    }
    scores.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut vals: Vec<f32> = scores.iter().map(|(_, s)| *s).collect();
    vals.sort_by(f32::total_cmp);
    let best = scores.first().cloned();
    Ok(VoiceScoreReport {
        duration_ms,
        threshold,
        best_name: best.as_ref().map(|(n, _)| n.clone()),
        best_similarity: best.as_ref().map(|(_, s)| *s),
        min: vals.first().copied(),
        median: percentile(&vals, 0.5),
        max: vals.last().copied(),
        scores,
    })
}

fn percentile(sorted: &[f32], p: f32) -> Option<f32> {
    if sorted.is_empty() {
        return None;
    }
    let idx = ((sorted.len() - 1) as f32 * p).round() as usize;
    Some(sorted[idx.min(sorted.len() - 1)])
}

/// Pairwise cosine stats across several probe embeddings (calibration helper).
pub fn embedding_stats(embeddings: &[Vec<f32>]) -> (Option<f32>, Option<f32>, Option<f32>) {
    let mut vals = Vec::new();
    for i in 0..embeddings.len() {
        for j in (i + 1)..embeddings.len() {
            vals.push(crate::voice_auth::cosine_similarity(
                &embeddings[i],
                &embeddings[j],
            ));
        }
    }
    vals.sort_by(f32::total_cmp);
    (
        vals.first().copied(),
        percentile(&vals, 0.5),
        vals.last().copied(),
    )
}
