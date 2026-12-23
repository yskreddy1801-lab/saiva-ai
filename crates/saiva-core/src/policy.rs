use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::CoreError;

/// Environment variable that opts into the per-app privacy & permission policy engine.
/// Default is OFF (false) so existing behavior is unchanged unless explicitly enabled.
pub const ENV_APP_POLICY: &str = "SAIVA_APP_POLICY";
/// Optional override path for the custom app policy config file (.json or .toml).
pub const ENV_APP_POLICY_FILE: &str = "SAIVA_APP_POLICY_FILE";

/// Parse an opt-in boolean environment variable ("1", "true", "yes", "on").
pub fn env_flag_enabled(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

/// Action enforced by the app policy engine for a matching window/app.
/// Precedence when multiple distinct rules match: `Block` > `NoCloudVision` > `Allow`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyAction {
    Allow = 0,
    NoCloudVision = 1,
    Block = 2,
}

impl PolicyAction {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "allow" => Some(Self::Allow),
            "no_cloud_vision" | "no-cloud-vision" | "nocloudvision" => Some(Self::NoCloudVision),
            "block" => Some(Self::Block),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::NoCloudVision => "no_cloud_vision",
            Self::Block => "block",
        }
    }
}

/// Policy decision recorded in evaluations and audit logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyDecisionKind {
    Allow,
    NoCloudVision,
    Block,
    Disabled,
}

impl From<PolicyAction> for PolicyDecisionKind {
    fn from(action: PolicyAction) -> Self {
        match action {
            PolicyAction::Allow => Self::Allow,
            PolicyAction::NoCloudVision => Self::NoCloudVision,
            PolicyAction::Block => Self::Block,
        }
    }
}

impl PolicyDecisionKind {
    pub fn is_sensitive(self) -> bool {
        matches!(self, Self::Block | Self::NoCloudVision)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::NoCloudVision => "no_cloud_vision",
            Self::Block => "block",
            Self::Disabled => "disabled",
        }
    }
}

/// Which field(s) a policy rule matches against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyMatchTarget {
    App,
    Title,
    #[default]
    Any,
}

impl PolicyMatchTarget {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "app" | "process" => Some(Self::App),
            "title" | "window" => Some(Self::Title),
            "any" | "both" => Some(Self::Any),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::Title => "title",
            Self::Any => "any",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyRule {
    pub pattern: String,
    pub action: PolicyAction,
    #[serde(default)]
    pub target: PolicyMatchTarget,
    #[serde(default)]
    pub builtin: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl PolicyRule {
    pub fn builtin(
        pattern: impl Into<String>,
        action: PolicyAction,
        target: PolicyMatchTarget,
        note: impl Into<String>,
    ) -> Self {
        Self {
            pattern: pattern.into(),
            action,
            target,
            builtin: true,
            note: Some(note.into()),
        }
    }

    pub fn custom(
        pattern: impl Into<String>,
        action: PolicyAction,
        target: PolicyMatchTarget,
    ) -> Self {
        Self {
            pattern: pattern.into(),
            action,
            target,
            builtin: false,
            note: None,
        }
    }

    /// Returns true if this rule matches the given active app name and/or window title.
    pub fn matches(&self, app: Option<&str>, title: Option<&str>) -> bool {
        let pat = self.pattern.trim();
        if pat.is_empty() {
            return false;
        }
        match self.target {
            PolicyMatchTarget::App => app.map(|a| pattern_matches(pat, a)).unwrap_or(false),
            PolicyMatchTarget::Title => title.map(|t| pattern_matches(pat, t)).unwrap_or(false),
            PolicyMatchTarget::Any => {
                app.map(|a| pattern_matches(pat, a)).unwrap_or(false)
                    || title.map(|t| pattern_matches(pat, t)).unwrap_or(false)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyEvaluation {
    pub enabled: bool,
    pub decision: PolicyDecisionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_rule: Option<PolicyRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyStatusSummary {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_path: Option<String>,
    pub builtin_rules: usize,
    pub custom_rules: usize,
    pub total_rules: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PolicyConfigFile {
    #[serde(default)]
    pub rules: Vec<PolicyRule>,
}

/// Built-in default privacy rules shipped with SaiVa.
pub fn builtin_default_rules() -> Vec<PolicyRule> {
    vec![
        // Password managers & remote desktop -> hard block
        PolicyRule::builtin(
            "1password",
            PolicyAction::Block,
            PolicyMatchTarget::App,
            "password manager",
        ),
        PolicyRule::builtin(
            "keepass",
            PolicyAction::Block,
            PolicyMatchTarget::App,
            "password manager",
        ),
        PolicyRule::builtin(
            "bitwarden",
            PolicyAction::Block,
            PolicyMatchTarget::App,
            "password manager",
        ),
        PolicyRule::builtin(
            "lastpass",
            PolicyAction::Block,
            PolicyMatchTarget::App,
            "password manager",
        ),
        PolicyRule::builtin(
            "dashlane",
            PolicyAction::Block,
            PolicyMatchTarget::App,
            "password manager",
        ),
        PolicyRule::builtin(
            "enpass",
            PolicyAction::Block,
            PolicyMatchTarget::App,
            "password manager",
        ),
        PolicyRule::builtin(
            "mstsc",
            PolicyAction::Block,
            PolicyMatchTarget::App,
            "remote desktop",
        ),
        // Banking, cloud admin consoles, credentials & secrets -> no cloud vision/UIA
        PolicyRule::builtin(
            "bank",
            PolicyAction::NoCloudVision,
            PolicyMatchTarget::Title,
            "banking window",
        ),
        PolicyRule::builtin(
            "netbanking",
            PolicyAction::NoCloudVision,
            PolicyMatchTarget::Title,
            "banking window",
        ),
        PolicyRule::builtin(
            "azure portal",
            PolicyAction::NoCloudVision,
            PolicyMatchTarget::Title,
            "cloud admin console",
        ),
        PolicyRule::builtin(
            "aws console",
            PolicyAction::NoCloudVision,
            PolicyMatchTarget::Title,
            "cloud admin console",
        ),
        PolicyRule::builtin(
            "aws management console",
            PolicyAction::NoCloudVision,
            PolicyMatchTarget::Title,
            "cloud admin console",
        ),
        PolicyRule::builtin(
            "google cloud console",
            PolicyAction::NoCloudVision,
            PolicyMatchTarget::Title,
            "cloud admin console",
        ),
        PolicyRule::builtin(
            "password",
            PolicyAction::NoCloudVision,
            PolicyMatchTarget::Title,
            "credential window",
        ),
        PolicyRule::builtin(
            "credential",
            PolicyAction::NoCloudVision,
            PolicyMatchTarget::Title,
            "credential window",
        ),
        PolicyRule::builtin(
            "private key",
            PolicyAction::NoCloudVision,
            PolicyMatchTarget::Title,
            "private key window",
        ),
        PolicyRule::builtin(
            ".env",
            PolicyAction::NoCloudVision,
            PolicyMatchTarget::Title,
            "environment secrets",
        ),
        PolicyRule::builtin(
            "incognito",
            PolicyAction::NoCloudVision,
            PolicyMatchTarget::Title,
            "private browser",
        ),
        PolicyRule::builtin(
            "inprivate",
            PolicyAction::NoCloudVision,
            PolicyMatchTarget::Title,
            "private browser",
        ),
    ]
}

/// Resolve the default policy config file path inside `runtime_dir`.
pub fn default_policy_path(runtime_dir: &Path) -> PathBuf {
    if let Ok(path) = std::env::var(ENV_APP_POLICY_FILE) {
        let trimmed = path.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let toml_path = runtime_dir.join("app_policy.toml");
    if toml_path.exists() {
        return toml_path;
    }
    runtime_dir.join("app_policy.json")
}

/// Returns true if a brain spec targets a remote/cloud LLM provider rather than
/// a local/offline provider.
pub fn is_cloud_provider(brain_spec: &str) -> bool {
    let provider = brain_spec
        .split(':')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    !matches!(
        provider.as_str(),
        "" | "local" | "fake" | "ollama" | "llamacpp" | "llama.cpp" | "lmstudio" | "fixture"
    )
}

/// Deterministic Rust-side per-app privacy & permission policy engine.
#[derive(Debug, Clone)]
pub struct AppPolicyEngine {
    enabled: bool,
    config_path: Option<PathBuf>,
    builtin_rules: Vec<PolicyRule>,
    custom_rules: Vec<PolicyRule>,
}

impl Default for AppPolicyEngine {
    fn default() -> Self {
        Self::disabled()
    }
}

impl AppPolicyEngine {
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            config_path: None,
            builtin_rules: builtin_default_rules(),
            custom_rules: Vec::new(),
        }
    }

    pub fn new(enabled: bool, config_path: Option<PathBuf>, custom_rules: Vec<PolicyRule>) -> Self {
        let custom_rules = custom_rules
            .into_iter()
            .map(|mut r| {
                r.builtin = false;
                r
            })
            .collect();
        Self {
            enabled,
            config_path,
            builtin_rules: builtin_default_rules(),
            custom_rules,
        }
    }

    /// Construct from `SAIVA_APP_POLICY` and `SAIVA_APP_POLICY_FILE` (default
    /// `<runtime_dir>/app_policy.json` or `app_policy.toml`).
    pub fn from_env(runtime_dir: &Path) -> Self {
        let enabled = env_flag_enabled(ENV_APP_POLICY);
        let path = default_policy_path(runtime_dir);
        let custom_rules = if path.exists() {
            load_rules_file(&path).unwrap_or_else(|err| {
                tracing::warn!(path = %path.display(), error = %err, "failed to load app policy file");
                Vec::new()
            })
        } else {
            Vec::new()
        };
        Self::new(enabled, Some(path), custom_rules)
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn config_path(&self) -> Option<&Path> {
        self.config_path.as_deref()
    }

    /// Effective rule set: built-in defaults (except any exact pattern+target
    /// overridden by a custom rule) followed by custom rules.
    pub fn effective_rules(&self) -> Vec<PolicyRule> {
        let mut rules: Vec<PolicyRule> = self
            .builtin_rules
            .iter()
            .filter(|b| {
                !self.custom_rules.iter().any(|c| {
                    c.pattern.eq_ignore_ascii_case(&b.pattern)
                        && (c.target == b.target || c.target == PolicyMatchTarget::Any)
                })
            })
            .cloned()
            .collect();
        rules.extend(self.custom_rules.iter().cloned());
        rules
    }

    /// Evaluate the policy for the active app and window title.
    /// When the engine is disabled, returns `PolicyDecisionKind::Disabled`.
    pub fn evaluate(&self, app: Option<&str>, title: Option<&str>) -> PolicyEvaluation {
        if !self.enabled {
            return PolicyEvaluation {
                enabled: false,
                decision: PolicyDecisionKind::Disabled,
                matched_rule: None,
                app: app.map(str::to_string),
                title: title.map(str::to_string),
            };
        }
        self.evaluate_rules(app, title, true)
    }

    /// Evaluate the rules regardless of `enabled` (for `saiva policy check`),
    /// while reporting whether the engine is currently enabled.
    pub fn evaluate_preview(&self, app: Option<&str>, title: Option<&str>) -> PolicyEvaluation {
        self.evaluate_rules(app, title, self.enabled)
    }

    fn evaluate_rules(
        &self,
        app: Option<&str>,
        title: Option<&str>,
        enabled: bool,
    ) -> PolicyEvaluation {
        let mut best: Option<PolicyRule> = None;
        for rule in self.effective_rules() {
            if rule.matches(app, title) {
                let replace = match &best {
                    None => true,
                    Some(prev) => rule.action > prev.action,
                };
                if replace {
                    best = Some(rule);
                }
            }
        }
        let decision = best
            .as_ref()
            .map(|r| PolicyDecisionKind::from(r.action))
            .unwrap_or(PolicyDecisionKind::Allow);
        PolicyEvaluation {
            enabled,
            decision,
            matched_rule: best,
            app: app.map(str::to_string),
            title: title.map(str::to_string),
        }
    }

    /// Add or update a custom rule and persist to `config_path` if configured.
    pub fn set_rule(
        &mut self,
        pattern: impl Into<String>,
        action: PolicyAction,
        target: PolicyMatchTarget,
    ) -> Result<PolicyRule, CoreError> {
        let pattern = pattern.into().trim().to_string();
        if pattern.is_empty() {
            return Err(CoreError::Backend("policy pattern cannot be empty".into()));
        }
        let rule = PolicyRule::custom(pattern.clone(), action, target);
        if let Some(existing) = self
            .custom_rules
            .iter_mut()
            .find(|r| r.pattern.eq_ignore_ascii_case(&pattern) && r.target == target)
        {
            *existing = rule.clone();
        } else {
            self.custom_rules.push(rule.clone());
        }
        self.save()?;
        Ok(rule)
    }

    /// Remove custom rule(s) matching `pattern` (case-insensitive) and persist.
    pub fn remove_rule(&mut self, pattern: &str) -> Result<bool, CoreError> {
        let pat = pattern.trim();
        let before = self.custom_rules.len();
        self.custom_rules
            .retain(|r| !r.pattern.eq_ignore_ascii_case(pat));
        let removed = self.custom_rules.len() < before;
        if removed {
            self.save()?;
        }
        Ok(removed)
    }

    pub fn save(&self) -> Result<(), CoreError> {
        let Some(path) = &self.config_path else {
            return Ok(());
        };
        save_rules_file(path, &self.custom_rules)
    }

    pub fn summary(&self) -> PolicyStatusSummary {
        let effective = self.effective_rules();
        PolicyStatusSummary {
            enabled: self.enabled,
            config_path: self
                .config_path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            builtin_rules: self.builtin_rules.len(),
            custom_rules: self.custom_rules.len(),
            total_rules: effective.len(),
        }
    }
}

/// Load custom rules from a JSON or TOML file.
pub fn load_rules_file(path: &Path) -> Result<Vec<PolicyRule>, CoreError> {
    let raw = std::fs::read_to_string(path).map_err(|e| CoreError::Backend(e.to_string()))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    let parsed: PolicyConfigFile = if ext.as_deref() == Some("toml") {
        toml::from_str(trimmed).map_err(|e| CoreError::Backend(e.to_string()))?
    } else if ext.as_deref() == Some("json") {
        serde_json::from_str(trimmed).map_err(|e| CoreError::Backend(e.to_string()))?
    } else {
        serde_json::from_str(trimmed)
            .or_else(|_| toml::from_str(trimmed))
            .map_err(|e| CoreError::Backend(e.to_string()))?
    };
    Ok(parsed
        .rules
        .into_iter()
        .map(|mut r| {
            r.builtin = false;
            r
        })
        .collect())
}

/// Save custom rules to a JSON or TOML file (based on file extension; defaults to JSON).
pub fn save_rules_file(path: &Path, rules: &[PolicyRule]) -> Result<(), CoreError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| CoreError::Backend(e.to_string()))?;
        }
    }
    let cfg = PolicyConfigFile {
        rules: rules.to_vec(),
    };
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    let content = if ext.as_deref() == Some("toml") {
        toml::to_string_pretty(&cfg).map_err(|e| CoreError::Backend(e.to_string()))?
    } else {
        serde_json::to_string_pretty(&cfg).map_err(|e| CoreError::Backend(e.to_string()))?
    };
    std::fs::write(path, content).map_err(|e| CoreError::Backend(e.to_string()))
}

/// Case-insensitive substring, glob (`*`, `?`), and simple `|` alternation matcher.
/// Pure Rust with zero regex dependencies and linear/bounded runtime.
pub fn pattern_matches(pattern: &str, haystack: &str) -> bool {
    let p = pattern.trim().to_ascii_lowercase();
    let h = haystack.to_ascii_lowercase();
    if p.is_empty() || h.is_empty() {
        return false;
    }
    for branch in p.split('|') {
        let b = branch.trim();
        if b.is_empty() {
            continue;
        }
        if b.contains('*') || b.contains('?') {
            if glob_match(b.as_bytes(), h.as_bytes()) {
                return true;
            }
        } else if h.contains(b) {
            return true;
        }
    }
    false
}

fn glob_match(pat: &[u8], text: &[u8]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;
    while ti < text.len() {
        if pi < pat.len() && (pat[pi] == b'?' || pat[pi] == text[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == b'*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == b'*' {
        pi += 1;
    }
    pi == pat.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_engine_returns_disabled() {
        let engine = AppPolicyEngine::disabled();
        let eval = engine.evaluate(Some("1password.exe"), Some("1Password"));
        assert!(!eval.enabled);
        assert_eq!(eval.decision, PolicyDecisionKind::Disabled);
    }

    #[test]
    fn builtin_rules_block_password_managers_and_redact_banking() {
        let engine = AppPolicyEngine::new(true, None, Vec::new());
        let pw = engine.evaluate(Some("1Password.exe"), Some("Vault"));
        assert_eq!(pw.decision, PolicyDecisionKind::Block);

        let bank = engine.evaluate(Some("chrome.exe"), Some("HDFC NetBanking - Login"));
        assert_eq!(bank.decision, PolicyDecisionKind::NoCloudVision);

        let notepad = engine.evaluate(Some("notepad.exe"), Some("notes.txt - Notepad"));
        assert_eq!(notepad.decision, PolicyDecisionKind::Allow);
    }

    #[test]
    fn precedence_prefers_block_over_no_cloud_vision_over_allow() {
        let engine = AppPolicyEngine::new(
            true,
            None,
            vec![
                PolicyRule::custom("chrome", PolicyAction::Allow, PolicyMatchTarget::App),
                PolicyRule::custom(
                    "portal",
                    PolicyAction::NoCloudVision,
                    PolicyMatchTarget::Title,
                ),
                PolicyRule::custom("admin*", PolicyAction::Block, PolicyMatchTarget::Title),
            ],
        );
        let eval = engine.evaluate(Some("chrome.exe"), Some("Admin Portal"));
        assert_eq!(eval.decision, PolicyDecisionKind::Block);
    }

    #[test]
    fn cloud_provider_detection() {
        assert!(is_cloud_provider("openai:gpt-4.1"));
        assert!(is_cloud_provider("anthropic:claude-3-7-sonnet"));
        assert!(is_cloud_provider("gemini:2.5-pro"));
        assert!(!is_cloud_provider("local:direct"));
        assert!(!is_cloud_provider("fake:demo"));
        assert!(!is_cloud_provider("ollama:llama3.2"));
    }
}
