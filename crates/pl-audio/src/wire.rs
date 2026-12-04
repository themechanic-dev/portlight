//! The audio connection between the app and an agent (`pl_proto::AGENT_AUDIO_PORT`): messages of one kind
//! byte, a length (u16, little-endian) and that many bytes.
//!
//! - `CONTROL`, both ways, JSON. The app sends a `Wish` at the start and on every change; the agent sends a
//!   `State` whenever it changes.
//! - `SOUND`, agent to app: one Opus packet, 20 ms of the computer's sound (48 kHz, stereo).
//! - `MIC`, app to agent: one Opus packet, 20 ms of the app's microphone (48 kHz, mono).
//!
//! The newest connection wins: a new one ends the one before (as with the pictures).

use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize};

pub const CONTROL: u8 = 1;
pub const SOUND: u8 = 2;
pub const MIC: u8 = 3;

/// One message, header and bytes in one write.
pub fn write(w: &mut impl Write, kind: u8, payload: &[u8]) -> io::Result<()> {
    let len = u16::try_from(payload.len()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "message too long"))?;
    let mut buf = Vec::with_capacity(3 + payload.len());
    buf.push(kind);
    buf.extend_from_slice(&len.to_le_bytes());
    buf.extend_from_slice(payload);
    w.write_all(&buf)?;
    w.flush()
}

/// A JSON message.
pub fn write_json(w: &mut impl Write, value: &impl Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    write(w, CONTROL, &bytes)
}

/// The next message: its kind, with its bytes in `payload`.
pub fn read(r: &mut impl Read, payload: &mut Vec<u8>) -> io::Result<u8> {
    let mut head = [0u8; 3];
    r.read_exact(&mut head)?;
    let len = usize::from(u16::from_le_bytes([head[1], head[2]]));
    payload.resize(len, 0);
    r.read_exact(payload)?;
    Ok(head[0])
}

/// What the app wants (app to agent).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Wish {
    /// The computer's sound, to the app (off: muted, nothing is sent).
    pub sound: bool,
    /// The app's microphone, to the computer (only while its button is on).
    pub mic: bool,
}

/// How it is (agent to app).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct State {
    /// The computer's sound is on its way.
    pub sound: bool,
    /// The computer has the app's microphone.
    pub mic: bool,
    /// Why there is no sound, for the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound_error: Option<String>,
    /// Why there is no microphone, for the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mic_error: Option<String>,
    /// The microphone's name on the computer, while it is there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mic_name: Option<String>,
    /// The computer never takes a microphone (Windows): the app does not open its own, only says why
    /// (29/11/2026: it was opened for a second, and Windows showed it in use).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_mic: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip_in_order() {
        let mut buf = Vec::new();
        write(&mut buf, SOUND, &[1, 2, 3]).unwrap();
        write_json(&mut buf, &Wish { sound: true, mic: false }).unwrap();
        write(&mut buf, MIC, &[]).unwrap();
        let mut r = &buf[..];
        let mut p = Vec::new();
        assert_eq!(read(&mut r, &mut p).unwrap(), SOUND);
        assert_eq!(p, [1, 2, 3]);
        assert_eq!(read(&mut r, &mut p).unwrap(), CONTROL);
        assert_eq!(serde_json::from_slice::<Wish>(&p).unwrap(), Wish { sound: true, mic: false });
        assert_eq!(read(&mut r, &mut p).unwrap(), MIC);
        assert!(p.is_empty());
        assert!(read(&mut r, &mut p).is_err(), "the end of the connection");
    }

    #[test]
    fn too_long_is_refused() {
        assert!(write(&mut Vec::new(), SOUND, &vec![0; 70_000]).is_err());
    }

    #[test]
    fn a_state_leaves_out_what_it_lacks() {
        let s = State { sound: true, ..State::default() };
        assert_eq!(serde_json::to_string(&s).unwrap(), r#"{"sound":true,"mic":false}"#);
    }

    #[test]
    fn a_computer_without_a_microphone_says_so_and_older_states_read_as_having_one() {
        let s = State { no_mic: true, ..State::default() };
        assert_eq!(serde_json::to_string(&s).unwrap(), r#"{"sound":false,"mic":false,"no_mic":true}"#);
        let older: State = serde_json::from_str(r#"{"sound":true,"mic":false}"#).unwrap();
        assert!(!older.no_mic);
    }
}
