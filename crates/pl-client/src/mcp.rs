//! The MCP server Claude starts (`portlight-mcp`, M6): it speaks MCP on its standard input and output, and
//! hands each tool call to the running Portlight app through a private socket (`claude::socket_path`), the
//! way Proxmox Controller does. The tools are listed here, so Claude sees them even before the app is open;
//! a call while the app is closed tells Claude to ask the user to open it.
//!
//! MCP over stdio: one JSON-RPC message a line. Only tools are offered.

use std::io::{BufRead as _, Write as _};
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

/// The protocol versions this server knows; it answers with the client's when it is one of them.
const VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// What Claude reads about this server once, at the start.
pub const INSTRUCTIONS: &str = "Portlight lets you see and use the user's computers through their tailnet: their screens, \
mouse and keyboard, commands and files. Call list_computers first: it gives each computer's name and what you may do on \
it. Each computer has five switches the user sets in Portlight: screen (screenshots), control (mouse and keyboard), \
commands, admin (commands and files as root or administrator) and files. Off: refused. Ask: the user approves each \
request in Portlight's window, and may allow it for an hour. On: done at once. While you use a computer's screen, \
Portlight shows it to the user with your pointer, so they see what you do. Coordinates are pixels of your last \
screenshot of that computer. Commands run as the computer's user, in their login shell; admin: true runs them as root. \
A request not done within about 40 seconds (the user has not answered yet, or a long command such as a build) comes \
back as 'waiting' with an id: call wait_for_request with it until the answer comes. Never send the request again, or \
it is asked or done twice. If Portlight is not running, ask the user to open it.";

const NOT_RUNNING: &str = "Portlight is not running on the user's computer (or is still starting). Ask the user to open \
Portlight, then try again.";

fn computer() -> Value {
    json!({"type": "string", "description": "The computer's name, as list_computers gives it."})
}

fn reason() -> Value {
    json!({"type": "string", "description": "Why, in a few words: the user sees it in the approval window."})
}

fn point(what: &str) -> Value {
    json!({"type": "integer", "description": format!("{what}, in pixels of your last screenshot of this computer.")})
}

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {"type": "object", "properties": properties, "required": required, "additionalProperties": false},
    })
}

/// Every tool, as `tools/list` gives them.
pub fn tools() -> Vec<Value> {
    vec![
        tool("list_computers",
             "The computers in the user's tailnet that run the Portlight agent: name, system, screens, whether the user \
              has it open, and what you may do on each (each switch is off, ask or on). Call this first.",
             json!({}), &[]),
        tool("screenshot",
             "A picture of the computer's screens (all of them, or one), made to fit about 1280×800. Its pixels are the \
              coordinates of the mouse tools until the next screenshot. Portlight opens the computer on the user's \
              screen. Switch: screen.",
             json!({"computer": computer(),
                    "screen": {"type": "integer", "minimum": 1, "description": "One screen only (1 = the first, as list_computers numbers them). Leave out for all."},
                    "reason": reason()}),
             &["computer"]),
        tool("zoom",
             "A closer look at a part of your last screenshot, at up to its full resolution (small text). The \
              coordinates of the mouse tools stay those of the screenshot. Switch: screen.",
             json!({"computer": computer(),
                    "region": {"type": "array", "items": {"type": "integer"}, "minItems": 4, "maxItems": 4,
                               "description": "[x0, y0, x1, y1] in pixels of your last screenshot."},
                    "reason": reason()}),
             &["computer", "region"]),
        tool("click",
             "Move the mouse to a point and click. The user sees your pointer go there and click. Switch: control.",
             json!({"computer": computer(), "x": point("Where"), "y": point("Where"),
                    "button": {"type": "string", "enum": ["left", "right", "middle"], "default": "left"},
                    "count": {"type": "integer", "minimum": 1, "maximum": 3, "default": 1, "description": "2 for a double click, 3 for a triple."},
                    "modifiers": {"type": "array", "items": {"type": "string", "enum": ["ctrl", "shift", "alt", "super"]},
                                  "description": "Keys held during the click."},
                    "reason": reason()}),
             &["computer", "x", "y"]),
        tool("drag",
             "Press the left button at one point, move to another, release. Switch: control.",
             json!({"computer": computer(),
                    "from": {"type": "array", "items": {"type": "integer"}, "minItems": 2, "maxItems": 2, "description": "[x, y] in pixels of your last screenshot."},
                    "to": {"type": "array", "items": {"type": "integer"}, "minItems": 2, "maxItems": 2, "description": "[x, y] in pixels of your last screenshot."},
                    "reason": reason()}),
             &["computer", "from", "to"]),
        tool("scroll",
             "Turn the mouse wheel at a point. Switch: control.",
             json!({"computer": computer(), "x": point("Where"), "y": point("Where"),
                    "direction": {"type": "string", "enum": ["up", "down", "left", "right"]},
                    "amount": {"type": "integer", "minimum": 1, "maximum": 30, "default": 3, "description": "Notches of the wheel."},
                    "reason": reason()}),
             &["computer", "x", "y", "direction"]),
        tool("mouse_move",
             "Move the mouse to a point (hover), without clicking. Switch: control.",
             json!({"computer": computer(), "x": point("Where"), "y": point("Where")}),
             &["computer", "x", "y"]),
        tool("type_text",
             "Type text where the keyboard focus is. 'keys' types it key by key as on a US keyboard (ASCII only, \
              about 30 characters a second, so that every program keeps up); 'paste' puts it on the computer's \
              clipboard and presses Ctrl+V (any text, at once); 'terminal' does the same with Ctrl+Shift+V, as \
              terminals on Linux want (there Ctrl+V pastes nothing and the shell waits for a raw character). \
              Without 'how', ASCII text is typed and other text pasted. Switch: control.",
             json!({"computer": computer(), "text": {"type": "string"},
                    "how": {"type": "string", "enum": ["keys", "paste", "terminal"]},
                    "reason": reason()}),
             &["computer", "text"]),
        tool("key",
             "Press a key or a combination, such as Return, Escape, Tab, BackSpace, F5, ctrl+s, ctrl+shift+t, alt+F4, \
              super. Switch: control.",
             json!({"computer": computer(), "keys": {"type": "string", "description": "Key names joined by +."},
                    "repeat": {"type": "integer", "minimum": 1, "maximum": 50, "default": 1},
                    "reason": reason()}),
             &["computer", "keys"]),
        tool("cursor_position",
             "Where the mouse is, in pixels of your last screenshot. Switch: screen.",
             json!({"computer": computer()}), &["computer"]),
        tool("run_command",
             "Run a shell command on the computer and wait for it to end (builds included): exit code, the end of its \
              output (the newest 64 KB of each stream), how long it took. It runs as the computer's user in their \
              login shell (their PATH and tools), in their home or in cwd. Nothing can be typed into it: use \
              non-interactive options. admin: true runs it as root (switch: admin); else switch: commands.",
             json!({"computer": computer(), "command": {"type": "string"},
                    "cwd": {"type": "string", "description": "Folder to run in: absolute, or relative to the user's home (~ works)."},
                    "admin": {"type": "boolean", "default": false},
                    "timeout_s": {"type": "integer", "minimum": 1, "maximum": 86400, "default": 3600,
                                  "description": "Ended (with everything it started) after this many seconds."},
                    "reason": reason()}),
             &["computer", "command", "reason"]),
        tool("list_files",
             "A folder's entries on the computer: name, kind, size, last change. As the computer's user (admin: true as \
              root). Switch: files (admin: admin).",
             json!({"computer": computer(),
                    "path": {"type": "string", "description": "Absolute, or relative to the user's home (~ works). Default: the home."},
                    "admin": {"type": "boolean", "default": false}}),
             &["computer"]),
        tool("send_files",
             "Copy files or folders from this computer (where you and Portlight run) to the remote computer, into a \
              folder there (made when missing). Folders go with everything in them. The files belong to the computer's \
              user (admin: true to root). Switch: files (admin: admin).",
             json!({"computer": computer(),
                    "files": {"type": "array", "items": {"type": "string"}, "minItems": 1, "description": "Paths on this computer."},
                    "to": {"type": "string", "description": "The folder on the remote computer: absolute, or relative to the user's home."},
                    "admin": {"type": "boolean", "default": false},
                    "reason": reason()}),
             &["computer", "files", "to", "reason"]),
        tool("receive_files",
             "Copy files from the remote computer to a folder on this computer (made when missing). Files only: pack a \
              folder first (tar, with run_command). Switch: files (admin: admin).",
             json!({"computer": computer(),
                    "files": {"type": "array", "items": {"type": "string"}, "minItems": 1, "description": "Paths on the remote computer."},
                    "to": {"type": "string", "description": "The folder on this computer."},
                    "admin": {"type": "boolean", "default": false},
                    "reason": reason()}),
             &["computer", "files", "to", "reason"]),
        tool("wait_for_request",
             "Wait for a request that came back as 'waiting' (the user has not answered yet, or the work goes on), \
              about 40 seconds at a time. Call it again with the same id while it says 'waiting'.",
             json!({"id": {"type": "integer", "description": "The id the waiting answer gave."}}),
             &["id"]),
    ]
}

/// A tool result with one text.
pub fn text(s: impl Into<String>) -> Value {
    json!({"content": [{"type": "text", "text": s.into()}]})
}

/// A tool result that says what went wrong.
pub fn error(s: impl Into<String>) -> Value {
    json!({"content": [{"type": "text", "text": s.into()}], "isError": true})
}

/// Hand one tool call to the app; its result, or why there is none.
pub fn forward(socket: &Path, tool: &str, args: &Value) -> Value {
    #[cfg(unix)]
    {
        use std::io::BufReader;
        use std::os::unix::net::UnixStream;
        let Ok(mut s) = UnixStream::connect(socket) else { return error(NOT_RUNNING) };
        // The app answers within about 40 seconds ("waiting" at the latest); this is only a backstop.
        let _ = s.set_read_timeout(Some(Duration::from_secs(90)));
        let mut line = json!({"tool": tool, "args": args}).to_string();
        line.push('\n');
        if s.write_all(line.as_bytes()).is_err() {
            return error(NOT_RUNNING);
        }
        let mut answer = String::new();
        match BufReader::new(s).read_line(&mut answer) {
            Ok(n) if n > 0 => serde_json::from_str(&answer).unwrap_or_else(|e| error(format!("Portlight's answer: {e}"))),
            Ok(_) => error("Portlight closed the connection before it answered (it was closed?). Call wait_for_request if \
                            you had an id, or try again."),
            Err(e) => error(format!("Portlight gave no answer in time: {e}")),
        }
    }
    #[cfg(windows)]
    {
        let line = json!({"tool": tool, "args": args}).to_string();
        // The app answers within about 40 seconds ("waiting" at the latest); this is only a backstop.
        match crate::pipe::ask(socket, &line, Duration::from_secs(90)) {
            Ok(answer) if !answer.is_empty() => {
                serde_json::from_str(&answer).unwrap_or_else(|e| error(format!("Portlight's answer: {e}")))
            }
            Ok(_) => error("Portlight closed the connection before it answered (it was closed?). Call wait_for_request if \
                            you had an id, or try again."),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => error(NOT_RUNNING),
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => error(format!("Portlight gave no answer in time: {e}")),
            Err(e) => error(format!("Portlight: {e}")),
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (socket, tool, args);
        error(NOT_RUNNING)
    }
}

/// The answer to one message from Claude (None for a notification). `call` runs a tool.
pub fn answer(message: &Value, call: &dyn Fn(&str, &Value) -> Value) -> Option<Value> {
    let id = message.get("id").cloned()?;
    let method = message["method"].as_str().unwrap_or("");
    let params = &message["params"];
    let result = match method {
        "initialize" => {
            let asked = params["protocolVersion"].as_str().unwrap_or("");
            let version = VERSIONS.iter().find(|v| **v == asked).copied().unwrap_or(VERSIONS[1]);
            json!({
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "portlight", "title": "Portlight", "version": pl_proto::VERSION},
                "instructions": INSTRUCTIONS,
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools()}),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or("");
            if !tools().iter().any(|t| t["name"] == name) {
                return Some(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32602, "message": format!("no tool {name}")}}));
            }
            let args = if params["arguments"].is_object() { params["arguments"].clone() } else { json!({}) };
            call(name, &args)
        }
        _ => return Some(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("no method {method}")}})),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

/// The server: messages from standard input, answers to standard output, each tool call on a thread of its
/// own (Claude may ask several at once, and one may wait for the user).
pub fn serve_stdio(socket: &Path) -> std::io::Result<()> {
    let out = std::sync::Arc::new(std::sync::Mutex::new(std::io::stdout()));
    let send = |out: &std::sync::Mutex<std::io::Stdout>, v: Value| {
        let mut o = out.lock().unwrap();
        let _ = writeln!(o, "{v}");
        let _ = o.flush();
    };
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                send(&out, json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": e.to_string()}}));
                continue;
            }
        };
        if message["method"] == "tools/call" {
            let (out, socket) = (std::sync::Arc::clone(&out), socket.to_owned());
            std::thread::spawn(move || {
                if let Some(a) = answer(&message, &|tool, args| forward(&socket, tool, args)) {
                    send(&out, a);
                }
            });
        } else if let Some(a) = answer(&message, &|_, _| error("unreachable")) {
            send(&out, a);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(method: &str, params: Value) -> Value {
        answer(&json!({"jsonrpc": "2.0", "id": 7, "method": method, "params": params}), &|tool, args| {
            text(format!("{tool} {args}"))
        })
        .unwrap()
    }

    #[test]
    fn it_answers_with_the_clients_version_when_it_knows_it() {
        let r = ask("initialize", json!({"protocolVersion": "2025-03-26"}));
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(r["result"]["serverInfo"]["name"], "portlight");
        let r = ask("initialize", json!({"protocolVersion": "1999-01-01"}));
        assert_eq!(r["result"]["protocolVersion"], VERSIONS[1]);
        assert_eq!(r["id"], 7);
    }

    #[test]
    fn every_tool_has_a_schema_and_a_unique_name() {
        let tools = tools();
        let mut names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap().to_owned()).collect();
        for t in &tools {
            assert_eq!(t["inputSchema"]["type"], "object", "{}", t["name"]);
            for r in t["inputSchema"]["required"].as_array().unwrap() {
                assert!(t["inputSchema"]["properties"][r.as_str().unwrap()].is_object(), "{} needs {r}", t["name"]);
            }
        }
        let n = names.len();
        names.dedup();
        assert_eq!(names.len(), n);
        assert_eq!(ask("tools/list", json!({}))["result"]["tools"].as_array().unwrap().len(), n);
    }

    #[test]
    fn a_call_goes_to_the_tool_and_unknown_ones_are_errors() {
        let r = ask("tools/call", json!({"name": "list_computers", "arguments": {"a": 1}}));
        assert_eq!(r["result"]["content"][0]["text"], r#"list_computers {"a":1}"#);
        assert_eq!(ask("tools/call", json!({"name": "format_disk"}))["error"]["code"], -32602);
        assert_eq!(ask("resources/list", json!({}))["error"]["code"], -32601);
        assert!(answer(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}), &|_, _| text("")).is_none());
    }

    #[test]
    fn with_the_app_closed_claude_is_told_to_ask_for_it() {
        let r = forward(Path::new("/nonexistent/portlight/claude.sock"), "list_computers", &json!({}));
        assert_eq!(r["isError"], true);
        assert!(r["content"][0]["text"].as_str().unwrap().contains("open"));
    }
}
