use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::catalog::{find_model, LocalModel};
use crate::error::BrainError;

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn verify_sha256(path: &Path, expected: &str) -> Result<(), BrainError> {
    let bytes = std::fs::read(path).map_err(|e| BrainError::Io(e.to_string()))?;
    let actual = sha256_hex(&bytes);
    if actual != expected {
        return Err(BrainError::HashMismatch {
            path: path.display().to_string(),
            expected: expected.to_string(),
            actual,
        });
    }
    Ok(())
}

pub trait ModelFetcher: Send + Sync {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, BrainError>;
}

pub struct HttpFetcher {
    client: reqwest::blocking::Client,
}

impl HttpFetcher {
    pub fn new() -> Result<Self, BrainError> {
        let client = reqwest::blocking::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::limited(4))
            // The blocking client defaults to a 30 s total timeout, which aborts the
            // ~636 MB parakeet encoder download on ordinary connections.
            .timeout(std::time::Duration::from_secs(30 * 60))
            .build()
            .map_err(|e| BrainError::Provider(e.to_string()))?;
        Ok(Self { client })
    }
}

impl ModelFetcher for HttpFetcher {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, BrainError> {
        let resp = self
            .client
            .get(url)
            .send()
            .map_err(|e| BrainError::Provider(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(BrainError::Provider(format!(
                "download failed: {}",
                resp.status()
            )));
        }
        resp.bytes()
            .map(|b| b.to_vec())
            .map_err(|e| BrainError::Provider(e.to_string()))
    }
}

pub fn huggingface_url(repo: &str, path: &str) -> String {
    format!("https://huggingface.co/{repo}/resolve/main/{path}")
}

/// Download every catalog file and refuse to keep a hash mismatch.
pub fn download_model(
    id: &str,
    dest_root: &Path,
    fetcher: &dyn ModelFetcher,
) -> Result<PathBuf, BrainError> {
    let model = find_model(id).ok_or_else(|| BrainError::UnknownBinding(id.into()))?;
    download_model_files(&model, dest_root, fetcher)
}

pub fn download_model_files(
    model: &LocalModel,
    dest_root: &Path,
    fetcher: &dyn ModelFetcher,
) -> Result<PathBuf, BrainError> {
    let dir = dest_root.join(model.id.replace(':', "_"));
    std::fs::create_dir_all(&dir).map_err(|e| BrainError::Io(e.to_string()))?;
    for file in &model.files {
        let dest = dir.join(&file.path);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| BrainError::Io(e.to_string()))?;
        }
        if dest.exists() && verify_sha256(&dest, &file.sha256).is_ok() {
            continue;
        }
        let url = huggingface_url(&model.repo, &file.path);
        let bytes = fetcher.fetch(&url)?;
        let actual = sha256_hex(&bytes);
        if actual != file.sha256 {
            return Err(BrainError::HashMismatch {
                path: file.path.clone(),
                expected: file.sha256.clone(),
                actual,
            });
        }
        std::fs::write(&dest, bytes).map_err(|e| BrainError::Io(e.to_string()))?;
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::ModelFile;

    struct FixtureFetcher {
        bytes: Vec<u8>,
    }

    impl ModelFetcher for FixtureFetcher {
        fn fetch(&self, _url: &str) -> Result<Vec<u8>, BrainError> {
            Ok(self.bytes.clone())
        }
    }

    #[test]
    fn rejects_hash_mismatch_and_accepts_matching_fixture() {
        let dir = tempfile_dir();
        let payload = b"saiva-fixture-model";
        let good = sha256_hex(payload);
        let model = LocalModel {
            id: "fixture:ok".into(),
            repo: "example/fixture".into(),
            default: false,
            files: vec![ModelFile {
                path: "weights.bin".into(),
                sha256: good,
                size: payload.len() as u64,
            }],
        };
        download_model_files(
            &model,
            &dir,
            &FixtureFetcher {
                bytes: payload.to_vec(),
            },
        )
        .unwrap();

        let bad = LocalModel {
            id: "fixture:bad".into(),
            repo: "example/fixture".into(),
            default: false,
            files: vec![ModelFile {
                path: "weights.bin".into(),
                sha256: "00".repeat(32),
                size: payload.len() as u64,
            }],
        };
        let err = download_model_files(
            &bad,
            &dir,
            &FixtureFetcher {
                bytes: payload.to_vec(),
            },
        )
        .unwrap_err();
        assert!(matches!(err, BrainError::HashMismatch { .. }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn tempfile_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("saiva-model-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }
}
