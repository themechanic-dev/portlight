//! Whether someone uses this computer through the agent now: a viewer's connection, one of Claude's requests, a
//! command still running. The updater puts a new version in only after none for a while (his choice
//! 21/11/2026: «Μόνοι τους», when no one is connected), so it never cuts anyone off.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

/// Uses of the agent: how many now, and when the last one ended (Unix ms; 0 = none yet).
struct Uses {
    active: AtomicUsize,
    last_end: AtomicU64,
}

/// This agent's.
static USES: Uses = Uses::new();

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

impl Uses {
    const fn new() -> Self {
        Self { active: AtomicUsize::new(0), last_end: AtomicU64::new(0) }
    }

    fn start(&'static self) -> Busy {
        self.active.fetch_add(1, Ordering::SeqCst);
        Busy(self)
    }

    fn idle_for(&self) -> Option<Duration> {
        if self.active.load(Ordering::SeqCst) > 0 {
            return None;
        }
        let last = self.last_end.load(Ordering::SeqCst);
        Some(if last == 0 { Duration::MAX } else { Duration::from_millis(now_ms().saturating_sub(last)) })
    }
}

/// Held for as long as a use lasts.
pub struct Busy(&'static Uses);

impl Busy {
    pub fn start() -> Self {
        USES.start()
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.last_end.store(now_ms(), Ordering::SeqCst);
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

/// How long no one has used the agent; `None` while someone does.
pub fn idle_for() -> Option<Duration> {
    USES.idle_for()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    /// On counts of its own: the agent's are shared with the other tests running at the same time (a console
    /// served, a command running), 25/11/2026.
    fn busy_while_held_then_idle_from_the_end() {
        static MINE: Uses = Uses::new();
        assert_eq!(MINE.idle_for(), Some(Duration::MAX), "never used yet");
        let a = MINE.start();
        let b = MINE.start();
        assert!(MINE.idle_for().is_none());
        drop(a);
        assert!(MINE.idle_for().is_none(), "one use is still on");
        drop(b);
        let idle = MINE.idle_for().expect("no one now");
        assert!(idle < Duration::from_secs(5), "{idle:?}: counted from the end of the last use");
    }
}
