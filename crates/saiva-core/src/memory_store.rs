//! Persistent local conversation memory with #5-style redaction.
//!
//! Typed text from `type` / `type #N`, password-field refusals, and detected
//! secret patterns are never written to disk.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::audit::scrub_secrets;
use crate::session::TurnMemory;

/// Default retained turns on disk (larger than the old 12-turn RAM window).
pub const DEFAULT_MEMORY_TURNS: usize = 48;
/// Compact summary is rebuilt when the ring exceeds this many turns.
pub const MEMORY_SUMMARY_AFTER: usize = 24;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MemoryConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_max_turns")]
    pub max_turns: usize,
}

fn default_true() -> bool {
    true
}
fn default_max_turns() -> usize {
    DEFAULT_MEMORY_TURNS
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_turns: DEFAULT_MEMORY_TURNS,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct MemoryFile {
    pub version: u32,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub turns: Vec<TurnMemory>,
}

/// Resolve the memory file path. `SAIVA_DATA_DIR` wins, then `runtime_dir`.
pub fn memory_path(runtime_dir: &Path) -> PathBuf {
    if let Ok(dir) = std::env::var("SAIVA_DATA_DIR") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("memory.json");
        }
    }
    runtime_dir.join("memory.json")
}

/// Redact a turn before it is persisted or shown.
pub fn redact_turn(turn: &TurnMemory) -> TurnMemory {
    TurnMemory {
        user_text: redact_memory_text(&turn.user_text),
        active_window: turn.active_window.as_deref().map(redact_memory_text),
        actions: turn.actions.iter().map(|a| redact_action(a)).collect(),
        note: turn.note.as_deref().map(redact_memory_text),
    }
}

pub fn redact_memory_text(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    if lower.contains("password")
        || lower.contains("passwd")
        || lower.contains("password fields are excluded")
    {
        return "[REDACTED]".into();
    }
    if lower.starts_with("type ") || lower.contains(" type ") {
        return "type [REDACTED]".into();
    }
    scrub_secrets(text)
}

fn redact_action(action: &str) -> String {
    let lower = action.to_ascii_lowercase();
    if lower.contains("type ") || lower.starts_with("type") {
        // Reuse the audit rule: typed payloads never persist.
        if lower.contains('#') {
            return "type #N [REDACTED]".into();
        }
        return "type [REDACTED]".into();
    }
    if lower.contains("password") {
        return "[REDACTED]".into();
    }
    scrub_secrets(action)
}

pub fn load_memory(path: &Path) -> MemoryFile {
    let Ok(bytes) = fs::read(path) else {
        return MemoryFile {
            version: 1,
            ..MemoryFile::default()
        };
    };
    match serde_json::from_slice::<MemoryFile>(&bytes) {
        Ok(mut file) => {
            if file.version == 0 {
                file.version = 1;
            }
            file.turns = file.turns.iter().map(redact_turn).collect();
            file.summary = redact_memory_text(&file.summary);
            file
        }
        Err(_) => {
            // Corruption-safe: keep the broken file aside and start empty.
            let bak = path.with_extension("json.corrupt");
            let _ = fs::rename(path, bak);
            MemoryFile {
                version: 1,
                ..MemoryFile::default()
            }
        }
    }
}

pub fn save_memory_atomic(path: &Path, file: &MemoryFile) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    let mut safe = file.clone();
    safe.version = 1;
    safe.turns = safe.turns.iter().map(redact_turn).collect();
    safe.summary = redact_memory_text(&safe.summary);
    let json = serde_json::to_vec_pretty(&safe).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json).map_err(|e| e.to_string())?;
    match fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(_) => {
            let _ = fs::remove_file(path);
            fs::rename(&tmp, path).map_err(|e| e.to_string())
        }
    }
}

pub fn push_turn(file: &mut MemoryFile, turn: TurnMemory, max_turns: usize) {
    file.turns.push(redact_turn(&turn));
    let cap = max_turns.max(1);
    while file.turns.len() > cap {
        file.turns.remove(0);
    }
    if file.turns.len() >= MEMORY_SUMMARY_AFTER {
        file.summary = compact_summary(&file.turns);
    }
}

pub fn compact_summary(turns: &[TurnMemory]) -> String {
    let mut lines = Vec::new();
    for turn in turns.iter().rev().take(8).rev() {
        lines.push(format!("- {}", clip(&turn.user_text, 80)));
    }
    redact_memory_text(&lines.join("\n"))
}

pub fn format_persistent_context(file: &MemoryFile) -> String {
    if file.turns.is_empty() && file.summary.trim().is_empty() {
        return String::new();
    }
    let mut out = String::from("Persistent local memory (redacted):\n");
    if !file.summary.trim().is_empty() {
        out.push_str(file.summary.trim());
        out.push('\n');
    }
    for (i, turn) in file.turns.iter().enumerate() {
        out.push_str(&format!("{}. {}\n", i + 1, turn.user_text));
    }
    out
}

pub fn clear_memory_file(path: &Path) -> Result<(), String> {
    if path.exists() {
        fs::remove_file(path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        text.chars().take(max).collect::<String>() + "..."
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_text_and_secrets_never_persist() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("memory.json");
        let mut file = MemoryFile {
            version: 1,
            ..MemoryFile::default()
        };
        push_turn(
            &mut file,
            TurnMemory {
                user_text: "type hunter2".into(),
                active_window: Some("Login".into()),
                actions: vec!["ok type \"hunter2\"".into(), "type #3 \"secret\"".into()],
                note: Some("password fields are excluded".into()),
            },
            8,
        );
        push_turn(
            &mut file,
            TurnMemory {
                user_text: "use sk-proj-abc1234567890xyz please".into(),
                active_window: None,
                actions: vec!["ok click 1 2".into()],
                note: None,
            },
            8,
        );
        save_memory_atomic(&path, &file).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("hunter2"));
        assert!(!raw.contains("secret"));
        assert!(!raw.contains("sk-proj-abc1234567890xyz"));
        assert!(raw.contains("[REDACTED]") || raw.contains("type [REDACTED]"));
        let loaded = load_memory(&path);
        assert_eq!(loaded.turns.len(), 2);
    }

    #[test]
    fn corrupt_file_is_quarantined_and_clear_works() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("memory.json");
        fs::write(&path, b"{not json").unwrap();
        let loaded = load_memory(&path);
        assert!(loaded.turns.is_empty());
        assert!(path.with_extension("json.corrupt").exists() || !path.exists());
        save_memory_atomic(
            &path,
            &MemoryFile {
                version: 1,
                ..MemoryFile::default()
            },
        )
        .unwrap();
        clear_memory_file(&path).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn disabled_config_defaults_on_with_bounded_ring() {
        let cfg = MemoryConfig::default();
        assert!(cfg.enabled);
        assert_eq!(cfg.max_turns, DEFAULT_MEMORY_TURNS);
        let mut file = MemoryFile {
            version: 1,
            ..MemoryFile::default()
        };
        for i in 0..10 {
            push_turn(
                &mut file,
                TurnMemory {
                    user_text: format!("turn {i}"),
                    active_window: None,
                    actions: vec![],
                    note: None,
                },
                4,
            );
        }
        assert_eq!(file.turns.len(), 4);
        assert_eq!(file.turns[0].user_text, "turn 6");
    }
}
