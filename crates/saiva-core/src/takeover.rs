use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub const ESC_DOUBLE_WINDOW_MS: u64 = 1_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TakeoverEvent {
    PhysicalKey { key: String },
    PhysicalPointer { x: i32, y: i32 },
    Escape,
    SyntheticIgnored,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TakeoverAction {
    None,
    Pause,
    HardStop,
}

/// Tracks physical takeover and Esc×2 hard-stop.
#[derive(Debug, Default)]
pub struct TakeoverMonitor {
    last_esc: Option<Instant>,
    paused: bool,
    stopped: bool,
}

impl TakeoverMonitor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    pub fn stopped(&self) -> bool {
        self.stopped
    }

    pub fn resume(&mut self) {
        if !self.stopped {
            self.paused = false;
        }
    }

    pub fn on_event(&mut self, event: &TakeoverEvent) -> TakeoverAction {
        self.on_event_at(event, Instant::now())
    }

    pub fn on_event_at(&mut self, event: &TakeoverEvent, now: Instant) -> TakeoverAction {
        if self.stopped {
            return TakeoverAction::HardStop;
        }
        match event {
            TakeoverEvent::SyntheticIgnored => TakeoverAction::None,
            TakeoverEvent::Escape => {
                if let Some(prev) = self.last_esc {
                    if now.duration_since(prev) <= Duration::from_millis(ESC_DOUBLE_WINDOW_MS) {
                        self.stopped = true;
                        self.paused = true;
                        return TakeoverAction::HardStop;
                    }
                }
                self.last_esc = Some(now);
                self.paused = true;
                TakeoverAction::Pause
            }
            TakeoverEvent::PhysicalKey { .. } | TakeoverEvent::PhysicalPointer { .. } => {
                self.paused = true;
                TakeoverAction::Pause
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_input_pauses_and_double_esc_stops() {
        let mut m = TakeoverMonitor::new();
        assert_eq!(
            m.on_event(&TakeoverEvent::PhysicalPointer { x: 1, y: 2 }),
            TakeoverAction::Pause
        );
        assert!(m.paused());
        m.resume();
        let t0 = Instant::now();
        assert_eq!(
            m.on_event_at(&TakeoverEvent::Escape, t0),
            TakeoverAction::Pause
        );
        assert_eq!(
            m.on_event_at(&TakeoverEvent::Escape, t0 + Duration::from_millis(200)),
            TakeoverAction::HardStop
        );
        assert!(m.stopped());
    }

    #[test]
    fn synthetic_events_are_ignored() {
        let mut m = TakeoverMonitor::new();
        assert_eq!(
            m.on_event(&TakeoverEvent::SyntheticIgnored),
            TakeoverAction::None
        );
        assert!(!m.paused());
    }
}
