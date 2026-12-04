//! Types and constants shared by the Portlight app and agent.

pub mod png;

use serde::{Deserialize, Serialize};

/// The RDP port the agent listens on, inside the tailnet only.
pub const AGENT_RDP_PORT: u16 = 3389;

/// The agent's "who are you" port, inside the tailnet only: one line of JSON (`AgentInfo`), then it closes.
/// The app asks every device of the tailnet; those that answer run the agent.
pub const AGENT_INFO_PORT: u16 = 3390;

/// The agent's work port, inside the tailnet only (the owner's devices): Claude's commands and files (M6).
/// One request a connection: a JSON line (`WorkRequest`), the answer a JSON line (`WorkReply`). A `Write`
/// request is followed by its `size` bytes; a `Read` answer by its `size` bytes.
pub const AGENT_WORK_PORT: u16 = 3391;

/// The agent's audio port, inside the tailnet only (the owner's devices): the computer's sound to the app and
/// the app's microphone to the computer (`pl_audio::wire`).
pub const AGENT_AUDIO_PORT: u16 = 3392;

/// The sync port, inside the tailnet only (the owner's devices): the agent keeps a copy of what the owner's apps
/// share (their shortcuts), and an app listens on it too while it runs. One request a connection: a JSON line
/// (`SyncBundle`, everything the asker has), the answer a JSON line (`SyncBundle`, the two merged).
pub const AGENT_SYNC_PORT: u16 = 3393;

/// The bridge's console port, inside the tailnet only (the owner's devices; M11, Phase 4): the screen of a
/// computer of the agent's own network that has no agent of its own (a Proxmox guest's console), as a Portlight
/// screen. First a JSON line (`ConsoleTarget`), answered by a JSON line (`WorkReply`: `ok`, or `error`); on `ok`,
/// RDP follows on the same connection, as on `AGENT_RDP_PORT`.
pub const AGENT_CONSOLE_PORT: u16 = 3394;

pub mod sync;

/// Product version, from the workspace.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What an agent tells the app about itself.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AgentInfo {
    pub hostname: String,
    pub os: String,
    pub version: String,
    pub monitors: Vec<Monitor>,
    /// What else it offers (`FEATURE_WORK`); an older agent sends none.
    #[serde(default)]
    pub features: Vec<String>,
    /// A newer version the agent has ready, or is putting in (it updates itself); none when it is up to date.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<String>,
    /// The computer's network cards (M11): what wakes it (Wake-on-LAN, sent by another agent of its network),
    /// and which network it is on. An older agent sends none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nics: Vec<Nic>,
    /// How long the current viewer has been connected, in milliseconds (none: nobody). An app whose connection
    /// ended learns from it that another device took its place (25/11/2026), whatever the two clocks say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer_age_ms: Option<u64>,
}

/// A network card of the computer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Nic {
    /// "aa:bb:cc:dd:ee:ff", lower case.
    pub mac: String,
    /// Its IPv4 addresses with their networks ("192.168.0.84/24").
    #[serde(default)]
    pub ipv4: Vec<String>,
}

/// The agent is a bridge to its own network (M11): Proxmox servers kept there, their consoles
/// (`AGENT_CONSOLE_PORT`), and Wake-on-LAN.
pub const FEATURE_BRIDGE: &str = "bridge";

/// Which screen the bridge's console port opens.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConsoleTarget {
    /// A guest's console on a Proxmox server the bridge keeps (`server` = its id there): `guest` is "qemu" (a
    /// VM) or "lxc" (a container).
    Proxmox { server: String, node: String, guest: String, vmid: u32 },
    /// A computer without the agent that the bridge keeps (`computer` = its id there): RDP (Windows' own
    /// Remote Desktop, GNOME's) through the bridge, its picture sent on as H.264 (his choice, 23/11/2026).
    /// `width`×`height`: the desktop to ask of it, the app's screen (his choice, 25/11/2026); without them, the
    /// bridge's own size. `sound`: false for a computer with no sound to send (its VNC server).
    Remote {
        computer: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sound: Option<bool>,
    },
    /// The sound of `computer`'s Remote Desktop, open through this bridge now (25/11/2026): after the answer,
    /// `pl_audio`'s wire messages, as on `AGENT_AUDIO_PORT`.
    RemoteSound { computer: String },
}

/// What an agent can do beyond its screens (`AgentInfo::features`): "work" = commands and files.
pub const FEATURE_WORK: &str = "work";

/// The agent sends the computer's sound (`AGENT_AUDIO_PORT`).
pub const FEATURE_SOUND: &str = "sound";

/// The agent takes the app's microphone (a microphone appears on the computer while it is on).
pub const FEATURE_MIC: &str = "mic";

/// The agent keeps a copy of what the owner's apps share (`AGENT_SYNC_PORT`).
pub const FEATURE_SYNC: &str = "sync";

/// The agent takes files from the owner, and gives them (M12): `WorkRequest::Places`, and `Write` with
/// `unique` (an older agent with "work" only would write over a file of the same name).
pub const FEATURE_FILES: &str = "files";

/// The agent gives a small picture of its screens on the work port (`WorkRequest::Thumbnail`, M13): the cards of
/// the app's list show it. Never through a picture connection, which would take the screen from its viewer.
pub const FEATURE_THUMBNAIL: &str = "thumbnail";

/// The agent helps a recording (`WorkRequest::Recording`, M14, his choice 26/11/2026: «A · Βοηθά ο βοηθός»): while
/// the app records, a whole picture every few seconds (a player can go to any moment), a picture at least every
/// second (a still screen too), and the pointer drawn into the pictures (it comes apart otherwise).
pub const FEATURE_RECORDING: &str = "recording";

/// One screen of the remote computer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Monitor {
    pub id: u32,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

/// A request on the work port.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WorkRequest {
    /// Start a command (in the user's login shell, or root's with `admin`); the answer gives its job number.
    Run { command: String, cwd: Option<String>, admin: bool, timeout_s: u64 },
    /// How a job is doing, waiting up to `wait_ms` for it to end.
    Job { job: u64, wait_ms: u64 },
    /// End a job (its whole process group).
    Stop { job: u64 },
    /// A folder's entries (`admin` left out: the user's, as the owner's Files panel asks).
    List {
        path: String,
        #[serde(default)]
        admin: bool,
    },
    /// A file's bytes: the answer's `size` bytes follow it.
    Read { path: String, admin: bool },
    /// A new file of `size` bytes, which follow the request (folders on the way are made). With `unique` (the
    /// owner's files, M12: never over one already there) a file of that name stays, and the new one takes the
    /// first free «name (1).ext»; the answer's `path` says which. Without it (Claude's), it takes the place of one.
    Write {
        path: String,
        size: u64,
        mode: Option<u32>,
        admin: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        unique: bool,
    },
    /// The user's own folders (M12): in `data`, {"home", "desktop", "downloads", "documents"}, each an absolute
    /// path, the ones this computer has (Linux: its XDG user folders, in the user's language; Windows: its Known
    /// Folders, OneDrive's included).
    Places,
    /// A small picture of all the screens as they are now (M13), at most `max_w` × `max_h` pixels, the
    /// desktop's shape kept: in `data`, {"width", "height", "png"} (the PNG's bytes in base64). Taken apart from
    /// any picture connection: the screen's viewer, if any, keeps it.
    Thumbnail { max_w: u32, max_h: u32 },
    /// The app records the screens, or no longer (M14). Said again every 10 s while it lasts: the agent forgets it
    /// 30 s after the last word (a recording cut off without its "off").
    Recording { on: bool },
    /// The owner's "Update now": the agent reads the update feed now and puts a newer version in at once.
    Update,
    /// The bridge (M11): the SHA-256 fingerprint of the certificate a server of this network shows
    /// ("host" or "host:port"; Proxmox's port by default), for the owner to hold against the one the server's own
    /// page shows. In `data`: {"fingerprint": "AB:CD:…"}.
    Fingerprint { address: String },
    /// Keep a Proxmox server here, after trying it: the API token works and the certificate is the one the
    /// owner confirmed. In `data`: the server as `ProxmoxList` gives it.
    ProxmoxAdd { address: String, token_id: String, token_secret: String, fingerprint: String },
    /// Forget a Proxmox server kept here.
    ProxmoxRemove { server: String },
    /// The Proxmox servers kept here, with their guests. In `data`: {"servers": [...]}.
    ProxmoxList,
    /// Start, shut down, stop or restart a guest: `action` is "start", "shutdown", "stop" or "reboot".
    ProxmoxPower { server: String, node: String, guest: String, vmid: u32, action: String },
    /// Wake a computer of this network (Wake-on-LAN): its network card's `mac`.
    Wake { mac: String },
    /// The bridge: the SHA-256 fingerprint of the certificate a computer's Remote Desktop shows (RDP's port, 3389,
    /// by default), for the owner to confirm. In `data`: {"fingerprint": "AB:CD:…", "address"}.
    RdpFingerprint { address: String },
    /// Keep a computer without the agent here, after trying it. `kind` "rdp": its Remote Desktop (the certificate
    /// is the one confirmed, the user name and password are taken); "vnc": its VNC server (the VNC password, or
    /// none; no user name, no certificate: `username` and `fingerprint` empty). The password stays on the bridge.
    /// In `data`: the computer as `RemoteList` gives it.
    RemoteAdd {
        kind: String,
        address: String,
        username: String,
        password: String,
        #[serde(default)]
        domain: String,
        fingerprint: String,
        #[serde(default)]
        name: String,
    },
    /// Forget a computer kept here.
    RemoteRemove { computer: String },
    /// The computers without the agent kept here. In `data`: {"computers": [...]}, never a password.
    RemoteList,
}

impl WorkRequest {
    /// Whether it is someone using the computer (Claude's requests, commands, files, the owner's actions), which
    /// holds a new version of the agent back until no one has for a while. The app's looks at its list (the
    /// screens' small picture, the user's folders, the lists kept on a bridge, a recording's "still on") are not:
    /// an app left open on its list asks for them every 15 to 60 seconds, and held the update back for ever
    /// (28/11/2026, VM 304). "Update now" goes in at once anyway.
    pub fn is_use(&self) -> bool {
        !matches!(
            self,
            Self::Thumbnail { .. } | Self::Places | Self::Recording { .. } | Self::ProxmoxList | Self::RemoteList | Self::Update
        )
    }
}

/// The answer to a work request: `ok`, or `error`; the rest as the request needs.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct WorkReply {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The job (Run, Job, Stop).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<u64>,
    /// Who runs it, or whose files these are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Ended by this signal (a stop, a time-out).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timed_out: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds: Option<f64>,
    /// The end of the output (the newest part, when there is more than the agent keeps).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    /// All the output there was, in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr_bytes: Option<u64>,
    /// The path as the agent understood it (`~` and relative paths are in the user's home).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entries: Option<Vec<FileEntry>>,
    /// More entries than were given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub more: Option<bool>,
    /// Bytes that follow (Read), or that were written (Write).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
    /// What a bridge request gives (M11), as each says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

impl WorkReply {
    pub fn fail(error: impl Into<String>) -> Self {
        Self { ok: false, error: Some(error.into()), ..Self::default() }
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// The `n`th other name for a file, as browsers give it (M12): «report (1).pdf», «photos (2)» (a folder, or a
/// file without an extension), «archive (1).tar.gz», «.bashrc (1)». `n` 0 is the name itself.
/// How big each piece of a file is when it goes over the network or onto the disk.
pub const PIECE: usize = 1 << 20;

/// All of `from` into `to`, a megabyte at a time: `std::io::copy` moves 8 KiB a call, and through the tailnet's
/// local socket each was a system call (ΓΝΩΣΤΑ-BUG 26/11/2026: files Windows↔Windows 3–4× slower than Linux).
pub fn copy_big(from: &mut dyn std::io::Read, to: &mut dyn std::io::Write) -> std::io::Result<u64> {
    let mut buf = vec![0u8; PIECE];
    let mut n = 0u64;
    loop {
        let got = match from.read(&mut buf) {
            Ok(0) => return Ok(n),
            Ok(got) => got,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        to.write_all(&buf[..got])?;
        n += got as u64;
    }
}

pub fn numbered(name: &str, n: u32) -> String {
    if n == 0 {
        return name.to_owned();
    }
    // The extension: after the last dot that is not the first character; «.tar.gz» and its kind count as one.
    let split = match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => {
            let stem = &name[..i];
            match stem.rfind('.') {
                Some(j) if j > 0 && stem[j..].eq_ignore_ascii_case(".tar") => j,
                _ => i,
            }
        }
        _ => name.len(),
    };
    format!("{} ({n}){}", &name[..split], &name[split..])
}

/// One entry of a folder.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FileEntry {
    pub name: String,
    /// "file", "dir", "link" or "other".
    pub kind: String,
    pub size: u64,
    /// Last change, seconds since 1970.
    pub modified: u64,
    /// Hidden on that computer: a name with a leading dot, or Windows' hidden or system mark (what File Explorer
    /// does not show: desktop.ini, the old «My Music» links). Absent from agents before 26/11/2026.
    #[serde(default, skip_serializing_if = "is_false")]
    pub hidden: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_apps_looks_at_its_list_are_no_use_of_the_computer() {
        for r in [WorkRequest::Thumbnail { max_w: 320, max_h: 180 }, WorkRequest::Places, WorkRequest::Recording { on: true },
                  WorkRequest::ProxmoxList, WorkRequest::RemoteList, WorkRequest::Update] {
            assert!(!r.is_use(), "{r:?}");
        }
        for r in [WorkRequest::Run { command: "ls".into(), cwd: None, admin: false, timeout_s: 10 }, WorkRequest::Job { job: 1, wait_ms: 0 },
                  WorkRequest::Read { path: "/x".into(), admin: false }, WorkRequest::Wake { mac: "00:11:22:33:44:55".into() }] {
            assert!(r.is_use(), "{r:?}");
        }
    }

    #[test]
    fn a_big_copy_moves_everything_in_order() {
        let data: Vec<u8> = (0..3 * super::PIECE + 12345).map(|i| (i % 251) as u8).collect();
        let mut out = Vec::new();
        let n = super::copy_big(&mut std::io::Cursor::new(&data), &mut out).unwrap();
        assert_eq!((n as usize, out == data), (data.len(), true));
        let mut out = Vec::new();
        assert_eq!(super::copy_big(&mut std::io::Read::take(std::io::Cursor::new(&data), 10), &mut out).unwrap(), 10);
    }

    #[test]
    fn agent_info_round_trips() {
        let info = AgentInfo {
            hostname: "test".into(),
            os: "linux".into(),
            version: VERSION.into(),
            monitors: vec![Monitor { id: 0, x: 0, y: 0, width: 1920, height: 1080, primary: true }],
            features: vec![FEATURE_WORK.into()],
            update: Some("0.2.0".into()),
            nics: vec![Nic { mac: "02:00:00:00:00:01".into(), ipv4: vec!["192.0.2.7/24".into()] }],
            viewer_age_ms: Some(1200),
        };
        let json = serde_json::to_string(&info).unwrap();
        assert_eq!(serde_json::from_str::<AgentInfo>(&json).unwrap(), info);
    }

    #[test]
    fn a_console_target_is_tagged_by_kind() {
        let t = ConsoleTarget::Proxmox { server: "a1".into(), node: "pve".into(), guest: "qemu".into(), vmid: 301 };
        let json = serde_json::to_string(&t).unwrap();
        assert_eq!(json, r#"{"kind":"proxmox","server":"a1","node":"pve","guest":"qemu","vmid":301}"#);
        assert_eq!(serde_json::from_str::<ConsoleTarget>(&json).unwrap(), t);
        let wake = serde_json::to_string(&WorkRequest::Wake { mac: "02:00:00:00:00:01".into() }).unwrap();
        assert_eq!(wake, r#"{"op":"wake","mac":"02:00:00:00:00:01"}"#);
        assert_eq!(serde_json::to_string(&WorkRequest::ProxmoxList).unwrap(), r#"{"op":"proxmox_list"}"#);
        let remote = serde_json::to_string(&ConsoleTarget::Remote { computer: "b2".into(), width: None, height: None, sound: None }).unwrap();
        assert_eq!(remote, r#"{"kind":"remote","computer":"b2"}"#);
        // The app's screen size, and an older app without it.
        let sized = r#"{"kind":"remote","computer":"b2","width":2340,"height":1080}"#;
        assert_eq!(serde_json::from_str::<ConsoleTarget>(sized).unwrap(),
                   ConsoleTarget::Remote { computer: "b2".into(), width: Some(2340), height: Some(1080), sound: None });
        let vnc = r#"{"kind":"remote","computer":"b3","sound":false}"#;
        assert!(matches!(serde_json::from_str::<ConsoleTarget>(vnc).unwrap(), ConsoleTarget::Remote { sound: Some(false), .. }));
        let sound = serde_json::to_string(&ConsoleTarget::RemoteSound { computer: "b2".into() }).unwrap();
        assert_eq!(sound, r#"{"kind":"remote_sound","computer":"b2"}"#);
        // The app may leave the domain and the name out.
        let add = r#"{"op":"remote_add","kind":"rdp","address":"192.0.2.9","username":"u","password":"p","fingerprint":"AB"}"#;
        match serde_json::from_str::<WorkRequest>(add).unwrap() {
            WorkRequest::RemoteAdd { domain, name, .. } => assert!(domain.is_empty() && name.is_empty()),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_older_agents_answer_has_no_features() {
        let old = r#"{"hostname":"a","os":"linux","version":"0.1.0","monitors":[]}"#;
        let info = serde_json::from_str::<AgentInfo>(old).unwrap();
        assert!(info.features.is_empty() && info.update.is_none());
    }

    #[test]
    fn work_requests_are_tagged_by_op() {
        let r = WorkRequest::Run { command: "make".into(), cwd: None, admin: false, timeout_s: 60 };
        let json = serde_json::to_string(&r).unwrap();
        assert!(json.starts_with(r#"{"op":"run""#), "{json}");
        assert_eq!(serde_json::from_str::<WorkRequest>(&json).unwrap(), r);
        assert_eq!(serde_json::to_string(&WorkRequest::Update).unwrap(), r#"{"op":"update"}"#);
        let reply = WorkReply::fail("no");
        assert_eq!(serde_json::to_string(&reply).unwrap(), r#"{"ok":false,"error":"no"}"#);
    }

    #[test]
    fn the_owners_files_are_written_beside_those_there() {
        // Claude's requests are as before; an older app's too.
        let claude = WorkRequest::Write { path: "~/a".into(), size: 1, mode: None, admin: false, unique: false };
        assert_eq!(serde_json::to_string(&claude).unwrap(), r#"{"op":"write","path":"~/a","size":1,"mode":null,"admin":false}"#);
        let owner = r#"{"op":"write","path":"~/a","size":1,"mode":null,"admin":false,"unique":true}"#;
        assert!(matches!(serde_json::from_str::<WorkRequest>(owner).unwrap(), WorkRequest::Write { unique: true, .. }));
        assert_eq!(serde_json::to_string(&WorkRequest::Places).unwrap(), r#"{"op":"places"}"#);
        // The Files panel asks for a folder without `admin` (26/11/2026: «missing field `admin`»).
        assert_eq!(serde_json::from_str::<WorkRequest>(r#"{"op":"list","path":"~/Downloads"}"#).unwrap(),
                   WorkRequest::List { path: "~/Downloads".into(), admin: false });
    }

    #[test]
    fn hidden_entries_are_marked_and_old_agents_still_read() {
        let seen = FileEntry { name: "report.txt".into(), kind: "file".into(), size: 4, modified: 1, hidden: false };
        assert!(!serde_json::to_string(&seen).unwrap().contains("hidden"));
        let old: FileEntry = serde_json::from_str(r#"{"name":"desktop.ini","kind":"file","size":282,"modified":1}"#).unwrap();
        assert!(!old.hidden);
        let marked: FileEntry =
            serde_json::from_str(r#"{"name":"desktop.ini","kind":"file","size":282,"modified":1,"hidden":true}"#).unwrap();
        assert!(marked.hidden);
    }

    #[test]
    fn other_names_are_numbered_as_browsers_do() {
        assert_eq!(numbered("report.pdf", 0), "report.pdf");
        assert_eq!(numbered("report.pdf", 1), "report (1).pdf");
        assert_eq!(numbered("photos", 2), "photos (2)");
        assert_eq!(numbered("archive.tar.gz", 1), "archive (1).tar.gz");
        assert_eq!(numbered("Archive.TAR.XZ", 3), "Archive (3).TAR.XZ");
        assert_eq!(numbered(".bashrc", 1), ".bashrc (1)");
        assert_eq!(numbered("notes.", 1), "notes. (1)");
        assert_eq!(numbered("Λήψη.jpg", 1), "Λήψη (1).jpg");
        assert_eq!(numbered("v1.2.tar", 1), "v1.2 (1).tar");
    }
}
