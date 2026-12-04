//! Phase 3, updates (his choices 21/11/2026: the agents «Μόνοι τους», the apps on Linux and Windows «Μόνες
//! τους»). One feed on themechanic.store names the newest version and its files, with their SHA-256, and it is
//! signed with Portlight's own Ed25519 key. Agents and apps take only a feed that key signed, files only from the
//! feed's own site, and a file only when its SHA-256 is the one the feed names. So even someone who changed the
//! site could not hand a computer anything.

#[cfg(any(target_os = "linux", windows))]
pub mod app;
pub mod feed;
pub mod fetch;
pub mod state;
#[cfg(any(target_os = "linux", windows))]
pub mod system;

pub use feed::{Feed, FileRef, Target, newer};
pub use state::State;

/// Where the feed is. A test build is built with another (`PL_UPDATE_FEED_URL`, e.g. a folder served on the home
/// network): its files must then come from there, and still carry the key's signature.
pub const FEED_URL: &str = match option_env!("PL_UPDATE_FEED_URL") {
    Some(url) => url,
    None => "https://themechanic.store/updates/portlight.json",
};

/// This version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Who asks: the site's Cloudflare turns away programs that do not say.
pub const USER_AGENT: &str = concat!("Portlight/", env!("CARGO_PKG_VERSION"));

/// The public halves of Portlight's update keys (Ed25519). Only a feed one of them signed is taken. The secret
/// half is kept apart (never in this code), and a new key would be added here before the old one is dropped.
pub const TRUSTED_KEYS: &[[u8; 32]] = &[
    // portlight-update-signing (21/11/2026), SHA256:67286c97de95a79a1204202c6ca9de3c7a60aa2436540ea39d5381d5640f8504
    [0x5a, 0xa8, 0xfb, 0x00, 0x47, 0x83, 0xd8, 0x5f, 0xad, 0x36, 0xb0, 0xaf, 0x7a, 0xcf, 0x7e, 0x77, 0xc1, 0x71, 0x11, 0x7d, 0xf5, 0xc4, 0x49, 0x7e, 0x2e, 0x7d, 0xc2, 0xd9, 0x63, 0x44, 0x17, 0xe8],
];
