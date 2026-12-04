//! Keys wait for the viewer's copy (19/11/2026, Linux; the same on Windows): dictation by paste puts its
//! text on the clipboard and presses Ctrl+V at once, so the paste must find the new text here.

use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// How long a key may wait for the viewer's copy (a slow tailnet relay, a busy helper): never longer.
pub const PASTE_WAIT: Duration = Duration::from_millis(800);

/// Keys wait here while a copy from the viewer is on its way to this computer's clipboard: closed when the
/// viewer says it copied something, open once the helper has put it on the clipboard (or at the deadline).
/// The viewer sends its clipboard before Ctrl+V, so the paste finds the new text (the keys' `Inject`).
pub struct PasteGate {
    until: Mutex<Option<Instant>>,
    changed: Condvar,
}

pub static PASTE_GATE: PasteGate = PasteGate::new();

impl PasteGate {
    pub const fn new() -> Self {
        Self { until: Mutex::new(None), changed: Condvar::new() }
    }

    pub fn close(&self) {
        *self.until.lock().unwrap() = Some(Instant::now() + PASTE_WAIT);
    }

    pub fn open(&self) {
        *self.until.lock().unwrap() = None;
        self.changed.notify_all();
    }

    /// Wait until it is open (at most until its deadline); how long it waited.
    pub fn wait(&self) -> Duration {
        let start = Instant::now();
        let mut until = self.until.lock().unwrap();
        while let Some(deadline) = *until {
            let now = Instant::now();
            if now >= deadline {
                *until = None;
                break;
            }
            until = self.changed.wait_timeout(until, deadline - now).unwrap().0;
        }
        start.elapsed()
    }
}

