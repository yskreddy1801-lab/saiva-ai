use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use saiva_core::SpeakerRole;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::BrainError;
use crate::voice_auth::embedder::{cosine_similarity, l2_normalize};

const STORE_VERSION: u32 = 1;
const MAGIC_DPAPI: &[u8; 6] = b"SVVP1\x01";
const MAGIC_PLAIN: &[u8; 6] = b"SVVP1\x00";

/// Enrolled speaker voiceprint profile.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeakerProfile {
    pub id: String,
    pub name: String,
    pub role: SpeakerRole,
    /// L2-normalized per-sample embeddings.
    pub embeddings: Vec<Vec<f32>>,
    /// L2-normalized centroid across `embeddings`.
    pub centroid: Vec<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedder_version: Option<u32>,
    pub created_at_unix: u64,
    pub updated_at_unix: u64,
}

/// Outcome of matching a speaker embedding against enrolled voiceprints.
#[derive(Debug)]
pub enum VoiceprintMatch<'a> {
    Matched(&'a SpeakerProfile, f32),
    NoProfiles,
    Incompatible { detail: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StorePayload {
    version: u32,
    profiles: Vec<SpeakerProfile>,
}

/// Local voiceprint store protected at rest with Windows DPAPI on Windows.
#[derive(Debug, Default, Clone)]
pub struct VoiceprintStore {
    profiles: Vec<SpeakerProfile>,
}

impl VoiceprintStore {
    pub fn new() -> Self {
        Self {
            profiles: Vec::new(),
        }
    }

    pub fn load(path: &Path) -> Result<Self, BrainError> {
        if !path.exists() {
            return Ok(Self::new());
        }
        let raw = std::fs::read(path).map_err(|e| BrainError::Provider(e.to_string()))?;
        if raw.len() < 6 {
            return Err(BrainError::Provider(
                "corrupted voiceprint store (file too short)".into(),
            ));
        }
        let json_bytes = if &raw[..6] == MAGIC_DPAPI {
            unprotect_bytes(&raw[6..])?
        } else if &raw[..6] == MAGIC_PLAIN {
            raw[6..].to_vec()
        } else {
            return Err(BrainError::Provider(
                "unrecognized voiceprint store header".into(),
            ));
        };
        let payload: StorePayload = serde_json::from_slice(&json_bytes)
            .map_err(|e| BrainError::Provider(format!("invalid voiceprint store JSON: {e}")))?;
        Ok(Self {
            profiles: payload.profiles,
        })
    }

    pub fn save(&self, path: &Path) -> Result<(), BrainError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| BrainError::Provider(e.to_string()))?;
            }
        }
        let payload = StorePayload {
            version: STORE_VERSION,
            profiles: self.profiles.clone(),
        };
        let json_bytes = serde_json::to_vec(&payload)
            .map_err(|e| BrainError::Provider(format!("voiceprint serialize error: {e}")))?;

        let mut encoded = Vec::new();
        #[cfg(windows)]
        {
            let protected = protect_bytes(&json_bytes)?;
            encoded.extend_from_slice(MAGIC_DPAPI);
            encoded.extend_from_slice(&protected);
        }
        #[cfg(not(windows))]
        {
            encoded.extend_from_slice(MAGIC_PLAIN);
            encoded.extend_from_slice(&json_bytes);
        }

        let tmp = path.with_extension("dat.tmp");
        std::fs::write(&tmp, &encoded).map_err(|e| BrainError::Provider(e.to_string()))?;
        if let Err(err) = std::fs::rename(&tmp, path) {
            // Fallback on Windows if destination exists.
            std::fs::write(path, &encoded).map_err(|e| BrainError::Provider(e.to_string()))?;
            let _ = std::fs::remove_file(&tmp);
            let _ = err;
        }
        Ok(())
    }

    pub fn profiles(&self) -> &[SpeakerProfile] {
        &self.profiles
    }

    pub fn len(&self) -> usize {
        self.profiles.len()
    }

    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty()
    }

    /// Enroll or update a speaker profile from one or more embeddings.
    pub fn enroll(
        &mut self,
        name: &str,
        role: SpeakerRole,
        embeddings: Vec<Vec<f32>>,
    ) -> Result<SpeakerProfile, BrainError> {
        self.enroll_with_meta(name, role, embeddings, None, None)
    }

    /// Enroll or update a speaker profile, recording the embedder backend and version.
    pub fn enroll_with_meta(
        &mut self,
        name: &str,
        role: SpeakerRole,
        mut embeddings: Vec<Vec<f32>>,
        backend: Option<&str>,
        embedder_version: Option<u32>,
    ) -> Result<SpeakerProfile, BrainError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(BrainError::Provider("speaker name cannot be empty".into()));
        }
        if embeddings.is_empty() {
            return Err(BrainError::Provider(
                "at least one embedding sample is required for enrollment".into(),
            ));
        }
        let dim = embeddings[0].len();
        if dim == 0 || embeddings.iter().any(|e| e.len() != dim) {
            return Err(BrainError::Provider(
                "all enrollment embeddings must be non-empty and have matching dimensions".into(),
            ));
        }
        for emb in &mut embeddings {
            l2_normalize(emb);
        }
        let centroid = compute_centroid(&embeddings);
        let now = unix_now();
        let backend_owned = backend.map(str::to_string);

        if let Some(existing) = self
            .profiles
            .iter_mut()
            .find(|p| p.name.eq_ignore_ascii_case(trimmed))
        {
            existing.role = role;
            existing.embeddings = embeddings;
            existing.centroid = centroid;
            existing.backend = backend_owned;
            existing.embedder_version = embedder_version;
            existing.updated_at_unix = now;
            return Ok(existing.clone());
        }

        let id = speaker_id(trimmed, now);
        let profile = SpeakerProfile {
            id,
            name: trimmed.to_string(),
            role,
            embeddings,
            centroid,
            backend: backend_owned,
            embedder_version,
            created_at_unix: now,
            updated_at_unix: now,
        };
        self.profiles.push(profile.clone());
        Ok(profile)
    }

    /// Remove a speaker by name (case-insensitive) or speaker ID.
    pub fn remove(&mut self, name_or_id: &str) -> bool {
        let needle = name_or_id.trim();
        let before = self.profiles.len();
        self.profiles
            .retain(|p| !p.name.eq_ignore_ascii_case(needle) && p.id != needle);
        self.profiles.len() < before
    }

    /// Find the highest-scoring enrolled speaker profile for `embedding`.
    pub fn match_embedding(&self, embedding: &[f32]) -> Option<(&SpeakerProfile, f32)> {
        let mut best: Option<(&SpeakerProfile, f32)> = None;
        for profile in &self.profiles {
            if profile.centroid.len() != embedding.len() {
                continue;
            }
            let score = profile_score(profile, embedding);
            if best.map(|(_, s)| score > s).unwrap_or(true) {
                best = Some((profile, score));
            }
        }
        best
    }

    /// Match `embedding` against enrolled profiles compatible with `(backend, version, dim)`.
    pub fn match_embedding_for(
        &self,
        embedding: &[f32],
        backend: &str,
        version: u32,
    ) -> VoiceprintMatch<'_> {
        if self.profiles.is_empty() {
            return VoiceprintMatch::NoProfiles;
        }
        let mut best: Option<(&SpeakerProfile, f32)> = None;
        let mut stored_dims = Vec::new();
        for profile in &self.profiles {
            stored_dims.push(profile.centroid.len());
            if profile.centroid.len() != embedding.len() {
                continue;
            }
            if let Some(ref b) = profile.backend {
                if !b.eq_ignore_ascii_case(backend) {
                    continue;
                }
            }
            if let Some(v) = profile.embedder_version {
                if v != version {
                    continue;
                }
            }
            let score = profile_score(profile, embedding);
            if best.map(|(_, s)| score > s).unwrap_or(true) {
                best = Some((profile, score));
            }
        }
        match best {
            Some((profile, score)) => VoiceprintMatch::Matched(profile, score),
            None => VoiceprintMatch::Incompatible {
                detail: format!(
                    "enrolled voiceprint(s) (dim={stored_dims:?}) are incompatible with active backend '{backend}' v{version} (dim={}); re-enroll with `saiva voice enroll <name> --role owner`",
                    embedding.len()
                ),
            },
        }
    }
}

/// Score `embedding` against one enrolled profile.
///
/// Enrollment samples that disagree with every other sample of the same
/// profile (for example a noise burst captured as sample 0) are ignored, and
/// the centroid is recomputed from the consistent samples. A noise sample can
/// otherwise match background noise or other voices and inflate impostor
/// scores, while dragging the stored centroid away from the owner.
pub(crate) fn profile_score(profile: &SpeakerProfile, embedding: &[f32]) -> f32 {
    let samples: Vec<Vec<f32>> = profile
        .embeddings
        .iter()
        .filter(|s| s.len() == embedding.len())
        .cloned()
        .collect();
    let keep = crate::voice_auth::consistent_enrollment_indices(&samples);
    let use_subset = samples.len() >= 3 && !keep.is_empty() && keep.len() < samples.len();
    let refs: Vec<&Vec<f32>> = if use_subset {
        keep.iter().map(|&i| &samples[i]).collect()
    } else {
        samples.iter().collect()
    };
    let mut score = if use_subset {
        let owned: Vec<Vec<f32>> = refs.iter().map(|s| (*s).clone()).collect();
        cosine_similarity(embedding, &compute_centroid(&owned))
    } else if profile.centroid.len() == embedding.len() {
        cosine_similarity(embedding, &profile.centroid)
    } else {
        -1.0
    };
    for sample in refs {
        score = score.max(cosine_similarity(embedding, sample));
    }
    score
}

fn compute_centroid(embeddings: &[Vec<f32>]) -> Vec<f32> {
    let dim = embeddings[0].len();
    let mut centroid = vec![0.0f32; dim];
    for emb in embeddings {
        for (slot, &v) in centroid.iter_mut().zip(emb.iter()) {
            *slot += v;
        }
    }
    let count = embeddings.len() as f32;
    for slot in &mut centroid {
        *slot /= count;
    }
    l2_normalize(&mut centroid);
    centroid
}

fn speaker_id(name: &str, ts: u64) -> String {
    let mut h = Sha256::new();
    h.update(name.to_ascii_lowercase().as_bytes());
    h.update(ts.to_le_bytes());
    let digest = hex::encode(h.finalize());
    format!("spk_{}", &digest[..12])
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(windows)]
pub fn protect_bytes(plain: &[u8]) -> Result<Vec<u8>, BrainError> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let mut input = plain.to_vec();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(input.len())
            .map_err(|_| BrainError::Provider("voiceprint payload too large".into()))?,
        pbData: input.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(
            &in_blob,
            windows::core::w!("SaiVa Voiceprint Store"),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
        .map_err(|e| BrainError::Provider(format!("DPAPI CryptProtectData failed: {e}")))?;
        let slice = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize);
        let result = slice.to_vec();
        let _ = LocalFree(Some(HLOCAL(out_blob.pbData.cast())));
        Ok(result)
    }
}

#[cfg(windows)]
pub fn unprotect_bytes(cipher: &[u8]) -> Result<Vec<u8>, BrainError> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let mut input = cipher.to_vec();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(input.len())
            .map_err(|_| BrainError::Provider("voiceprint ciphertext too large".into()))?,
        pbData: input.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(
            &in_blob,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
        .map_err(|e| BrainError::Provider(format!("DPAPI CryptUnprotectData failed: {e}")))?;
        let slice = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize);
        let result = slice.to_vec();
        let _ = LocalFree(Some(HLOCAL(out_blob.pbData.cast())));
        Ok(result)
    }
}

#[cfg(not(windows))]
pub fn protect_bytes(plain: &[u8]) -> Result<Vec<u8>, BrainError> {
    Ok(plain.to_vec())
}

#[cfg(not(windows))]
pub fn unprotect_bytes(_cipher: &[u8]) -> Result<Vec<u8>, BrainError> {
    Err(BrainError::Provider(
        "DPAPI-protected voiceprint store can only be decrypted on Windows".into(),
    ))
}
