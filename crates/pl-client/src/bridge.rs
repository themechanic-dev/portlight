//! The bridge, from the app (M11): requests to an agent that bridges to its own network (Proxmox servers kept
//! there, their guests, Wake-on-LAN). Each goes on a thread of its own: a Proxmox server that does not answer
//! must not hold up the app. Its number comes back at once; its answer, once there, from `pl_bridge_result`.

use std::collections::HashMap;
use std::os::raw::c_char;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use serde_json::{Value, json};

use crate::{arg, out, tailnet_handle};

/// Answers not taken yet, by request number (None: still on its way).
fn answers() -> &'static Mutex<HashMap<u64, Option<Value>>> {
    static A: OnceLock<Mutex<HashMap<u64, Option<Value>>>> = OnceLock::new();
    A.get_or_init(Default::default)
}

/// `request` (a `pl_proto::WorkRequest` for the bridge, as JSON) to the agent at `address` (its tailnet
/// address), in the background. Gives {"id": n}, or {"error"} for a request it cannot read.
///
/// # Safety
/// `address` and `request` are NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pl_bridge_request(address: *const c_char, request: *const c_char) -> *mut c_char {
    // SAFETY: the caller's promise above.
    let (Some(address), Some(request)) = (unsafe { arg(address) }, unsafe { arg(request) }) else {
        return out(json!({"error": "no address or request"}));
    };
    let request: pl_proto::WorkRequest = match serde_json::from_str(&request) {
        Ok(r) => r,
        Err(e) => return out(json!({"error": format!("not a bridge request: {e}")})),
    };
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    answers().lock().unwrap().insert(id, None);
    let spawned = std::thread::Builder::new().name("pl-bridge".into()).spawn(move || {
        let answer = match tailnet_handle() {
            None => json!({"ok": false, "error": "this app is not in the tailnet yet"}),
            Some(tn) => match crate::work::bridge(&tn, &address, &request) {
                Ok(reply) => serde_json::to_value(reply).unwrap_or(Value::Null),
                Err(e) => json!({"ok": false, "error": format!("{e:#}")}),
            },
        };
        answers().lock().unwrap().insert(id, Some(answer));
    });
    if let Err(e) = spawned {
        answers().lock().unwrap().remove(&id);
        return out(json!({"error": format!("{e}")}));
    }
    out(json!({"id": id}))
}

/// Request `id`'s answer (a `pl_proto::WorkReply`: "ok", "error", "data"), taken once; null while it is on its
/// way, and for a number this app never gave.
#[unsafe(no_mangle)]
pub extern "C" fn pl_bridge_result(id: u64) -> *mut c_char {
    let mut all = answers().lock().unwrap();
    match all.get(&id) {
        Some(Some(_)) => all.remove(&id).flatten().map(out).unwrap_or(std::ptr::null_mut()),
        _ => std::ptr::null_mut(),
    }
}
