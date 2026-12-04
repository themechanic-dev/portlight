//! The feed: which version is the newest, and its files. It lies on the site signed, as `Signed`: the feed's
//! own text, and an Ed25519 signature of exactly that text. `open` takes it only when one of the trusted keys
//! signed it, and keeps only files on the feed's own site with a proper SHA-256.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use anyhow::{Context as _, Result, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair as _, UnparsedPublicKey};
use serde::{Deserialize, Serialize};

/// A feed is small; anything bigger is not one.
pub const MAX_FEED: usize = 64 * 1024;

/// What can be updated: each has its own file in the feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    LinuxApp,
    LinuxAgent,
    WindowsApp,
    WindowsAgent,
    AndroidApp,
}

impl Target {
    pub const ALL: [Target; 5] =
        [Target::LinuxApp, Target::LinuxAgent, Target::WindowsApp, Target::WindowsAgent, Target::AndroidApp];

    /// Its name in the feed.
    pub fn key(self) -> &'static str {
        match self {
            Target::LinuxApp => "linux-app",
            Target::LinuxAgent => "linux-agent",
            Target::WindowsApp => "windows-app",
            Target::WindowsAgent => "windows-agent",
            Target::AndroidApp => "android-app",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.key() == key)
    }
}

/// One file of a version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileRef {
    pub url: String,
    /// Lower-case hex.
    pub sha256: String,
    pub size: u64,
}

/// The newest version and its files.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Feed {
    pub version: String,
    /// The day it came out (YYYY-MM-DD).
    #[serde(default)]
    pub published: String,
    /// What changed, a line each (English).
    #[serde(default)]
    pub notes: Vec<String>,
    /// Its page on the site.
    #[serde(default)]
    pub page: String,
    /// By `Target::key`.
    #[serde(default)]
    pub files: BTreeMap<String, FileRef>,
}

impl Feed {
    pub fn file(&self, target: Target) -> Option<&FileRef> {
        self.files.get(target.key())
    }
}

/// As the feed lies on the site.
#[derive(Debug, Serialize, Deserialize)]
pub struct Signed {
    /// The feed, as the JSON text that was signed.
    pub feed: String,
    /// Ed25519 of `feed`'s bytes, base64.
    pub signature: String,
}

/// "0.10.2" → [0, 10, 2]: each part's leading digits ("1-test" → 1, "x" → 0).
pub fn version_key(v: &str) -> Vec<u64> {
    v.trim()
        .trim_start_matches(['v', 'V'])
        .split('.')
        .map(|part| {
            let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
            digits.parse().unwrap_or(0)
        })
        .collect()
}

/// Versions compared part by part; missing parts count as 0 ("0.2" = "0.2.0").
pub fn compare(a: &str, b: &str) -> Ordering {
    let (a, b) = (version_key(a), version_key(b));
    for i in 0..a.len().max(b.len()) {
        match a.get(i).unwrap_or(&0).cmp(b.get(i).unwrap_or(&0)) {
            Ordering::Equal => {}
            other => return other,
        }
    }
    Ordering::Equal
}

/// Whether `candidate` comes after `current`.
pub fn newer(candidate: &str, current: &str) -> bool {
    compare(candidate, current) == Ordering::Greater
}

/// (scheme, host, port) of a URL, for "the same site".
fn origin(url: &str) -> Option<(String, String, Option<u16>)> {
    let u = reqwest::Url::parse(url).ok()?;
    Some((u.scheme().to_owned(), u.host_str()?.to_ascii_lowercase(), u.port_or_known_default()))
}

/// A file may come only from the feed's own site (scheme, host and port the same).
pub fn same_site(file_url: &str, feed_url: &str) -> bool {
    matches!((origin(file_url), origin(feed_url)), (Some(a), Some(b)) if a == b)
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The feed read from `feed_url`, taken only when one of `keys` signed it. Its files are kept only when they
/// are on the feed's own site, named for a known target, with a SHA-256.
pub fn open(bytes: &[u8], keys: &[[u8; 32]], feed_url: &str) -> Result<Feed> {
    if bytes.len() > MAX_FEED {
        bail!("the update feed is too big to be one");
    }
    let signed: Signed = serde_json::from_slice(bytes).context("not an update feed")?;
    let signature = BASE64.decode(signed.signature.trim()).context("the update feed's signature is not base64")?;
    let trusted = keys.iter().any(|k| UnparsedPublicKey::new(&ED25519, k).verify(signed.feed.as_bytes(), &signature).is_ok());
    if !trusted {
        bail!("the update feed is not signed with Portlight's key: not taken");
    }
    let mut feed: Feed = serde_json::from_str(&signed.feed).context("the signed update feed")?;
    if version_key(&feed.version).iter().all(|&p| p == 0) {
        bail!("the update feed names no version");
    }
    feed.files.retain(|key, f| Target::from_key(key).is_some() && same_site(&f.url, feed_url) && is_sha256(&f.sha256));
    Ok(feed)
}

/// A new signing key: (PKCS#8, to keep secret; its public half).
pub fn new_key() -> Result<(Vec<u8>, [u8; 32])> {
    let rng = ring::rand::SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).map_err(|_| anyhow::anyhow!("no random numbers for a key"))?;
    let public = public_key(pkcs8.as_ref())?;
    Ok((pkcs8.as_ref().to_vec(), public))
}

/// The public half of a signing key (PKCS#8).
pub fn public_key(pkcs8: &[u8]) -> Result<[u8; 32]> {
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|e| anyhow::anyhow!("not a Portlight signing key: {e}"))?;
    pair.public_key().as_ref().try_into().context("an Ed25519 public key is 32 bytes")
}

/// The feed as it goes on the site, signed with `pkcs8`.
pub fn sign(feed: &Feed, pkcs8: &[u8]) -> Result<String> {
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|e| anyhow::anyhow!("not a Portlight signing key: {e}"))?;
    let text = serde_json::to_string(feed)?;
    let signature = BASE64.encode(pair.sign(text.as_bytes()).as_ref());
    Ok(serde_json::to_string_pretty(&Signed { feed: text, signature })? + "\n")
}

/// Lower-case hex.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SITE: &str = "https://themechanic.store/updates/portlight.json";

    fn feed() -> Feed {
        let file = |name: &str| FileRef {
            url: format!("https://themechanic.store/downloads/portlight/0.2.0/{name}"),
            sha256: "ab".repeat(32),
            size: 10,
        };
        Feed {
            version: "0.2.0".into(),
            published: "2026-11-22".into(),
            notes: vec!["Updates".into()],
            page: "https://themechanic.store/portlight".into(),
            files: [("linux-agent".to_owned(), file("a.deb")), ("android-app".to_owned(), file("p.apk"))].into(),
        }
    }

    #[test]
    fn versions_compare_by_their_numbers() {
        assert!(newer("0.2.0", "0.1.9"));
        assert!(newer("0.10.0", "0.9.0"));
        assert!(newer("1.0", "0.99.99"));
        assert!(!newer("0.2", "0.2.0"));
        assert!(!newer("0.1.0", "0.1.0"));
        assert!(!newer("0.1.0", "0.2.0"));
        assert_eq!(version_key("v1.2.3-test"), vec![1, 2, 3]);
        assert_eq!(version_key("x"), vec![0]);
    }

    #[test]
    fn a_signed_feed_opens_with_its_key_only() {
        let (key, public) = new_key().unwrap();
        let text = sign(&feed(), &key).unwrap();
        assert_eq!(open(text.as_bytes(), &[public], SITE).unwrap(), feed());
        // Another key: not taken.
        let (_, other) = new_key().unwrap();
        let e = open(text.as_bytes(), &[other], SITE).unwrap_err();
        assert!(e.to_string().contains("not signed"), "{e}");
        // Among others, its key is enough.
        assert!(open(text.as_bytes(), &[other, public], SITE).is_ok());
    }

    #[test]
    fn a_changed_feed_is_not_taken() {
        let (key, public) = new_key().unwrap();
        let mut signed: Signed = serde_json::from_str(&sign(&feed(), &key).unwrap()).unwrap();
        signed.feed = signed.feed.replace("0.2.0", "9.9.9");
        let bytes = serde_json::to_vec(&signed).unwrap();
        assert!(open(&bytes, &[public], SITE).is_err());
        assert!(open(b"{}", &[public], SITE).is_err());
        assert!(open(&vec![b' '; MAX_FEED + 1], &[public], SITE).is_err());
    }

    #[test]
    fn files_only_from_the_feeds_own_site() {
        let (key, public) = new_key().unwrap();
        let mut f = feed();
        f.files.get_mut("android-app").unwrap().url = "https://example.com/p.apk".into();
        f.files.insert("linux-app".into(), FileRef { url: "http://themechanic.store/x.deb".into(), sha256: "ab".repeat(32), size: 1 });
        f.files.insert("windows-app".into(), FileRef { url: "https://themechanic.store/x.exe".into(), sha256: "AB".repeat(32), size: 1 });
        f.files.insert("toaster".into(), FileRef { url: "https://themechanic.store/t".into(), sha256: "ab".repeat(32), size: 1 });
        let got = open(sign(&f, &key).unwrap().as_bytes(), &[public], SITE).unwrap();
        // Another site, plain http, an upper-case hash, an unknown target: all left out.
        assert_eq!(got.files.keys().collect::<Vec<_>>(), vec!["linux-agent"]);
        // A test build's feed on the home network: its files from there are taken.
        let test_site = "http://192.0.2.10:8787/portlight.json";
        assert!(same_site("http://192.0.2.10:8787/files/a.deb", test_site));
        assert!(!same_site("http://192.0.2.10:8788/files/a.deb", test_site));
        assert!(same_site("https://themechanic.store/d/a.deb", "https://THEMECHANIC.store:443/u.json"));
    }

    #[test]
    fn targets_have_names_in_the_feed() {
        for t in Target::ALL {
            assert_eq!(Target::from_key(t.key()), Some(t));
        }
        assert_eq!(feed().file(Target::LinuxAgent).unwrap().size, 10);
        assert!(feed().file(Target::WindowsAgent).is_none());
    }
}
