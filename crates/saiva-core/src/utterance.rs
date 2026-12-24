//! Incremental / partial utterance handling.
//!
//! Speculative work is limited to an explicit allow-list of non-destructive
//! actions. Typing, shell/open, Enter, delete, and any state-mutating desktop
//! action wait for the final transcript and the full Confirm / safety gates.

use saiva_protocol::Command;

use crate::instant::{instant_command, session_reflex, SessionReflex};

/// What a partial transcript is allowed to do before the utterance ends.
#[derive(Debug, Clone, PartialEq)]
pub enum PartialAction {
    /// Show the partial text; do not execute.
    Preview,
    /// Safe local reflex that does not mutate desktop state.
    SafeReflex(SessionReflex),
    /// Allow-listed non-destructive command (scroll / hover / say / wait / guide).
    SafeCommand(Command),
    /// Must wait for the final utterance.
    WaitForFinal,
}

/// Commands that may run from a partial transcript.
pub fn is_speculative_safe_command(cmd: &Command) -> bool {
    matches!(
        cmd,
        Command::Scroll { .. }
            | Command::Swipe { .. }
            | Command::Hover { .. }
            | Command::Move { .. }
            | Command::Say { .. }
            | Command::Wait { .. }
            | Command::Guide(_)
            | Command::Done { .. }
    )
}

/// Risky / mutating work that must never run from a partial transcript.
pub fn partial_must_wait(cmd: &Command) -> bool {
    !is_speculative_safe_command(cmd)
}

/// Classify a partial transcript. Default is preview-only.
pub fn classify_partial(text: &str) -> PartialAction {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return PartialAction::Preview;
    }
    if let Some(reflex) = session_reflex(trimmed) {
        return match reflex {
            SessionReflex::Stop | SessionReflex::Pause | SessionReflex::Cancel => {
                PartialAction::SafeReflex(reflex)
            }
            // Resume / Confirm must wait: Confirm cannot be approved by voice,
            // and Resume should not race a still-open utterance.
            SessionReflex::Resume | SessionReflex::Confirm => PartialAction::WaitForFinal,
        };
    }
    if let Some(cmd) = instant_command(trimmed) {
        if is_speculative_safe_command(&cmd) {
            return PartialAction::SafeCommand(cmd);
        }
        return PartialAction::WaitForFinal;
    }
    if let Some(cmd) = spoken_safe_scroll(trimmed) {
        return PartialAction::SafeCommand(cmd);
    }
    // Natural-language planner requests always wait for the final transcript.
    PartialAction::WaitForFinal
}

/// Spoken scroll is non-destructive and allow-listed for speculative execution.
/// Other natural-language requests still go to the planner after the final
/// transcript (scroll is no longer an instant command).
fn spoken_safe_scroll(text: &str) -> Option<Command> {
    match crate::instant::trim_spoken(text)
        .to_ascii_lowercase()
        .as_str()
    {
        "scroll down" => Some(Command::Swipe {
            dir: saiva_protocol::ScrollDir::Down,
            amount: 3,
        }),
        "scroll up" => Some(Command::Swipe {
            dir: saiva_protocol::ScrollDir::Up,
            amount: 3,
        }),
        _ => None,
    }
}

/// Coalesce a speculative partial with the final transcript so the same
/// command is not executed twice.
pub fn coalesce_partial_and_final(partial: Option<&str>, final_text: &str) -> CoalescedUtterance {
    let final_trim = final_text.trim();
    let Some(partial) = partial.map(str::trim).filter(|s| !s.is_empty()) else {
        return CoalescedUtterance {
            text: final_trim.to_string(),
            speculative_already_applied: false,
        };
    };
    let same = normalize_cmp(partial) == normalize_cmp(final_trim)
        || normalize_cmp(final_trim).starts_with(&normalize_cmp(partial));
    CoalescedUtterance {
        text: final_trim.to_string(),
        speculative_already_applied: same
            && matches!(
                classify_partial(partial),
                PartialAction::SafeCommand(_) | PartialAction::SafeReflex(_)
            ),
    }
}

fn normalize_cmp(text: &str) -> String {
    text.trim()
        .trim_end_matches(['.', '!', '?', ',', ';', ':'])
        .to_ascii_lowercase()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoalescedUtterance {
    pub text: String,
    pub speculative_already_applied: bool,
}

/// Track speculative work so a later final transcript can skip a duplicate.
#[derive(Debug, Default, Clone)]
pub struct SpeculativeTurn {
    pub partial: Option<String>,
    pub applied: Option<PartialAction>,
}

impl SpeculativeTurn {
    pub fn note_partial(&mut self, text: &str) -> PartialAction {
        let action = classify_partial(text);
        self.partial = Some(text.to_string());
        self.applied = Some(action.clone());
        action
    }

    pub fn retract(&mut self) {
        self.partial = None;
        self.applied = None;
    }

    pub fn finish(&mut self, final_text: &str) -> CoalescedUtterance {
        let coalesced = coalesce_partial_and_final(self.partial.as_deref(), final_text);
        self.retract();
        coalesced
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use saiva_protocol::ScrollDir;

    #[test]
    fn typing_enter_open_and_delete_wait_for_final() {
        assert_eq!(classify_partial("type hello"), PartialAction::WaitForFinal);
        assert_eq!(classify_partial("press enter"), PartialAction::WaitForFinal);
        assert_eq!(
            classify_partial("open notepad"),
            PartialAction::WaitForFinal
        );
        assert_eq!(classify_partial("delete this"), PartialAction::WaitForFinal);
        assert!(partial_must_wait(&Command::Type {
            text: "secret".into()
        }));
        assert!(partial_must_wait(&Command::Press {
            keys: vec!["enter".into()]
        }));
        assert!(partial_must_wait(&Command::Open {
            target: "notepad".into(),
            browser: None,
        }));
    }

    #[test]
    fn scroll_and_stop_are_allow_listed() {
        match classify_partial("scroll down") {
            PartialAction::SafeCommand(Command::Swipe { dir, .. }) => {
                assert_eq!(dir, ScrollDir::Down);
            }
            other => panic!("expected safe scroll, got {other:?}"),
        }
        assert_eq!(
            classify_partial("stop"),
            PartialAction::SafeReflex(SessionReflex::Stop)
        );
        assert!(is_speculative_safe_command(&Command::Say {
            text: "ok".into()
        }));
    }

    #[test]
    fn coalesce_skips_duplicate_safe_partial() {
        let mut turn = SpeculativeTurn::default();
        turn.note_partial("scroll down");
        let done = turn.finish("scroll down.");
        assert!(done.speculative_already_applied);
        assert_eq!(done.text, "scroll down.");

        let mut turn = SpeculativeTurn::default();
        turn.note_partial("type hunter2");
        let done = turn.finish("type hunter2");
        assert!(!done.speculative_already_applied);
    }
}
