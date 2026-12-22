use saiva_protocol::{Command, Origin};

use crate::mode::ExecutionMode;
use crate::speaker::{ActiveSpeaker, SpeakerRole};
use crate::traits::AccessibilityNode;

pub const CALM_GUARD_MS: u64 = 300;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SafetyDecision {
    Allow,
    Confirm { reason: String },
    Deny { reason: String },
}

#[derive(Debug, Default)]
pub struct SafetyGate {
    pub pending_confirm: Option<String>,
}

impl SafetyGate {
    pub fn evaluate(
        &self,
        cmd: &Command,
        mode: ExecutionMode,
        origin: Origin,
        focused: Option<&AccessibilityNode>,
    ) -> SafetyDecision {
        if mode == ExecutionMode::Guide && cmd.acts_on_desktop() {
            return SafetyDecision::Deny {
                reason: "guide mode never posts input".into(),
            };
        }
        if let Some(node) = focused {
            if node.is_password && matches!(cmd, Command::Type { .. } | Command::TypeElement { .. })
            {
                return SafetyDecision::Deny {
                    reason: "password fields are excluded".into(),
                };
            }
        }
        if hard_deny(cmd) {
            return SafetyDecision::Deny {
                reason: "hard-deny rule matched".into(),
            };
        }
        if !cmd.acts_on_desktop() {
            return SafetyDecision::Allow;
        }
        if mode == ExecutionMode::DryRun {
            return SafetyDecision::Allow;
        }
        if mode.requires_confirm_for_every_act() {
            return SafetyDecision::Confirm {
                reason: "confirm-all mode".into(),
            };
        }
        if is_risky(cmd, focused) {
            return SafetyDecision::Confirm {
                reason: "risky action".into(),
            };
        }
        let _ = origin;
        SafetyDecision::Allow
    }

    /// Evaluate a command taking an optional verified speaker's role into account.
    ///
    /// - `None` or `SpeakerRole::Owner`: standard safety rules (zero behavior change).
    /// - `SpeakerRole::ReadOnly`: observe/query only; any desktop input command is denied.
    /// - `SpeakerRole::Guest`: observe/query and safe non-destructive actions allowed;
    ///   risky/sensitive actions and launching applications require Owner.
    pub fn evaluate_with_speaker(
        &self,
        cmd: &Command,
        mode: ExecutionMode,
        origin: Origin,
        focused: Option<&AccessibilityNode>,
        speaker: Option<&ActiveSpeaker>,
    ) -> SafetyDecision {
        let base = self.evaluate(cmd, mode, origin, focused);
        if matches!(base, SafetyDecision::Deny { .. }) {
            return base;
        }
        let Some(speaker) = speaker else {
            return base;
        };
        match speaker.role {
            SpeakerRole::Owner => base,
            SpeakerRole::ReadOnly => {
                if cmd.acts_on_desktop() {
                    SafetyDecision::Deny {
                        reason: format!(
                            "speaker '{}' (read_only) is not permitted to perform desktop input",
                            speaker.name
                        ),
                    }
                } else {
                    base
                }
            }
            SpeakerRole::Guest => {
                if !cmd.acts_on_desktop() {
                    return base;
                }
                if is_risky(cmd, focused) || matches!(cmd, Command::Open { .. }) {
                    SafetyDecision::Deny {
                        reason: format!(
                            "speaker '{}' (guest) requires Owner role for sensitive actions",
                            speaker.name
                        ),
                    }
                } else {
                    base
                }
            }
        }
    }

    pub fn approve(&mut self, origin: Origin) -> Result<(), String> {
        if !origin.can_approve_confirm() {
            return Err(format!(
                "{origin:?} cannot approve Confirm; only a physical local HUD click can"
            ));
        }
        self.pending_confirm = None;
        Ok(())
    }
}

/// Hit-test cached UIA nodes at screen coordinate `(x, y)`, returning the
/// smallest (deepest/most specific) containing node with positive bounds.
pub fn hit_test_node(nodes: &[AccessibilityNode], x: i32, y: i32) -> Option<&AccessibilityNode> {
    nodes
        .iter()
        .filter(|n| {
            let (bx, by, bw, bh) = n.bounds;
            bw > 0 && bh > 0 && x >= bx && x < bx + bw && y >= by && y < by + bh
        })
        .min_by_key(|n| (n.bounds.2 as i64) * (n.bounds.3 as i64))
}

/// Resolve the UIA node most relevant to `cmd` for safety/risky-action checks.
/// For coordinate clicks, hit-test `nodes` at `(x, y)` first and fall back to `focused`.
pub fn target_node_for_command<'a>(
    cmd: &Command,
    focused: Option<&'a AccessibilityNode>,
    nodes: &'a [AccessibilityNode],
) -> Option<&'a AccessibilityNode> {
    match cmd {
        Command::Click { x, y, .. } => hit_test_node(nodes, *x, *y).or(focused),
        _ => focused,
    }
}

pub fn is_risky(cmd: &Command, focused: Option<&AccessibilityNode>) -> bool {
    if let Some(node) = focused {
        if destructive_label(&node.name) {
            return true;
        }
    }
    match cmd {
        Command::Press { keys } => risky_chord(keys),
        Command::Type { text } | Command::TypeElement { text, .. } => {
            shell_like(text) || text.contains('\n') || text.contains('\r')
        }
        Command::Open { target } => destructive_label(target),
        Command::PressElement { .. } => {
            focused.map(|n| destructive_label(&n.name)).unwrap_or(false)
        }
        _ => false,
    }
}

fn hard_deny(cmd: &Command) -> bool {
    match cmd {
        Command::Type { text } | Command::TypeElement { text, .. } => {
            let n = normalize_obfuscation(text);
            n.contains("rm -rf /")
                || n.contains("mkfs")
                || n.contains("dd if=")
                || n.contains(":(){:|:&};:")
                || (n.contains("curl") && n.contains("|") && n.contains("sh"))
        }
        _ => false,
    }
}

fn risky_chord(keys: &[String]) -> bool {
    let lower: Vec<String> = keys.iter().map(|k| k.to_ascii_lowercase()).collect();
    let has = |k: &str| lower.iter().any(|x| x == k);
    has("delete")
        || has("enter") && (has("ctrl") || has("alt"))
        || has("alt") && has("f4")
        || has("ctrl") && (has("w") || has("q"))
}

fn destructive_label(label: &str) -> bool {
    let lower = label.to_lowercase();
    [
        "delete", "remove", "erase", "send", "submit", "purchase", "buy", "pay", "checkout",
        "publish", "grant", "revoke", "password",
    ]
    .iter()
    .any(|w| {
        lower
            .split(|c: char| !c.is_alphanumeric())
            .any(|tok| tok == *w)
    })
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
    ]
    .iter()
    .any(|p| lower.contains(p))
}

fn normalize_obfuscation(text: &str) -> String {
    text.to_ascii_lowercase()
        .replace("$ifs", " ")
        .replace(['\\', '"', '\''], "")
}

#[cfg(test)]
mod tests {
    use super::*;
    use saiva_protocol::MouseButton;

    #[test]
    fn confirm_all_requires_confirm_for_clicks() {
        let gate = SafetyGate::default();
        let cmd = Command::Click {
            x: 1,
            y: 2,
            button: MouseButton::Left,
            count: 1,
        };
        assert!(matches!(
            gate.evaluate(&cmd, ExecutionMode::ConfirmAll, Origin::Model, None),
            SafetyDecision::Confirm { .. }
        ));
        assert_eq!(
            gate.evaluate(&cmd, ExecutionMode::Drive, Origin::Model, None),
            SafetyDecision::Allow
        );
    }

    #[test]
    fn mcp_cannot_approve_confirm() {
        let mut gate = SafetyGate {
            pending_confirm: Some("click".into()),
        };
        assert!(gate.approve(Origin::Mcp).is_err());
        assert!(gate.approve(Origin::Synthetic).is_err());
        assert!(gate.approve(Origin::LocalPhysical).is_ok());
    }

    #[test]
    fn guide_denies_desktop_actions() {
        let gate = SafetyGate::default();
        let cmd = Command::Type { text: "hi".into() };
        assert!(matches!(
            gate.evaluate(&cmd, ExecutionMode::Guide, Origin::Model, None),
            SafetyDecision::Deny { .. }
        ));
    }

    #[test]
    fn hit_test_picks_smallest_containing_node_and_flags_risky_click() {
        let gate = SafetyGate::default();
        let container = AccessibilityNode {
            id: 1,
            name: "Main Window".into(),
            role: "window".into(),
            bounds: (0, 0, 1920, 1080),
            is_password: false,
            enabled: true,
        };
        let delete_btn = AccessibilityNode {
            id: 2,
            name: "Delete Message".into(),
            role: "button".into(),
            bounds: (500, 300, 120, 40),
            is_password: false,
            enabled: true,
        };
        let cancel_btn = AccessibilityNode {
            id: 3,
            name: "Cancel".into(),
            role: "button".into(),
            bounds: (640, 300, 100, 40),
            is_password: false,
            enabled: true,
        };
        let focused_safe = AccessibilityNode {
            id: 4,
            name: "Search".into(),
            role: "edit".into(),
            bounds: (100, 50, 300, 32),
            is_password: false,
            enabled: true,
        };
        let nodes = vec![container, delete_btn, cancel_btn, focused_safe.clone()];

        let click_delete = Command::Click {
            x: 550,
            y: 320,
            button: MouseButton::Left,
            count: 1,
        };
        let hit = target_node_for_command(&click_delete, Some(&focused_safe), &nodes);
        assert_eq!(hit.map(|n| n.id), Some(2));
        assert!(matches!(
            gate.evaluate(&click_delete, ExecutionMode::Drive, Origin::Model, hit),
            SafetyDecision::Confirm { .. }
        ));

        let click_cancel = Command::Click {
            x: 680,
            y: 320,
            button: MouseButton::Left,
            count: 1,
        };
        let hit_safe = target_node_for_command(&click_cancel, Some(&focused_safe), &nodes);
        assert_eq!(hit_safe.map(|n| n.id), Some(3));
        assert_eq!(
            gate.evaluate(&click_cancel, ExecutionMode::Drive, Origin::Model, hit_safe),
            SafetyDecision::Allow
        );
    }
}
