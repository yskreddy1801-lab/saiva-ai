//! Pure layout and input handling for the native quick-prompt popup.
//! Win32 window creation lives in `saiva-windows`; this module is Linux-testable.

use crate::session::SessionState;
use crate::steer::{accept_steer, SteerAccept};

pub const QUICK_PROMPT_W: i32 = 520;
pub const QUICK_PROMPT_H: i32 = 148;
pub const QUICK_PROMPT_MARGIN: i32 = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuickPromptLayout {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub edit_x: i32,
    pub edit_y: i32,
    pub edit_w: i32,
    pub edit_h: i32,
    pub status_y: i32,
}

/// Place the popup near the top-center of the work area.
pub fn layout_quick_prompt(screen_w: i32, screen_h: i32, dpi: u32) -> QuickPromptLayout {
    let scale = |v: i32| ((v as i64 * dpi.max(96) as i64) / 96) as i32;
    let w = scale(QUICK_PROMPT_W).min(screen_w.saturating_sub(scale(QUICK_PROMPT_MARGIN) * 2));
    let h = scale(QUICK_PROMPT_H);
    let x = ((screen_w - w) / 2).max(0);
    let y = scale(72).min(screen_h.saturating_sub(h).max(0));
    QuickPromptLayout {
        x,
        y,
        w,
        h,
        edit_x: scale(16),
        edit_y: scale(40),
        edit_w: w - scale(32),
        edit_h: scale(36),
        status_y: scale(88),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickPromptKey {
    Enter,
    Escape,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickPromptEvent {
    Submit { text: String, as_steer: bool },
    Cancel,
    Edit,
    EmptySubmit,
}

/// Enter submits; Escape cancels. Empty submit is rejected with honest feedback.
pub fn handle_quick_prompt_key(
    key: QuickPromptKey,
    text: &str,
    state: SessionState,
) -> QuickPromptEvent {
    match key {
        QuickPromptKey::Escape => QuickPromptEvent::Cancel,
        QuickPromptKey::Enter => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return QuickPromptEvent::EmptySubmit;
            }
            let as_steer = matches!(
                accept_steer(state, trimmed),
                SteerAccept::Queued | SteerAccept::HeldForConfirm
            );
            QuickPromptEvent::Submit {
                text: trimmed.to_string(),
                as_steer,
            }
        }
        QuickPromptKey::Other => QuickPromptEvent::Edit,
    }
}

pub fn status_for_event(event: &QuickPromptEvent) -> &'static str {
    match event {
        QuickPromptEvent::Submit { as_steer: true, .. } => {
            "Queued as a mid-task steer. A pending Confirm card stays pending."
        }
        QuickPromptEvent::Submit {
            as_steer: false, ..
        } => "Request submitted.",
        QuickPromptEvent::Cancel => "Cancelled.",
        QuickPromptEvent::Edit => "",
        QuickPromptEvent::EmptySubmit => "Type a request before submitting.",
    }
}

/// Headless / CI sessions must skip the native popup, matching the setup dialog.
pub fn should_skip_quick_prompt(
    ci: bool,
    no_setup: bool,
    fixture_stt: bool,
    interactive: bool,
) -> bool {
    ci || no_setup || fixture_stt || !interactive
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_centers_and_scales() {
        let layout = layout_quick_prompt(1920, 1080, 96);
        assert_eq!(layout.w, QUICK_PROMPT_W);
        assert_eq!(layout.x, (1920 - QUICK_PROMPT_W) / 2);
        let hidpi = layout_quick_prompt(1920, 1080, 192);
        assert_eq!(hidpi.w, QUICK_PROMPT_W * 2);
    }

    #[test]
    fn enter_submits_or_steers_and_empty_is_honest() {
        assert_eq!(
            handle_quick_prompt_key(QuickPromptKey::Enter, "  ", SessionState::Listening),
            QuickPromptEvent::EmptySubmit
        );
        match handle_quick_prompt_key(
            QuickPromptKey::Enter,
            "open notepad",
            SessionState::Listening,
        ) {
            QuickPromptEvent::Submit { as_steer, text } => {
                assert!(!as_steer);
                assert_eq!(text, "open notepad");
            }
            other => panic!("{other:?}"),
        }
        match handle_quick_prompt_key(QuickPromptKey::Enter, "the other tab", SessionState::Acting)
        {
            QuickPromptEvent::Submit { as_steer, .. } => assert!(as_steer),
            other => panic!("{other:?}"),
        }
        match handle_quick_prompt_key(
            QuickPromptKey::Enter,
            "do not delete",
            SessionState::Confirming,
        ) {
            QuickPromptEvent::Submit { as_steer, .. } => assert!(as_steer),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            handle_quick_prompt_key(QuickPromptKey::Escape, "x", SessionState::Idle),
            QuickPromptEvent::Cancel
        );
        assert!(should_skip_quick_prompt(true, false, false, true));
        assert!(!should_skip_quick_prompt(false, false, false, true));
    }
}
