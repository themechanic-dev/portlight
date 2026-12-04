//! What an updater remembers between its rounds (a JSON file in its folder): when it last read the feed, what
//! the feed said, the file waiting to go in, and the versions that failed here and are never tried again. The
//! app reads the app updater's file to show the line in its Settings.

use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::feed::Feed;

/// How often the feed is read: every 6 hours, a little more or less on each computer (up to half an hour), so
/// they do not all knock on the site at once.
pub const CHECK_EVERY_S: u64 = 6 * 3600;
pub const CHECK_SPREAD_S: u64 = 30 * 60;
/// After a feed that could not be read.
pub const RETRY_S: u64 = 3600;
/// The longest an install may take before it counts as failed.
pub const INSTALL_TAKES_S: u64 = 30 * 60;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// The version of the updater that wrote this.
    #[serde(default)]
    pub running: String,
    /// When the feed was last read (Unix seconds), and when it is read next.
    #[serde(default)]
    pub checked: u64,
    #[serde(default)]
    pub next_check: u64,
    /// What the feed said then.
    #[serde(default)]
    pub latest: Option<Feed>,
    /// "up-to-date", "downloading", "ready" (waiting for its moment), "installing", "error".
    #[serde(default)]
    pub state: String,
    /// What it waits for, said for people ("Portlight to close", "no one connected").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_for: Option<String>,
    /// The checked file that waits to go in, and its version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged_version: Option<String>,
    /// The last thing that went wrong, for people.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Versions that did not start here: never tried again.
    #[serde(default)]
    pub bad: Vec<String>,
    /// After an install that could not go in, not tried again before this (Unix seconds).
    #[serde(default)]
    pub retry_after: u64,
    /// When the install now on its way started (Unix seconds).
    #[serde(default)]
    pub installing_at: u64,
    /// The last version put in, and when.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed: Option<String>,
    #[serde(default)]
    pub installed_at: u64,
}

impl State {
    pub fn load(path: &Path) -> Self {
        std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// Written whole, then renamed: a reader never sees half of it.
    pub fn save(&self, path: &Path) -> Result<()> {
        let tmp = path.with_extension("json.new");
        let mut bytes = serde_json::to_vec_pretty(self)?;
        bytes.push(b'\n');
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    /// The feed's version, when it is newer than `current` and did not fail here.
    pub fn wanted(&self, current: &str) -> Option<&Feed> {
        self.latest
            .as_ref()
            .filter(|f| crate::feed::newer(&f.version, current) && !self.bad.iter().any(|b| b == &f.version))
    }

    /// An install of `version` started less than `INSTALL_TAKES_S` ago and has not ended: no second one meanwhile
    /// (21/11/2026: a Windows setup takes a minute and more, and the next round started another).
    pub fn installing(&self, version: &str, now: u64) -> bool {
        self.state == "installing"
            && self.staged_version.as_deref() == Some(version)
            && now < self.installing_at.saturating_add(INSTALL_TAKES_S)
    }

    /// Time to read the feed again.
    pub fn due(&self, now: u64) -> bool {
        now >= self.next_check
    }

    /// The feed was read: the next reading in about 6 hours.
    pub fn read_ok(&mut self, feed: Feed, now: u64) {
        self.latest = Some(feed);
        self.checked = now;
        self.next_check = now + CHECK_EVERY_S - CHECK_SPREAD_S + random_below(2 * CHECK_SPREAD_S);
        if self.state == "error" {
            self.state.clear();
            self.error = None;
        }
    }

    /// Nothing to put in: "up-to-date", or "error" while the feed has never been read (it failed): Settings then
    /// says why, not "Up to date" (Windows 10, 29/11/2026: the feed answered 404 and Settings said "Up to date").
    /// Once read, a failed reading keeps "up-to-date" with when it was read.
    pub fn idle(&self) -> &'static str {
        if self.checked == 0 && self.error.is_some() { "error" } else { "up-to-date" }
    }

    /// The feed could not be read: again in an hour; what was known stays.
    pub fn read_failed(&mut self, error: String, now: u64) {
        self.error = Some(error);
        self.next_check = now + RETRY_S;
    }
}

/// Unix seconds.
pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// A random number below `n` (the first round's wait, the spread of the rounds).
pub fn random_below(n: u64) -> u64 {
    use ring::rand::SecureRandom as _;
    let mut b = [0u8; 8];
    let _ = ring::rand::SystemRandom::new().fill(&mut b);
    if n == 0 { 0 } else { u64::from_le_bytes(b) % n }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(version: &str) -> Feed {
        Feed { version: version.into(), published: String::new(), notes: vec![], page: String::new(), files: Default::default() }
    }

    #[test]
    fn a_newer_version_is_wanted_unless_it_failed_here() {
        let mut s = State::default();
        assert!(s.wanted("0.1.0").is_none());
        s.read_ok(feed("0.2.0"), 1000);
        assert_eq!(s.wanted("0.1.0").unwrap().version, "0.2.0");
        assert!(s.wanted("0.2.0").is_none());
        s.bad.push("0.2.0".into());
        assert!(s.wanted("0.1.0").is_none());
    }

    #[test]
    fn the_feed_is_read_about_every_six_hours() {
        let mut s = State::default();
        assert!(s.due(0));
        s.read_ok(feed("0.2.0"), 1000);
        assert!(!s.due(1000 + CHECK_EVERY_S - CHECK_SPREAD_S - 1));
        assert!(s.due(1000 + CHECK_EVERY_S + CHECK_SPREAD_S));
        s.read_failed("offline".into(), 50_000);
        assert_eq!(s.next_check, 50_000 + RETRY_S);
        assert_eq!(s.latest.as_ref().unwrap().version, "0.2.0", "what was known stays");
    }

    #[test]
    fn a_feed_never_read_is_an_error_not_up_to_date() {
        let mut s = State::default();
        s.read_failed("the update feed answered 404 Not Found".into(), 100);
        assert_eq!(s.idle(), "error", "never read: Settings says why");
        s.state = s.idle().into();
        s.read_ok(feed("0.1.0"), 200);
        assert_eq!(s.error, None);
        assert_eq!(s.idle(), "up-to-date");
        s.state = s.idle().into();
        s.read_failed("offline".into(), 300);
        assert_eq!(s.idle(), "up-to-date", "read once: up to date as of then (Settings shows when)");
    }

    #[test]
    fn no_second_install_while_one_is_on_its_way() {
        let mut s = State { state: "installing".into(), staged_version: Some("0.2.0".into()), installing_at: 1000, ..State::default() };
        assert!(s.installing("0.2.0", 1000 + 60));
        assert!(!s.installing("0.2.1", 1000 + 60), "another version");
        assert!(!s.installing("0.2.0", 1000 + INSTALL_TAKES_S), "it took too long: it failed");
        s.state = "ready".into();
        assert!(!s.installing("0.2.0", 1001));
    }

    #[test]
    fn saved_and_loaded_whole() {
        let path = std::env::temp_dir().join(format!("pl-update-state-{}.json", std::process::id()));
        let mut s = State { running: "0.1.0".into(), state: "ready".into(), staged: Some("/x.deb".into()), ..State::default() };
        s.read_ok(feed("0.2.0"), 7);
        s.save(&path).unwrap();
        assert_eq!(State::load(&path), s);
        let _ = std::fs::remove_file(&path);
        assert_eq!(State::load(&path), State::default());
    }
}
