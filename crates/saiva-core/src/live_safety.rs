//! Fresh per-action safety check immediately before dispatch.
//!
//! Plan-time checks are not enough: the foreground window, focused control,
//! or URL can change while a multi-step task is running.

use saiva_protocol::Command;

use crate::risk::{classify_risk, window_looks_sensitive, RiskContext, RiskVerdict};
use crate::safety::SafetyDecision;
use crate::traits::AccessibilityNode;

/// Snapshot of the live desktop immediately before an action.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveTarget {
    pub app: Option<String>,
    pub title: Option<String>,
    pub url_hint: Option<String>,
    pub focused_role: Option<String>,
    pub focused_name: Option<String>,
    pub focused_password: bool,
}

impl LiveTarget {
    pub fn from_parts(
        app: Option<String>,
        title: Option<String>,
        focused: Option<&AccessibilityNode>,
    ) -> Self {
        Self {
            url_hint: title.clone(),
            app,
            title,
            focused_role: focused.map(|n| n.role.clone()),
            focused_name: focused.map(|n| n.name.clone()),
            focused_password: focused.map(|n| n.is_password).unwrap_or(false),
        }
    }

    pub fn fingerprint(&self) -> String {
        format!(
            "{}|{}|{}|{}|{}",
            self.app.as_deref().unwrap_or(""),
            self.title.as_deref().unwrap_or(""),
            self.focused_role.as_deref().unwrap_or(""),
            self.focused_name.as_deref().unwrap_or(""),
            self.focused_password
        )
    }
}

/// Re-evaluate `cmd` against the live target. A shift onto a password box,
/// terminal, UAC prompt, banking/checkout page, or destructive dialog
/// escalates to Confirm (or Deny for password typing).
pub fn live_safety_check(
    cmd: &Command,
    planned: Option<&LiveTarget>,
    live: &LiveTarget,
    live_node: Option<&AccessibilityNode>,
) -> SafetyDecision {
    if live.focused_password
        && matches!(
            cmd,
            Command::Type { .. }
                | Command::TypeElement { .. }
                | Command::Click { .. }
                | Command::ClickElement { .. }
                | Command::PressElement { .. }
        )
    {
        return SafetyDecision::Deny {
            reason: "password fields are excluded".into(),
        };
    }

    let ctx = RiskContext {
        node: live_node,
        window_title: live.title.as_deref(),
        app_name: live.app.as_deref(),
        url_hint: live.url_hint.as_deref(),
    };
    match classify_risk(cmd, &ctx) {
        RiskVerdict::Deny { reason } => return SafetyDecision::Deny { reason },
        RiskVerdict::Confirm { reason } => return SafetyDecision::Confirm { reason },
        RiskVerdict::Safe => {}
    }

    if let Some(planned) = planned {
        let shifted = planned.fingerprint() != live.fingerprint();
        if shifted
            && (live.focused_password
                || window_looks_sensitive(
                    live.title.as_deref(),
                    live.app.as_deref(),
                    live.url_hint.as_deref(),
                )
                || live
                    .focused_name
                    .as_deref()
                    .map(crate::risk::destructive_label)
                    .unwrap_or(false))
        {
            return SafetyDecision::Confirm {
                reason: "live target shifted to a sensitive window or control".into(),
            };
        }
        if shifted && cmd.acts_on_desktop() && target_became_riskier(planned, live) {
            return SafetyDecision::Confirm {
                reason: "foreground target changed since the plan was made".into(),
            };
        }
    }
    SafetyDecision::Allow
}

fn target_became_riskier(planned: &LiveTarget, live: &LiveTarget) -> bool {
    let plan_sensitive = window_looks_sensitive(
        planned.title.as_deref(),
        planned.app.as_deref(),
        planned.url_hint.as_deref(),
    );
    let live_sensitive = window_looks_sensitive(
        live.title.as_deref(),
        live.app.as_deref(),
        live.url_hint.as_deref(),
    );
    (!plan_sensitive && live_sensitive) || (!planned.focused_password && live.focused_password)
}

#[cfg(test)]
mod tests {
    use super::*;
    use saiva_protocol::MouseButton;

    fn click() -> Command {
        Command::Click {
            x: 10,
            y: 10,
            button: MouseButton::Left,
            count: 1,
        }
    }

    #[test]
    fn shift_to_password_or_checkout_escalates() {
        let planned = LiveTarget {
            app: Some("notepad.exe".into()),
            title: Some("Untitled".into()),
            url_hint: Some("Untitled".into()),
            focused_role: Some("edit".into()),
            focused_name: Some("Text".into()),
            focused_password: false,
        };
        let live = LiveTarget {
            app: Some("msedge.exe".into()),
            title: Some("Checkout — Pay now".into()),
            url_hint: Some("https://shop.example/checkout".into()),
            focused_role: Some("button".into()),
            focused_name: Some("Pay".into()),
            focused_password: false,
        };
        assert!(matches!(
            live_safety_check(&click(), Some(&planned), &live, None),
            SafetyDecision::Confirm { .. }
        ));

        let pw = LiveTarget {
            focused_password: true,
            focused_name: Some("Password".into()),
            focused_role: Some("edit".into()),
            ..planned.clone()
        };
        assert!(matches!(
            live_safety_check(
                &Command::Type {
                    text: "secret".into()
                },
                Some(&planned),
                &pw,
                None
            ),
            SafetyDecision::Deny { .. }
        ));
    }

    #[test]
    fn unchanged_benign_target_stays_allowed() {
        let t = LiveTarget {
            app: Some("notepad.exe".into()),
            title: Some("Untitled".into()),
            url_hint: Some("Untitled".into()),
            focused_role: Some("edit".into()),
            focused_name: Some("Text".into()),
            focused_password: false,
        };
        assert_eq!(
            live_safety_check(&click(), Some(&t), &t, None),
            SafetyDecision::Allow
        );
    }
}
