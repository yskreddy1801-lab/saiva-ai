//! Dynamic ONNX Runtime loading. Compile never links ORT; the dylib is opened
//! at first inference so Linux and Windows GNU CI stay clean.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::error::BrainError;

#[cfg(feature = "native-stt")]
use ort::session::Session;

static ORT_ENV: OnceLock<Result<ort::environment::Environment, String>> = OnceLock::new();

/// Locate `onnxruntime` next to the binary, via `ORT_DYLIB_PATH`, or on PATH.
pub fn find_ort_dylib() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("ORT_DYLIB_PATH") {
        let path = PathBuf::from(path);
        if path.exists() {
            return Some(path);
        }
    }
    let names = dylib_names();
    let mut roots = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            roots.push(dir.to_path_buf());
        }
    }
    if let Ok(dir) = std::env::var("SAIVA_MODEL_DIR") {
        roots.push(PathBuf::from(dir));
    }
    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        roots.push(PathBuf::from(&home).join(".saiva").join("runtime"));
        roots.push(PathBuf::from(home).join(".saiva").join("models"));
    }
    roots.push(PathBuf::from("."));
    for root in roots {
        for name in names {
            let candidate = root.join(name);
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    None
}

fn dylib_names() -> &'static [&'static str] {
    #[cfg(windows)]
    {
        &["onnxruntime.dll"]
    }
    #[cfg(target_os = "macos")]
    {
        &["libonnxruntime.dylib"]
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        &["libonnxruntime.so", "libonnxruntime.so.1"]
    }
}

pub fn missing_runtime_error() -> BrainError {
    BrainError::Provider(
        "ONNX Runtime was not found. Install the CPU runtime, set ORT_DYLIB_PATH to onnxruntime.dll / libonnxruntime.so, or use loopback STT at 127.0.0.1 / ::1.".into(),
    )
}

#[cfg(feature = "native-stt")]
pub fn ensure_ort() -> Result<ort::environment::Environment, BrainError> {
    let init = ORT_ENV.get_or_init(|| {
        let path = find_ort_dylib().ok_or_else(|| missing_runtime_error().to_string())?;
        // Keep the environment alive for the whole process: dropping it would leave
        // ort's global slot dangling, and building a second one fails with
        // "only one environment is allowed per process".
        let env = ort::init_from(&path)
            .map_err(|e| format!("failed to load ONNX Runtime from {}: {e}", path.display()))?
            .build()
            .map_err(|e| format!("failed to start ONNX Runtime: {e}"))?;
        Ok(env)
    });
    match init {
        Ok(env) => Ok(env.clone()),
        Err(err) => Err(BrainError::Provider(err.clone())),
    }
}

#[cfg(feature = "native-stt")]
pub fn load_session(path: &Path) -> Result<Session, BrainError> {
    let env = ensure_ort()?;
    Session::builder(&env)
        .map_err(|e| BrainError::Provider(e.to_string()))?
        .commit_from_file(path)
        .map_err(|e| BrainError::Provider(format!("failed to load {}: {e}", path.display())))
}

#[cfg(not(feature = "native-stt"))]
pub fn ensure_ort() -> Result<(), BrainError> {
    let _ = ORT_ENV.get_or_init(|| Err("native-stt feature is disabled".into()));
    Err(BrainError::Provider(
        "native STT was compiled without the `native-stt` feature".into(),
    ))
}

pub fn route_engine(model_id: &str) -> &'static str {
    match model_id {
        "parakeet:v3" => "parakeet",
        "whisper:small" | "whisper:turbo" => "whisper",
        "canary:180m-flash" => "canary",
        _ => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_catalog_models_to_native_engines() {
        assert_eq!(route_engine("parakeet:v3"), "parakeet");
        assert_eq!(route_engine("whisper:small"), "whisper");
        assert_eq!(route_engine("whisper:turbo"), "whisper");
        assert_eq!(route_engine("canary:180m-flash"), "canary");
        assert_eq!(route_engine("fixture"), "unknown");
    }

    #[test]
    fn missing_runtime_error_is_actionable() {
        let err = missing_runtime_error().to_string();
        assert!(err.contains("ORT_DYLIB_PATH"));
        assert!(err.contains("127.0.0.1"));
    }
}
