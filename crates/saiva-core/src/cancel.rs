use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Shared interrupt flag for in-flight typing, transcription, and planner work.
/// Stop / Pause / HUD Stop set it without waiting for the desktop-owner mutex.
#[derive(Clone, Debug, Default)]
pub struct WorkCancel {
    flag: Arc<AtomicBool>,
}

impl WorkCancel {
    pub fn new() -> Self {
        Self {
            flag: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn request(&self) {
        self.flag.store(true, Ordering::SeqCst);
    }

    pub fn clear(&self) {
        self.flag.store(false, Ordering::SeqCst);
    }

    pub fn is_requested(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }
}
