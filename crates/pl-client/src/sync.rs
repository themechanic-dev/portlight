//! Phase 3, sync: the owner's shortcuts shared through the tailnet (his choice 21/11/2026: «μόνο συντομεύσεις»).
//! The app gives everything it has to each agent that keeps a copy and to its other apps; each answers the
//! merge (`pl_proto::sync`). Other apps reach this one on `AGENT_SYNC_PORT` too, while it runs. No server.

use crate::{arg, out, tailnet_handle};
use pl_proto::sync::{MAX_BUNDLE, SyncBundle, merge};
use serde_json::{Value, json};
use std::ffi::c_char;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// One exchange: this device's bundle to `address` (an agent or another app), the merge back.
fn exchange(address: &str, mine: &SyncBundle) -> Result<SyncBundle, String> {
    let tn = tailnet_handle().ok_or("not in the tailnet")?;
    let remote = format!("{address}:{}", pl_proto::AGENT_SYNC_PORT);
    #[cfg(unix)]
    let stream = {
        let fd = tn.dial_within(&remote, Duration::from_secs(3)).map_err(|e| format!("{e:#}"))?;
        std::os::unix::net::UnixStream::from(fd)
    };
    #[cfg(not(unix))]
    let stream = tn.dial_within(&remote, Duration::from_secs(3)).map_err(|e| format!("{e:#}"))?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).map_err(|e| e.to_string())?;
    let mut write = stream.try_clone().map_err(|e| e.to_string())?;
    let line = serde_json::to_string(mine).map_err(|e| e.to_string())?;
    write.write_all(line.as_bytes()).and_then(|_| write.write_all(b"\n")).map_err(|e| e.to_string())?;
    let mut answer = String::new();
    BufReader::new(stream.take(MAX_BUNDLE as u64 + 1)).read_line(&mut answer).map_err(|e| e.to_string())?;
    serde_json::from_str(answer.trim()).map_err(|e| format!("not a sync answer: {e}"))
}

/// The last round: running, the bundle it ended with, and how each device answered.
fn round() -> &'static Mutex<(bool, Value)> {
    static R: OnceLock<Mutex<(bool, Value)>> = OnceLock::new();
    R.get_or_init(|| Mutex::new((false, Value::Null)))
}

/// Begin a round in the background: `bundle` (JSON, all this device has) to each of `addresses` (JSON array),
/// one after the other, each answer merged in before the next. `pl_sync_result` gives the end. Returns 0, -1
/// when a round is still on its way, -2 for a bad argument.
///
/// # Safety
/// Both are NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pl_sync_begin(addresses: *const c_char, bundle: *const c_char) -> i32 {
    // SAFETY: the caller passes NUL-terminated strings.
    let (Some(addresses), Some(bundle)) = (unsafe { arg(addresses) }, unsafe { arg(bundle) }) else { return -2 };
    let Ok(addresses) = serde_json::from_str::<Vec<String>>(&addresses) else { return -2 };
    let Ok(mut have) = serde_json::from_str::<SyncBundle>(&bundle) else { return -2 };
    {
        let mut r = round().lock().unwrap();
        if r.0 {
            return -1;
        }
        r.0 = true;
    }
    let spawned = std::thread::Builder::new().name("pl-sync".into()).spawn(move || {
        let mut peers = Vec::new();
        for address in addresses {
            match exchange(&address, &have) {
                Ok(theirs) => {
                    have = merge(&have, &theirs, now_ms());
                    peers.push(json!({"address": address, "ok": true}));
                }
                Err(e) => peers.push(json!({"address": address, "ok": false, "error": e})),
            }
        }
        *round().lock().unwrap() = (false, json!({"bundle": have, "peers": peers}));
    });
    if spawned.is_err() {
        round().lock().unwrap().0 = false;
        return -2;
    }
    0
}

/// The last round (JSON): {"running": true} while on its way, else {"running": false, "bundle": …, "peers":
/// [{"address", "ok", "error"?}]}.
#[unsafe(no_mangle)]
pub extern "C" fn pl_sync_result() -> *mut c_char {
    let r = round().lock().unwrap();
    if r.0 {
        return out(json!({"running": true}));
    }
    let mut v = r.1.clone();
    if let Value::Object(m) = &mut v {
        m.insert("running".into(), Value::Bool(false));
    } else {
        v = json!({"running": false});
    }
    out(v)
}

/// Two bundles (JSON) as one: the app's own listener answers another app with it.
///
/// # Safety
/// Both are NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pl_sync_merge(a: *const c_char, b: *const c_char) -> *mut c_char {
    // SAFETY: the caller passes NUL-terminated strings.
    let parse = |p| unsafe { arg(p) }.and_then(|s| serde_json::from_str::<SyncBundle>(&s).ok()).unwrap_or_default();
    out(json!(merge(&parse(a), &parse(b), now_ms())))
}

/// Let the owner's other apps reach this one: the tailnet's sync port to `local_port` of 127.0.0.1, where the
/// app answers (only the owner's devices get through). JSON: {"ok": true} or the error.
#[unsafe(no_mangle)]
pub extern "C" fn pl_sync_listen(local_port: i32) -> *mut c_char {
    let Some(tn) = tailnet_handle() else { return out(json!({"ok": false, "error": "not in the tailnet"})) };
    out(tn
        .forward_from_tailnet(pl_proto::AGENT_SYNC_PORT, &format!("127.0.0.1:{local_port}"), true)
        .unwrap_or_else(|e| json!({"ok": false, "error": format!("{e:#}")})))
}
