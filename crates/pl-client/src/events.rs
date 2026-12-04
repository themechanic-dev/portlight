//! What happens in a session, for the app to read (JSON, one object per event): connected, screens
//! changed, the pointer's picture or place, closed. The app takes them all at once, as often as it likes.

use std::collections::VecDeque;
use std::sync::Mutex;

use serde_json::Value;

/// More than this unread and the oldest go: an app that stopped reading must not grow without end.
const KEEP: usize = 4096;

#[derive(Default)]
pub struct Events {
    queue: Mutex<VecDeque<Value>>,
}

impl Events {
    pub fn push(&self, event: Value) {
        let mut q = self.queue.lock().unwrap();
        if q.len() >= KEEP {
            q.pop_front();
        }
        q.push_back(event);
    }

    /// Every event since the last call, oldest first.
    pub fn take(&self) -> Vec<Value> {
        self.queue.lock().unwrap().drain(..).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_come_out_in_order_and_once() {
        let e = Events::default();
        e.push(serde_json::json!({"event": "a"}));
        e.push(serde_json::json!({"event": "b"}));
        let got: Vec<_> = e.take().iter().map(|v| v["event"].as_str().unwrap().to_owned()).collect();
        assert_eq!(got, ["a", "b"]);
        assert!(e.take().is_empty());
    }

    #[test]
    fn an_app_that_stops_reading_keeps_only_the_newest() {
        let e = Events::default();
        for n in 0..KEEP + 10 {
            e.push(serde_json::json!(n));
        }
        let got = e.take();
        assert_eq!(got.len(), KEEP);
        assert_eq!(got[0], serde_json::json!(10));
    }
}
