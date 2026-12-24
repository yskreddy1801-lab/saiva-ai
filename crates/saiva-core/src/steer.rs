//! Mid-task instruction / steer queue.
//!
//! Steers are checked between plan steps and during active execution loops.
//! A pending Confirm card is never cleared, reused, or implicitly approved by
//! a steer.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crate::session::SessionState;

/// One queued mid-task instruction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteerItem {
    pub text: String,
    pub source: SteerSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteerSource {
    Voice,
    QuickPrompt,
    Cli,
}

/// Result of offering a steer to a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SteerAccept {
    /// Queued; the running task will see it at the next safe point.
    Queued,
    /// Confirm is pending. The steer is stored but Confirm stays pending.
    HeldForConfirm,
    /// Session is idle / listening; caller should start a normal turn.
    StartTurn,
    /// Empty text ignored.
    Ignored,
}

/// Thread-safe bounded steer queue.
#[derive(Debug, Clone, Default)]
pub struct SteerQueue {
    inner: Arc<Mutex<VecDeque<SteerItem>>>,
    cap: usize,
}

impl SteerQueue {
    pub fn new(cap: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(VecDeque::new())),
            cap: cap.max(1),
        }
    }

    pub fn push(&self, item: SteerItem) {
        let mut q = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if q.len() >= self.cap {
            q.pop_front();
        }
        q.push_back(item);
    }

    pub fn pop(&self) -> Option<SteerItem> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
    }

    pub fn peek_all(&self) -> Vec<SteerItem> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&self) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

/// Decide how to accept a steer without touching Confirm state.
pub fn accept_steer(state: SessionState, text: &str) -> SteerAccept {
    if text.trim().is_empty() {
        return SteerAccept::Ignored;
    }
    match state {
        SessionState::Confirming => SteerAccept::HeldForConfirm,
        SessionState::Thinking | SessionState::Acting => SteerAccept::Queued,
        SessionState::Paused => SteerAccept::Queued,
        SessionState::Idle | SessionState::Listening | SessionState::Stopped => {
            SteerAccept::StartTurn
        }
    }
}

/// Format queued steers for the next planner step.
pub fn format_steer_block(items: &[SteerItem]) -> String {
    if items.is_empty() {
        return String::new();
    }
    let mut lines = vec![
        "Mid-task user steers (oldest to newest). Follow these corrections without restarting the original goal unless a steer explicitly cancels it:".to_string(),
    ];
    for (i, item) in items.iter().enumerate() {
        lines.push(format!("{}. {}", i + 1, item.text.trim()));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirm_state_holds_steer_and_does_not_imply_approval() {
        assert_eq!(
            accept_steer(SessionState::Confirming, "actually click cancel"),
            SteerAccept::HeldForConfirm
        );
        assert_eq!(
            accept_steer(SessionState::Acting, "no, the other tab"),
            SteerAccept::Queued
        );
        assert_eq!(
            accept_steer(SessionState::Listening, "open notepad"),
            SteerAccept::StartTurn
        );
    }

    #[test]
    fn queue_is_bounded_and_thread_shareable() {
        let q = SteerQueue::new(2);
        q.push(SteerItem {
            text: "one".into(),
            source: SteerSource::Voice,
        });
        q.push(SteerItem {
            text: "two".into(),
            source: SteerSource::QuickPrompt,
        });
        q.push(SteerItem {
            text: "three".into(),
            source: SteerSource::Cli,
        });
        assert_eq!(q.len(), 2);
        assert_eq!(q.pop().unwrap().text, "two");
        let block = format_steer_block(&q.peek_all());
        assert!(block.contains("three"));
    }
}
