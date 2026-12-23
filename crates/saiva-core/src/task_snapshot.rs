//! Snapshot of a task paused by mouse / keyboard takeover so Resume can
//! re-capture, re-check live safety, and continue instead of dropping the goal.

use crate::steer::SteerItem;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TaskSnapshot {
    pub goal: String,
    pub last_command: Option<String>,
    pub remaining_hint: String,
    pub steers: Vec<SteerItem>,
    pub turn_context: String,
}

impl TaskSnapshot {
    pub fn capture(
        goal: impl Into<String>,
        last_command: Option<String>,
        remaining_hint: impl Into<String>,
        steers: Vec<SteerItem>,
        turn_context: impl Into<String>,
    ) -> Self {
        Self {
            goal: goal.into(),
            last_command,
            remaining_hint: remaining_hint.into(),
            steers,
            turn_context: turn_context.into(),
        }
    }

    pub fn resume_prompt(&self) -> String {
        let mut out = format!(
            "Resume the paused task from the current screen. Original goal: {}",
            self.goal
        );
        if let Some(cmd) = &self.last_command {
            out.push_str(&format!("\nLast command before takeover: {cmd}"));
        }
        if !self.remaining_hint.trim().is_empty() {
            out.push_str(&format!("\nRemaining context: {}", self.remaining_hint));
        }
        if !self.turn_context.trim().is_empty() {
            out.push_str(&format!("\nTurn context: {}", self.turn_context));
        }
        if !self.steers.is_empty() {
            out.push_str("\nQueued steers:\n");
            for (i, s) in self.steers.iter().enumerate() {
                out.push_str(&format!("{}. {}\n", i + 1, s.text));
            }
        }
        out.push_str(
            "\nRe-observe the live screen. Honor any pending Confirm card; do not treat Resume as Confirm approval.",
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::steer::{SteerItem, SteerSource};

    #[test]
    fn resume_prompt_keeps_goal_and_refuses_implicit_confirm() {
        let snap = TaskSnapshot::capture(
            "delete the draft",
            Some("click #4".into()),
            "step 2 of 12",
            vec![SteerItem {
                text: "wait, keep the draft".into(),
                source: SteerSource::Voice,
            }],
            "user asked to clean drafts",
        );
        let prompt = snap.resume_prompt();
        assert!(prompt.contains("delete the draft"));
        assert!(prompt.contains("wait, keep the draft"));
        assert!(prompt.contains("do not treat Resume as Confirm approval"));
    }
}
