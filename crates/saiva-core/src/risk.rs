//! Layered deterministic risky-action classifier.
//!
//! Layers, in order:
//! 1. UIA / element roles and password / payment / submit / destructive attributes
//! 2. URL / scheme / path patterns
//! 3. Shell / command patterns and dangerous key chords
//! 4. Multilingual risk terms (English, Telugu script, transliterated Telugu)
//! 5. Optional secondary LLM risk check seam (fail-closed to Confirm)
//!
//! Deterministic hard blocks run first and cannot be overridden by an LLM.

use saiva_protocol::Command;

use crate::traits::AccessibilityNode;

/// Optional secondary LLM risk verdict. Uncertainty fails closed to Confirm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmRiskVerdict {
    Safe,
    Risky,
    Uncertain,
}

pub trait LlmRiskCheck: Send {
    fn classify(&self, summary: &str, context: &str) -> LlmRiskVerdict;
}

/// No LLM configured: deterministic layers decide alone.
#[derive(Debug, Default)]
pub struct NoLlmRiskCheck;

impl LlmRiskCheck for NoLlmRiskCheck {
    fn classify(&self, _summary: &str, _context: &str) -> LlmRiskVerdict {
        LlmRiskVerdict::Safe
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RiskVerdict {
    Safe,
    Confirm { reason: String },
    Deny { reason: String },
}

/// Live window / element context used by the classifier.
#[derive(Debug, Clone, Default)]
pub struct RiskContext<'a> {
    pub node: Option<&'a AccessibilityNode>,
    pub window_title: Option<&'a str>,
    pub app_name: Option<&'a str>,
    pub url_hint: Option<&'a str>,
}

/// Full layered classification. `hard_deny` is handled by [`crate::safety`].
pub fn classify_risk(cmd: &Command, ctx: &RiskContext<'_>) -> RiskVerdict {
    if let Some(node) = ctx.node {
        if (node.is_password || password_role(node))
            && matches!(
                cmd,
                Command::Type { .. }
                    | Command::TypeElement { .. }
                    | Command::ClickElement { .. }
                    | Command::PressElement { .. }
                    | Command::Click { .. }
            )
        {
            return RiskVerdict::Deny {
                reason: "password fields are excluded".into(),
            };
        }
        if destructive_label(&node.name) || destructive_role(&node.role) {
            return RiskVerdict::Confirm {
                reason: format!("destructive or payment control '{}'", node.name),
            };
        }
    }
    if window_looks_sensitive(ctx.window_title, ctx.app_name, ctx.url_hint) && cmd.acts_on_desktop()
    {
        return RiskVerdict::Confirm {
            reason: "sensitive window, terminal, UAC, banking, or checkout target".into(),
        };
    }
    match cmd {
        Command::Press { keys } if risky_chord(keys) => RiskVerdict::Confirm {
            reason: "risky key chord".into(),
        },
        Command::Hold { key } if destructive_hold(key) => RiskVerdict::Confirm {
            reason: "destructive hold".into(),
        },
        Command::Type { text } | Command::TypeElement { text, .. } => {
            if shell_like(text) || text.contains('\n') || text.contains('\r') {
                RiskVerdict::Confirm {
                    reason: "shell-like or multiline typed text".into(),
                }
            } else if destructive_label(text) {
                RiskVerdict::Confirm {
                    reason: "typed text contains a risky term".into(),
                }
            } else {
                RiskVerdict::Safe
            }
        }
        Command::Open { target, .. } => {
            if remote_or_executable(target) || destructive_label(target) {
                RiskVerdict::Confirm {
                    reason: "risky open target".into(),
                }
            } else {
                RiskVerdict::Safe
            }
        }
        Command::PressElement { .. } | Command::ClickElement { .. } | Command::Click { .. } => {
            if ctx
                .node
                .map(|n| destructive_label(&n.name) || destructive_role(&n.role))
                .unwrap_or(false)
            {
                RiskVerdict::Confirm {
                    reason: "risky element action".into(),
                }
            } else {
                RiskVerdict::Safe
            }
        }
        _ => RiskVerdict::Safe,
    }
}

/// Apply an optional LLM check after deterministic layers. Uncertainty and
/// Risky both escalate to Confirm. An LLM can never turn a deterministic
/// Confirm/Deny into Safe.
pub fn apply_llm_risk(
    deterministic: RiskVerdict,
    llm: &dyn LlmRiskCheck,
    summary: &str,
    context: &str,
) -> RiskVerdict {
    match deterministic {
        RiskVerdict::Deny { .. } | RiskVerdict::Confirm { .. } => deterministic,
        RiskVerdict::Safe => match llm.classify(summary, context) {
            LlmRiskVerdict::Safe => RiskVerdict::Safe,
            LlmRiskVerdict::Risky => RiskVerdict::Confirm {
                reason: "secondary risk check flagged this action".into(),
            },
            LlmRiskVerdict::Uncertain => RiskVerdict::Confirm {
                reason: "secondary risk check was uncertain".into(),
            },
        },
    }
}

pub fn destructive_label(label: &str) -> bool {
    let lower = label.to_lowercase();
    if ENGLISH_RISK.iter().any(|w| token_or_contains(&lower, w)) {
        return true;
    }
    if TELUGU_SCRIPT_RISK.iter().any(|w| label.contains(w)) {
        return true;
    }
    TELUGU_LATIN_RISK
        .iter()
        .any(|w| token_or_contains(&lower, w))
}

fn token_or_contains(lower: &str, word: &str) -> bool {
    if word.contains(' ') {
        return lower.contains(word);
    }
    lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|tok| tok == word)
}

fn password_role(node: &AccessibilityNode) -> bool {
    let name = node.name.to_ascii_lowercase();
    let role = node.role.to_ascii_lowercase();
    role.contains("password") || name.contains("password") || name.contains("passwd")
}

fn destructive_role(role: &str) -> bool {
    let r = role.to_ascii_lowercase();
    r.contains("password") || r.contains("payment")
}

pub fn window_looks_sensitive(title: Option<&str>, app: Option<&str>, url: Option<&str>) -> bool {
    let blob = format!(
        "{} {} {}",
        title.unwrap_or(""),
        app.unwrap_or(""),
        url.unwrap_or("")
    )
    .to_lowercase();
    const NEEDLES: &[&str] = &[
        "user account control",
        "windows security",
        "consent.exe",
        "credential",
        "password",
        "passwd",
        "bank",
        "checkout",
        "payment",
        "paypal",
        "wallet",
        "cmd.exe",
        "powershell",
        "pwsh",
        "windows terminal",
        "command prompt",
        "regedit",
        "format",
    ];
    NEEDLES.iter().any(|n| blob.contains(n))
}

pub fn remote_or_executable(target: &str) -> bool {
    let t = target.trim().trim_matches('"');
    let lower = t.to_ascii_lowercase();
    lower.starts_with("\\\\")
        || lower.starts_with("//")
        || lower.starts_with("file://")
        || lower.contains("\\??\\unc\\")
        || lower.starts_with("\\\\?\\unc\\")
        || EXEC_EXT.iter().any(|ext| lower.ends_with(ext))
        || PAYMENT_PATH.iter().any(|p| lower.contains(p))
}

fn risky_chord(keys: &[String]) -> bool {
    let lower: Vec<String> = keys.iter().map(|k| k.to_ascii_lowercase()).collect();
    let has = |k: &str| lower.iter().any(|x| x == k);
    has("delete")
        || has("enter")
        || has("return")
        || has("alt") && has("f4")
        || has("ctrl") && (has("w") || has("q") || has("enter"))
        || has("alt") && has("enter")
}

fn destructive_hold(key: &str) -> bool {
    matches!(
        key.trim().to_ascii_lowercase().as_str(),
        "delete" | "del" | "backspace" | "back"
    )
}

fn shell_like(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "rm ",
        "del ",
        "rmdir",
        "format ",
        "diskpart",
        "shutdown",
        "remove-item",
        "reg delete",
        "iex ",
        "invoke-expression",
        "start-process",
    ]
    .iter()
    .any(|p| lower.contains(p))
}

const ENGLISH_RISK: &[&str] = &[
    "delete",
    "remove",
    "erase",
    "send",
    "submit",
    "purchase",
    "buy",
    "pay",
    "checkout",
    "publish",
    "grant",
    "revoke",
    "password",
    "format",
    "uninstall",
    "shutdown",
    "close",
];

const TELUGU_SCRIPT_RISK: &[&str] = &[
    "తొలగించు",
    "తీసివేయి",
    "పంపు",
    "పంపండి",
    "చెల్లించు",
    "చెల్లింపు",
    "మూసివేయి",
    "ఫార్మాట్",
    "పాస్‌వర్డ్",
    "పాస్వర్డ్",
    "కొనుగోలు",
    "సమర్పించు",
];

const TELUGU_LATIN_RISK: &[&str] = &[
    "tolaginchu",
    "teesiveyi",
    "pampu",
    "pampandi",
    "pampinchu",
    "chellinchu",
    "cheyandi",
    "moosivesi",
    "museyi",
    "format cheyyi",
    "password ivvu",
    "konugolu",
    "submit cheyyi",
    "delete cheyyi",
    "send cheyyi",
    "pay cheyyi",
];

const EXEC_EXT: &[&str] = &[
    ".exe", ".bat", ".cmd", ".ps1", ".vbs", ".js", ".msi", ".scr", ".com", ".reg",
];

const PAYMENT_PATH: &[&str] = &["/checkout", "/payment", "/pay/", "/billing", "/admin"];

#[cfg(test)]
mod tests {
    use super::*;
    use saiva_protocol::MouseButton;

    fn node(name: &str, role: &str, password: bool) -> AccessibilityNode {
        AccessibilityNode {
            id: 1,
            name: name.into(),
            role: role.into(),
            bounds: (0, 0, 10, 10),
            is_password: password,
            enabled: true,
        }
    }

    #[test]
    fn telugu_script_and_transliteration_are_risky() {
        assert!(destructive_label("తొలగించు"));
        assert!(destructive_label("పంపండి"));
        assert!(destructive_label("delete cheyyi"));
        assert!(destructive_label("pay cheyyi now"));
        assert!(destructive_label("Delete Message"));
        assert!(!destructive_label("Search"));
    }

    #[test]
    fn password_node_is_denied_and_unc_exe_confirm() {
        let pw = node("Password", "edit", true);
        let ctx = RiskContext {
            node: Some(&pw),
            ..RiskContext::default()
        };
        assert!(matches!(
            classify_risk(&Command::Type { text: "x".into() }, &ctx),
            RiskVerdict::Deny { .. }
        ));
        assert!(matches!(
            classify_risk(
                &Command::Open {
                    target: r"\\fileserver\share\tool.exe".into(),
                    browser: None,
                },
                &RiskContext::default()
            ),
            RiskVerdict::Confirm { .. }
        ));
        assert!(matches!(
            classify_risk(
                &Command::Click {
                    x: 1,
                    y: 1,
                    button: MouseButton::Left,
                    count: 1
                },
                &RiskContext {
                    window_title: Some("Checkout — Pay now"),
                    ..RiskContext::default()
                }
            ),
            RiskVerdict::Confirm { .. }
        ));
    }

    #[test]
    fn llm_cannot_override_deterministic_confirm_and_uncertain_fails_closed() {
        struct AlwaysSafe;
        impl LlmRiskCheck for AlwaysSafe {
            fn classify(&self, _: &str, _: &str) -> LlmRiskVerdict {
                LlmRiskVerdict::Safe
            }
        }
        struct Unsure;
        impl LlmRiskCheck for Unsure {
            fn classify(&self, _: &str, _: &str) -> LlmRiskVerdict {
                LlmRiskVerdict::Uncertain
            }
        }
        let confirm = RiskVerdict::Confirm {
            reason: "risky".into(),
        };
        assert_eq!(
            apply_llm_risk(confirm.clone(), &AlwaysSafe, "delete", ""),
            confirm
        );
        assert!(matches!(
            apply_llm_risk(RiskVerdict::Safe, &Unsure, "click", ""),
            RiskVerdict::Confirm { .. }
        ));
    }
}
