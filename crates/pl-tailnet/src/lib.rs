//! Portlight's way into the tailnet, for the agent and the app alike: libpltsnet (Go tsnet), loaded at run
//! time. No Tailscale to install: each program is its own node of the user's tailnet.

use std::ffi::{CStr, CString, c_char, c_int};
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use libloading::{Library, Symbol};
use serde_json::Value;

type Fn0 = unsafe extern "C" fn() -> *mut c_char;
type FnStart = unsafe extern "C" fn(*const c_char, *const c_char, c_int) -> *mut c_char;
type FnForward = unsafe extern "C" fn(c_int, *const c_char, c_int) -> *mut c_char;
type FnFree = unsafe extern "C" fn(*mut c_char);
#[cfg(unix)]
type FnDial = unsafe extern "C" fn(*const c_char) -> *mut c_char;
type FnDialWithin = unsafe extern "C" fn(*const c_char, c_int) -> *mut c_char;

pub struct Tailnet {
    lib: Library,
}

/// For a command in a terminal (`sign-out`): the tailnet's own messages ("tsnet running state path …") stay out
/// of what the user reads (19/11/2026: they came before "this computer has left your tailnet"). Call it before
/// [`Tailnet::load`]: the library reads it once, as it loads. Errors still come back in the replies.
pub fn quiet() {
    // SAFETY: called at the start of a one-shot command, before the library and any other thread start.
    unsafe { std::env::set_var("PORTLIGHT_TS_QUIET", "1") }
}

impl Tailnet {
    pub fn load(path: &Path) -> Result<Self> {
        // SAFETY: our own library; its init only registers Go runtime state.
        let lib = unsafe { Library::new(path) }.with_context(|| format!("load {}", path.display()))?;
        Ok(Self { lib })
    }

    fn take(&self, p: *mut c_char) -> Result<Value> {
        if p.is_null() {
            bail!("null reply from libpltsnet");
        }
        // SAFETY: libpltsnet returns a NUL-terminated C string we must free with PlFree.
        let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
        unsafe {
            let free: Symbol<FnFree> = self.lib.get(b"PlFree")?;
            free(p);
        }
        Ok(serde_json::from_str(&s)?)
    }

    /// `ephemeral`: the tailnet forgets this node soon after it goes away (tests).
    pub fn start(&self, hostname: &str, state_dir: &Path, ephemeral: bool) -> Result<Value> {
        let h = CString::new(hostname)?;
        let d = CString::new(state_dir.to_string_lossy().as_bytes())?;
        unsafe {
            let f: Symbol<FnStart> = self.lib.get(b"PlStart")?;
            self.take(f(h.as_ptr(), d.as_ptr(), c_int::from(ephemeral)))
        }
    }

    /// Take this node out of the tailnet now.
    pub fn logout(&self) -> Result<Value> {
        unsafe {
            let f: Symbol<Fn0> = self.lib.get(b"PlLogout")?;
            self.take(f())
        }
    }

    pub fn status(&self) -> Result<Value> {
        unsafe {
            let f: Symbol<Fn0> = self.lib.get(b"PlStatus")?;
            self.take(f())
        }
    }

    /// Tailnet port -> local address; `owner_only` refuses devices of other users.
    pub fn forward_from_tailnet(&self, port: u16, local: &str, owner_only: bool) -> Result<Value> {
        let l = CString::new(local)?;
        unsafe {
            let f: Symbol<FnForward> = self.lib.get(b"PlForwardFromTailnet")?;
            self.take(f(c_int::from(port), l.as_ptr(), c_int::from(owner_only)))
        }
    }

    /// Windows: a connection to `remote` ("host:port") on the tailnet. Windows has no socket pair, so the
    /// library hands it over through a one-time port on 127.0.0.1 that only the holder of a random token can
    /// take (sent first, here); it closes once taken. No other program or user of the computer can ride on
    /// this node's tailnet identity (20/11/2026, M8: an open forwarding port allowed that before).
    #[cfg(windows)]
    pub fn dial(&self, remote: &str) -> Result<std::net::TcpStream> {
        self.dial_within(remote, std::time::Duration::from_secs(15))
    }

    /// Windows: `dial`, giving up after `within` (quick questions to every device).
    #[cfg(windows)]
    pub fn dial_within(&self, remote: &str, within: std::time::Duration) -> Result<std::net::TcpStream> {
        use std::io::Write as _;
        let r = CString::new(remote)?;
        let ms = c_int::try_from(within.as_millis()).unwrap_or(c_int::MAX);
        let answer = unsafe {
            let f: Symbol<FnDialWithin> = self.lib.get(b"PlDialTailnetLocal")?;
            self.take(f(r.as_ptr(), ms))?
        };
        let (Some(port), Some(token)) = (answer["port"].as_u64(), answer["token"].as_str()) else {
            bail!("dial {remote}: {}", answer["error"]);
        };
        if answer["ok"] != true {
            bail!("dial {remote}: {}", answer["error"]);
        }
        let mut s = std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, u16::try_from(port)?))
            .with_context(|| format!("dial {remote}: the local hand-over"))?;
        s.set_nodelay(true)?;
        s.write_all(token.as_bytes())?;
        Ok(s)
    }

    /// A connection to `remote` ("host:port") on the tailnet, as one end of a socket pair that only this
    /// process holds: nothing listens on this computer, so no other program (or user) of it can ride on
    /// this node's tailnet identity (19/11/2026, M3).
    #[cfg(unix)]
    pub fn dial(&self, remote: &str) -> Result<std::os::fd::OwnedFd> {
        let r = CString::new(remote)?;
        let answer = unsafe {
            let f: Symbol<FnDial> = self.lib.get(b"PlDialTailnet")?;
            self.take(f(r.as_ptr()))?
        };
        Self::fd_from(remote, &answer)
    }

    /// `dial`, giving up after `within` (quick questions to every device).
    #[cfg(unix)]
    pub fn dial_within(&self, remote: &str, within: std::time::Duration) -> Result<std::os::fd::OwnedFd> {
        let r = CString::new(remote)?;
        let ms = c_int::try_from(within.as_millis()).unwrap_or(c_int::MAX);
        let answer = unsafe {
            let f: Symbol<FnDialWithin> = self.lib.get(b"PlDialTailnetWithin")?;
            self.take(f(r.as_ptr(), ms))?
        };
        Self::fd_from(remote, &answer)
    }

    #[cfg(unix)]
    fn fd_from(remote: &str, answer: &Value) -> Result<std::os::fd::OwnedFd> {
        use std::os::fd::FromRawFd as _;
        match answer["fd"].as_i64() {
            Some(fd) if answer["ok"] == true => {
                let fd = i32::try_from(fd)?;
                // SAFETY: libpltsnet hands this end of the pair over to us and keeps none of it.
                Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
            }
            _ => bail!("dial {remote}: {}", answer["error"]),
        }
    }
}
