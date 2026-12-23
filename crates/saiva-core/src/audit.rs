use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use saiva_protocol::Command;
use serde::{Deserialize, Serialize};

use crate::policy::{env_flag_enabled, PolicyDecisionKind};
use crate::CoreError;

/// Environment variable that opts into the local structured JSONL audit log.
/// Default is OFF (false) so no audit log file is created unless explicitly enabled.
pub const ENV_AUDIT_LOG: &str = "SAIVA_AUDIT_LOG";
/// Optional override path for the JSONL audit log file.
pub const ENV_AUDIT_LOG_PATH: &str = "SAIVA_AUDIT_LOG_PATH";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditEventType {
    Turn,
    Command,
    PolicyBlock,
    PolicyRedact,
    Confirm,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditOutcome {
    Ok,
    Denied,
    Cancelled,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub ts_utc: String,
    pub event_type: AuditEventType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utterance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    pub policy_decision: PolicyDecisionKind,
    pub outcome: AuditOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl AuditEntry {
    /// Build a sanitized audit entry:
    /// - `window_title` is redacted if `policy_decision` is `Block` or `NoCloudVision`.
    /// - `utterance` and `detail` are scrubbed for secrets.
    #[allow(clippy::too_many_arguments)]
    pub fn sanitized(
        event_type: AuditEventType,
        active_app: Option<String>,
        window_title: Option<String>,
        speaker: Option<String>,
        utterance: Option<&str>,
        command: Option<String>,
        policy_decision: PolicyDecisionKind,
        outcome: AuditOutcome,
        detail: Option<&str>,
    ) -> Self {
        let safe_title = if policy_decision.is_sensitive() {
            Some("[REDACTED]".to_string())
        } else {
            window_title.map(|t| scrub_secrets(&t))
        };
        Self {
            ts_utc: now_utc_rfc3339(),
            event_type,
            active_app,
            window_title: safe_title,
            speaker,
            utterance: utterance.map(scrub_secrets),
            command: command.map(|c| scrub_secrets(&c)),
            policy_decision,
            outcome,
            detail: detail.map(scrub_secrets),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditStatusSummary {
    pub enabled: bool,
    pub path: String,
    pub entry_count: u64,
}

/// Resolve the default audit log file path inside `runtime_dir`.
pub fn default_audit_path(runtime_dir: &Path) -> PathBuf {
    if let Ok(path) = std::env::var(ENV_AUDIT_LOG_PATH) {
        let trimmed = path.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    runtime_dir.join("audit.jsonl")
}

/// Local structured JSONL audit logger. Strictly opt-in (default OFF).
#[derive(Debug, Clone)]
pub struct AuditLogger {
    enabled: bool,
    path: PathBuf,
    entry_count: u64,
}

impl Default for AuditLogger {
    fn default() -> Self {
        Self::disabled()
    }
}

impl AuditLogger {
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            path: PathBuf::from("audit.jsonl"),
            entry_count: 0,
        }
    }

    pub fn new(enabled: bool, path: PathBuf) -> Self {
        let entry_count = if enabled && path.exists() {
            count_non_empty_lines(&path)
        } else {
            0
        };
        Self {
            enabled,
            path,
            entry_count,
        }
    }

    pub fn from_env(runtime_dir: &Path) -> Self {
        let enabled = env_flag_enabled(ENV_AUDIT_LOG);
        let path = default_audit_path(runtime_dir);
        Self::new(enabled, path)
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn entry_count(&self) -> u64 {
        self.entry_count
    }

    pub fn status(&self) -> AuditStatusSummary {
        AuditStatusSummary {
            enabled: self.enabled,
            path: self.path.to_string_lossy().into_owned(),
            entry_count: self.entry_count,
        }
    }

    /// Append one JSONL line to the audit log file. No-op when disabled.
    pub fn record(&mut self, entry: AuditEntry) -> Result<(), CoreError> {
        if !self.enabled {
            return Ok(());
        }
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| CoreError::Backend(e.to_string()))?;
            }
        }
        let line = serde_json::to_string(&entry).map_err(|e| CoreError::Backend(e.to_string()))?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| CoreError::Backend(e.to_string()))?;
        writeln!(file, "{line}").map_err(|e| CoreError::Backend(e.to_string()))?;
        self.entry_count += 1;
        Ok(())
    }

    /// Read the last `limit` valid entries from a JSONL audit log file.
    pub fn tail(path: &Path, limit: usize) -> Result<Vec<AuditEntry>, CoreError> {
        if !path.exists() || limit == 0 {
            return Ok(Vec::new());
        }
        let file = File::open(path).map_err(|e| CoreError::Backend(e.to_string()))?;
        let reader = BufReader::new(file);
        let mut entries = Vec::new();
        for line in reader.lines() {
            let line = line.map_err(|e| CoreError::Backend(e.to_string()))?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(entry) = serde_json::from_str::<AuditEntry>(trimmed) {
                entries.push(entry);
            }
        }
        if entries.len() > limit {
            let start = entries.len() - limit;
            entries.drain(0..start);
        }
        Ok(entries)
    }
}

fn count_non_empty_lines(path: &Path) -> u64 {
    let Ok(file) = File::open(path) else {
        return 0;
    };
    BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .filter(|l| !l.trim().is_empty())
        .count() as u64
}

/// Scrub a `Command` for safe audit logging.
/// Never logs plaintext text typed into sensitive/password windows, and scrubs
/// secret patterns from all commands.
pub fn scrub_command(cmd: &Command, sensitive_window: bool) -> String {
    match cmd {
        Command::Type { text } => {
            if sensitive_window {
                "type [REDACTED]".to_string()
            } else {
                format!("type {:?}", scrub_secrets(text))
            }
        }
        Command::TypeElement { id, text } => {
            if sensitive_window {
                format!("type #{id} [REDACTED]")
            } else {
                format!("type #{id} {:?}", scrub_secrets(text))
            }
        }
        other => scrub_secrets(&other.summary()),
    }
}

/// Pure-Rust secret scrubber for audit log utterances, commands, and details.
/// Redacts OpenAI/Anthropic/Stripe keys (`sk-...`), GitHub tokens (`ghp_...`,
/// `github_pat_...`), Google/AWS/Slack keys, `Bearer ...` tokens,
/// `password=...` / `api_key=...` / `token=...` pairs, and long hex secrets.
pub fn scrub_secrets(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let mut out = scrub_bearer(input);
    out = scrub_key_value_secrets(&out);
    out = scrub_prefixed_and_hex_tokens(&out);
    out
}

fn scrub_bearer(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut result = String::with_capacity(input.len());
    let mut idx = 0usize;
    while idx < input.len() {
        if let Some(pos) = lower[idx..].find("bearer ") {
            let abs = idx + pos;
            result.push_str(&input[idx..abs]);
            // Preserve original "Bearer " prefix
            result.push_str(&input[abs..abs + 7]);
            let mut end = abs + 7;
            while end < input.len() {
                let ch = input[end..].chars().next().unwrap();
                if ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | ';' | ')' | ']') {
                    break;
                }
                end += ch.len_utf8();
            }
            if end > abs + 7 {
                result.push_str("[REDACTED]");
                idx = end;
            } else {
                idx = abs + 7;
            }
        } else {
            result.push_str(&input[idx..]);
            break;
        }
    }
    result
}

const SENSITIVE_KEYS: &[&str] = &[
    "password",
    "passwd",
    "pwd",
    "secret",
    "api_key",
    "apikey",
    "api-key",
    "access_token",
    "refresh_token",
    "auth_token",
    "token",
    "private_key",
    "client_secret",
];

fn scrub_key_value_secrets(input: &str) -> String {
    let bytes = input.as_bytes();
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < input.len() {
        let mut matched_key: Option<usize> = None;
        // Only match at start or after a non-alphanumeric boundary
        let at_boundary = i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_';
        if at_boundary {
            for key in SENSITIVE_KEYS {
                if lower[i..].starts_with(key) {
                    let after_key = i + key.len();
                    // Skip optional spaces around '=' or ':'
                    let mut sep = after_key;
                    while sep < input.len() && bytes[sep] == b' ' {
                        sep += 1;
                    }
                    if sep < input.len() && (bytes[sep] == b'=' || bytes[sep] == b':') {
                        matched_key = Some(sep + 1);
                        break;
                    }
                }
            }
        }
        if let Some(mut val_start) = matched_key {
            while val_start < input.len() && bytes[val_start] == b' ' {
                val_start += 1;
            }
            out.push_str(&input[i..val_start]);
            if val_start < input.len() && (bytes[val_start] == b'"' || bytes[val_start] == b'\'') {
                let quote = bytes[val_start];
                let mut end = val_start + 1;
                while end < input.len() && bytes[end] != quote {
                    end += 1;
                }
                if end < input.len() {
                    end += 1; // include closing quote
                }
                out.push_str("[REDACTED]");
                i = end;
            } else {
                let mut end = val_start;
                while end < input.len() {
                    let ch = input[end..].chars().next().unwrap();
                    if ch.is_whitespace() || matches!(ch, ',' | ';' | '&' | ')' | ']' | '}') {
                        break;
                    }
                    end += ch.len_utf8();
                }
                if end > val_start {
                    out.push_str("[REDACTED]");
                    i = end;
                } else {
                    i = val_start;
                }
            }
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn scrub_prefixed_and_hex_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < input.len() {
        let ch = input[i..].chars().next().unwrap();
        if is_token_char(ch) {
            let start = i;
            while i < input.len() {
                let c = input[i..].chars().next().unwrap();
                if !is_token_char(c) {
                    break;
                }
                i += c.len_utf8();
            }
            let tok = &input[start..i];
            if is_secret_token(tok) {
                out.push_str("[REDACTED_SECRET]");
            } else if tok.len() >= 32 && tok.bytes().all(|b| b.is_ascii_hexdigit()) {
                out.push_str("[REDACTED_HEX]");
            } else {
                out.push_str(tok);
            }
        } else {
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

fn is_secret_token(tok: &str) -> bool {
    (tok.starts_with("sk-") && tok.len() >= 15)
        || ((tok.starts_with("ghp_")
            || tok.starts_with("gho_")
            || tok.starts_with("ghu_")
            || tok.starts_with("ghs_"))
            && tok.len() >= 16)
        || (tok.starts_with("github_pat_") && tok.len() >= 20)
        || (tok.starts_with("AIza") && tok.len() >= 24)
        || (tok.starts_with("AKIA")
            && tok.len() == 20
            && tok[4..]
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()))
        || ((tok.starts_with("xoxb-")
            || tok.starts_with("xoxp-")
            || tok.starts_with("xoxa-")
            || tok.starts_with("xoxr-")
            || tok.starts_with("xoxs-"))
            && tok.len() >= 15)
}

/// Format current UTC time as RFC3339 (`YYYY-MM-DDTHH:MM:SS.mmmZ`) without external crates.
pub fn now_utc_rfc3339() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format_unix_rfc3339(dur.as_secs(), dur.subsec_millis())
}

/// Convert Unix epoch seconds + milliseconds to RFC3339 UTC string.
pub fn format_unix_rfc3339(secs: u64, millis: u32) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_known_timestamps() {
        assert_eq!(format_unix_rfc3339(0, 0), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            format_unix_rfc3339(1_700_000_000, 123),
            "2023-11-14T22:13:20.123Z"
        );
    }

    #[test]
    fn scrubs_known_secret_patterns() {
        assert_eq!(
            scrub_secrets("use sk-proj-abc1234567890xyz please"),
            "use [REDACTED_SECRET] please"
        );
        assert_eq!(
            scrub_secrets("token ghp_1234567890abcdef1234567890"),
            "token [REDACTED_SECRET]"
        );
        assert_eq!(
            scrub_secrets("github_pat_11ABCDEF0123456789_xyz"),
            "[REDACTED_SECRET]"
        );
        assert_eq!(
            scrub_secrets("Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig"),
            "Authorization: Bearer [REDACTED]"
        );
        assert_eq!(
            scrub_secrets("password=SuperSecret123! and api_key=my_secret_val"),
            "password=[REDACTED] and api_key=[REDACTED]"
        );
        assert_eq!(
            scrub_secrets("hex 0123456789abcdef0123456789abcdef01234567"),
            "hex [REDACTED_HEX]"
        );
    }

    #[test]
    fn scrub_command_redacts_sensitive_type() {
        let cmd = Command::Type {
            text: "MyBankPass!99".into(),
        };
        assert_eq!(scrub_command(&cmd, true), "type [REDACTED]");
        assert_eq!(
            scrub_command(
                &Command::Type {
                    text: "hello sk-1234567890abcdef".into()
                },
                false
            ),
            r#"type "hello [REDACTED_SECRET]""#
        );
    }
}
