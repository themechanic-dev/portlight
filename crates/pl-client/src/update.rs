//! Updates, as the app sees them (Phase 3, his choices 21/11/2026). Its own version. On Linux and Windows, how the
//! system's updater stands (it puts new versions in while the app is closed). On Android, whether the feed names a
//! newer version: the app offers it in a small window, and the phone's browser downloads it and puts it in (his
//! choice 21/11/2026, after Play Protect's measurement). And the owner's "Update now" for an agent.

use std::collections::BTreeMap;
use std::ffi::c_char;
use std::sync::Mutex;

use serde_json::{Value, json};

use crate::{arg, out, tailnet_handle};

/// "Update now" for each agent asked: {"state": "asking" | "asked" | "error", "error"?}.
static AGENTS: Mutex<BTreeMap<String, Value>> = Mutex::new(BTreeMap::new());
/// Android: what the feed said ({"state": "checking" | "up-to-date" | "available" | "error", …}).
static ANDROID: Mutex<Value> = Mutex::new(Value::Null);

/// How updates stand (JSON): {"version", "system": the system updater's state or null (Linux, Windows), "android",
/// "agents": {address: …}}.
#[unsafe(no_mangle)]
pub extern "C" fn pl_update_status() -> *mut c_char {
    #[cfg(any(target_os = "linux", windows))]
    let system = std::fs::read(pl_update::app::state_file())
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .unwrap_or(Value::Null);
    #[cfg(not(any(target_os = "linux", windows)))]
    let system = Value::Null;
    out(json!({
        "version": pl_proto::VERSION,
        "system": system,
        "android": ANDROID.lock().unwrap().clone(),
        "agents": AGENTS.lock().unwrap().clone(),
    }))
}

/// The owner's "Update now" for the agent at `address`, in the background (`pl_update_status` says how it went).
/// 0, or -2 for a bad argument.
///
/// # Safety
/// `address` is a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pl_update_agent(address: *const c_char) -> i32 {
    // SAFETY: the caller passes a NUL-terminated string.
    let Some(address) = (unsafe { arg(address) }) else { return -2 };
    AGENTS.lock().unwrap().insert(address.clone(), json!({"state": "asking"}));
    let spawned = std::thread::Builder::new().name("pl-update-agent".into()).spawn(move || {
        let result = match tailnet_handle() {
            None => Err(anyhow::anyhow!("not in the tailnet")),
            Some(tn) => crate::work::update_now(&tn, &address),
        };
        let v = match result {
            Ok(()) => json!({"state": "asked"}),
            Err(e) => json!({"state": "error", "error": format!("{e:#}")}),
        };
        AGENTS.lock().unwrap().insert(address, v);
    });
    if spawned.is_err() {
        return -2;
    }
    0
}

/// Android: the feed read in the background (`pl_update_status` → "android": {"state": "checking" | "up-to-date" |
/// "available" | "error", "version", "notes", "url"}). The phone's browser downloads the file and puts it in
/// (measured 21/11/2026: an app outside the Play Store that may install apps is "potentially harmful" to Play
/// Protect; without that permission it is "safe"). 0, or -1 while a reading is on its way.
#[unsafe(no_mangle)]
pub extern "C" fn pl_update_check() -> i32 {
    {
        let mut a = ANDROID.lock().unwrap();
        if a["state"] == "checking" {
            return -1;
        }
        *a = json!({"state": "checking"});
    }
    let spawned = std::thread::Builder::new().name("pl-update".into()).spawn(|| {
        let result = newer_android();
        *ANDROID.lock().unwrap() = result.unwrap_or_else(|e| json!({"state": "error", "error": format!("{e:#}")}));
    });
    if spawned.is_err() {
        *ANDROID.lock().unwrap() = Value::Null;
    }
    0
}

/// The feed's Android file, when its version is newer than this app.
fn newer_android() -> anyhow::Result<Value> {
    let feed = pl_update::fetch::feed(pl_update::FEED_URL)?;
    match feed.file(pl_update::Target::AndroidApp).filter(|_| pl_update::newer(&feed.version, pl_proto::VERSION)) {
        Some(file) => Ok(json!({"state": "available", "version": feed.version, "notes": feed.notes, "url": file.url})),
        None => Ok(json!({"state": "up-to-date", "latest": feed.version})),
    }
}
