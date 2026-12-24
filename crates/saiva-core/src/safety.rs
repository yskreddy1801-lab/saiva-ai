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
            if (node.is_password || password_like_node(node))
                && matches!(
                    cmd,
                    Command::Type { .. }
                        | Command::TypeElement { .. }
                        | Command::ClickElement { .. }
                        | Command::PressElement { .. }
                )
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
/// Coordinate clicks hit-test `nodes` at `(x, y)`; `#N` actions look up node `N`.
/// Both fall back to `focused` when nothing matches.
pub fn target_node_for_command<'a>(
    cmd: &Command,
    focused: Option<&'a AccessibilityNode>,
    nodes: &'a [AccessibilityNode],
) -> Option<&'a AccessibilityNode> {
    match cmd {
        Command::Click { x, y, .. } | Command::Double { x, y } => {
            hit_test_node(nodes, *x, *y).or(focused)
        }
        Command::ClickElement { id, .. }
        | Command::PressElement { id }
        | Command::TypeElement { id, .. } => nodes.iter().find(|n| n.id == *id).or(focused),
        _ => focused,
    }
}

pub fn is_risky(cmd: &Command, focused: Option<&AccessibilityNode>) -> bool {
    if let Some(node) = focused {
        if crate::risk::destructive_label(&node.name) {
            return true;
        }
    }
    let ctx = crate::risk::RiskContext {
        node: focused,
        ..crate::risk::RiskContext::default()
    };
    matches!(
        crate::risk::classify_risk(cmd, &ctx),
        crate::risk::RiskVerdict::Confirm { .. } | crate::risk::RiskVerdict::Deny { .. }
    ) || match cmd {
        Command::Press { keys } => risky_chord(keys),
        Command::Hold { key } => destructive_hold(key),
        Command::Type { text } | Command::TypeElement { text, .. } => {
            shell_like(text) || text.contains('\n') || text.contains('\r')
        }
        Command::Open { target, .. } => {
            crate::risk::destructive_label(target) || remote_launch_target(target)
        }
        Command::PressElement { .. } => focused
            .map(|n| crate::risk::destructive_label(&n.name))
            .unwrap_or(false),
        _ => false,
    }
}

fn password_like_node(node: &AccessibilityNode) -> bool {
    let name = node.name.to_ascii_lowercase();
    let role = node.role.to_ascii_lowercase();
    role.contains("password") || name.contains("password") || name.contains("passwd")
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
        || has("enter")
        || has("return")
        || has("alt") && has("f4")
        || has("ctrl") && (has("w") || has("q"))
}

fn destructive_hold(key: &str) -> bool {
    matches!(
        key.trim().to_ascii_lowercase().as_str(),
        "delete" | "del" | "backspace" | "back"
    )
}

/// UNC / remote launch targets can run code from another machine.
pub fn remote_launch_target(target: &str) -> bool {
    let t = target.trim().trim_matches('"');
    let lower = t.to_ascii_lowercase();
    lower.starts_with("\\\\")
        || lower.starts_with("//")
        || lower.starts_with("file://")
        || lower.contains("\\??\\unc\\")
        || lower.starts_with("\\\\?\\unc\\")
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

    fn named(id: u32, name: &str, is_password: bool) -> AccessibilityNode {
        AccessibilityNode {
            id,
            name: name.into(),
            role: "button".into(),
            bounds: (0, 0, 10, 10),
            is_password,
            enabled: true,
        }
    }

    fn element_nodes() -> Vec<AccessibilityNode> {
        vec![
            named(1, "Search", false),
            named(2, "Secret", true),
            named(3, "Delete", false),
            named(4, "Send", false),
            named(5, "Cancel", false),
        ]
    }

    fn decide(cmd: &Command, focused_id: u32) -> SafetyDecision {
        let nodes = element_nodes();
        let focused = nodes.iter().find(|n| n.id == focused_id);
        let target = target_node_for_command(cmd, focused, &nodes);
        SafetyGate::default().evaluate(cmd, ExecutionMode::Drive, Origin::Model, target)
    }

    fn click_id(id: u32) -> Command {
        Command::ClickElement {
            id,
            button: MouseButton::Left,
            count: 1,
        }
    }

    #[test]
    fn click_element_on_destructive_label_confirms_when_focus_is_benign() {
        assert!(matches!(
            decide(&click_id(3), 1),
            SafetyDecision::Confirm { .. }
        ));
    }

    #[test]
    fn press_element_on_destructive_label_confirms() {
        assert!(matches!(
            decide(&Command::PressElement { id: 4 }, 1),
            SafetyDecision::Confirm { .. }
        ));
    }

    #[test]
    fn click_element_on_safe_button_ignores_destructive_or_password_focus() {
        assert_eq!(decide(&click_id(1), 3), SafetyDecision::Allow);
        assert_eq!(decide(&click_id(5), 2), SafetyDecision::Allow);
    }

    #[test]
    fn type_element_on_password_node_is_denied_when_focus_is_not() {
        let cmd = Command::TypeElement {
            id: 2,
            text: "x".into(),
        };
        assert!(matches!(decide(&cmd, 1), SafetyDecision::Deny { .. }));
    }

    #[test]
    fn unknown_element_id_falls_back_to_focused() {
        let nodes = element_nodes();
        let hit = target_node_for_command(&click_id(99), Some(&nodes[2]), &nodes);
        assert_eq!(hit.map(|n| n.id), Some(3));
        assert!(matches!(
            decide(&click_id(99), 3),
            SafetyDecision::Confirm { .. }
        ));
    }

    #[test]
    fn enter_hold_delete_and_unc_open_require_confirm() {
        let gate = SafetyGate::default();
        assert!(matches!(
            gate.evaluate(
                &Command::Press {
                    keys: vec!["enter".into()]
                },
                ExecutionMode::Drive,
                Origin::Model,
                None
            ),
            SafetyDecision::Confirm { .. }
        ));
        assert!(matches!(
            gate.evaluate(
                &Command::Hold {
                    key: "delete".into()
                },
                ExecutionMode::Drive,
                Origin::LocalUser,
                None
            ),
            SafetyDecision::Confirm { .. }
        ));
        assert!(matches!(
            gate.evaluate(
                &Command::Open {
                    target: r"\\fileserver\share\tool.exe".into(),
                    browser: None,
                },
                ExecutionMode::Drive,
                Origin::Model,
                None
            ),
            SafetyDecision::Confirm { .. }
        ));
        assert_eq!(
            gate.evaluate(
                &Command::Press {
                    keys: vec!["tab".into()]
                },
                ExecutionMode::Drive,
                Origin::Model,
                None
            ),
            SafetyDecision::Allow
        );
        assert_eq!(
            gate.evaluate(
                &Command::Open {
                    target: "notepad".into(),
                    browser: None,
                },
                ExecutionMode::Drive,
                Origin::Model,
                None
            ),
            SafetyDecision::Allow
        );
        let bare = Command::Open {
            target: "https://youtube.com".into(),
            browser: None,
        };
        let targeted = Command::Open {
            target: "https://youtube.com".into(),
            browser: Some("Google Chrome".into()),
        };
        assert_eq!(
            gate.evaluate(&bare, ExecutionMode::Drive, Origin::Model, None),
            gate.evaluate(&targeted, ExecutionMode::Drive, Origin::Model, None)
        );
        assert!(matches!(
            gate.evaluate(
                &Command::Open {
                    target: "https://youtube.com".into(),
                    browser: Some("Google Chrome".into()),
                },
                ExecutionMode::ConfirmAll,
                Origin::Model,
                None
            ),
            SafetyDecision::Confirm { .. }
        ));
        assert!(matches!(
            gate.evaluate(
                &Command::Open {
                    target: r"\\fileserver\share\tool.exe".into(),
                    browser: Some("Google Chrome".into()),
                },
                ExecutionMode::Drive,
                Origin::Model,
                None
            ),
            SafetyDecision::Confirm { .. }
        ));
    }

    #[test]
    fn guest_is_denied_click_element_on_destructive_label() {
        let nodes = element_nodes();
        let cmd = click_id(3);
        let target = target_node_for_command(&cmd, Some(&nodes[0]), &nodes);
        let guest = ActiveSpeaker {
            id: "visitor".into(),
            name: "visitor".into(),
            role: SpeakerRole::Guest,
        };
        assert!(matches!(
            SafetyGate::default().evaluate_with_speaker(
                &cmd,
                ExecutionMode::Drive,
                Origin::Model,
                target,
                Some(&guest),
            ),
            SafetyDecision::Deny { .. }
        ));
    }
}
