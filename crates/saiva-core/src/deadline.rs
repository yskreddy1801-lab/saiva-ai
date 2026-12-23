//! Run blocking work (UIA against a possibly hung app) on a dedicated thread
//! with a hard deadline, so the caller never stalls.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

use crate::CoreError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeadlineError {
    /// The worker is still stuck on an earlier request.
    Busy,
    Timeout,
    Dead,
}

/// Map a UIA worker deadline failure to a clear backend error. Never panics.
pub fn uia_deadline_error(op: &str, err: DeadlineError) -> CoreError {
    match err {
        DeadlineError::Timeout => {
            CoreError::Backend(format!("UIA {op} timed out; target app may be hung"))
        }
        DeadlineError::Busy => {
            CoreError::Backend(format!("UIA {op} skipped: previous UIA call still running"))
        }
        DeadlineError::Dead => CoreError::Backend(format!("UIA {op} worker stopped")),
    }
}

type Job<Req, Resp> = (Req, mpsc::Sender<Resp>);

pub struct DeadlineWorker<Req, Resp> {
    tx: mpsc::SyncSender<Job<Req, Resp>>,
    busy: Arc<AtomicBool>,
}

impl<Req: Send + 'static, Resp: Send + 'static> DeadlineWorker<Req, Resp> {
    /// `init` runs on the worker thread, so its state need not be `Send`.
    pub fn spawn<S, I, H>(name: &str, init: I, mut handle: H) -> Self
    where
        I: FnOnce() -> S + Send + 'static,
        H: FnMut(&mut S, Req) -> Resp + Send + 'static,
    {
        let (tx, rx) = mpsc::sync_channel::<Job<Req, Resp>>(1);
        let busy = Arc::new(AtomicBool::new(false));
        let worker_busy = Arc::clone(&busy);
        // If the thread cannot start, `rx` is dropped and calls report `Dead`.
        let _ = thread::Builder::new().name(name.into()).spawn(move || {
            let mut state = init();
            while let Ok((req, reply)) = rx.recv() {
                let resp = handle(&mut state, req);
                worker_busy.store(false, Ordering::SeqCst);
                let _ = reply.send(resp);
            }
        });
        Self { tx, busy }
    }

    pub fn call(&self, req: Req, deadline: Duration) -> Result<Resp, DeadlineError> {
        if self.busy.swap(true, Ordering::SeqCst) {
            return Err(DeadlineError::Busy);
        }
        let (reply_tx, reply_rx) = mpsc::channel();
        if self.tx.try_send((req, reply_tx)).is_err() {
            self.busy.store(false, Ordering::SeqCst);
            return Err(DeadlineError::Dead);
        }
        reply_rx.recv_timeout(deadline).map_err(|e| match e {
            mpsc::RecvTimeoutError::Timeout => DeadlineError::Timeout,
            mpsc::RecvTimeoutError::Disconnected => DeadlineError::Dead,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn hung_work_times_out_then_reports_busy_then_recovers() {
        let worker: DeadlineWorker<u64, u64> = DeadlineWorker::spawn(
            "test-deadline",
            || (),
            |_, ms| {
                thread::sleep(Duration::from_millis(ms));
                ms
            },
        );
        assert_eq!(worker.call(0, Duration::from_secs(2)), Ok(0));
        let started = Instant::now();
        assert_eq!(
            worker.call(400, Duration::from_millis(50)),
            Err(DeadlineError::Timeout)
        );
        assert_eq!(
            worker.call(0, Duration::from_millis(50)),
            Err(DeadlineError::Busy)
        );
        assert!(started.elapsed() < Duration::from_millis(350));
        thread::sleep(Duration::from_millis(600));
        assert_eq!(worker.call(1, Duration::from_secs(2)), Ok(1));
    }

    #[test]
    fn uia_deadline_errors_are_explicit_and_non_panicking() {
        let timeout = uia_deadline_error("press", DeadlineError::Timeout);
        assert!(timeout.to_string().contains("timed out"));
        assert!(timeout.to_string().contains("press"));
        let busy = uia_deadline_error("set_value", DeadlineError::Busy);
        assert!(busy.to_string().contains("still running"));
        let dead = uia_deadline_error("focus", DeadlineError::Dead);
        assert!(dead.to_string().contains("worker stopped"));
    }
}
