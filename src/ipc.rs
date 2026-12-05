//! Minimal i3 IPC server for ekkisuwm.
//!
//! The Ekkisuland desktop talks to its window manager through i3's binary IPC
//! protocol, in three places that this module deliberately keeps unchanged:
//!
//! * `ekkisuland/i3.py` — the shell's event-driven client (`GET_WORKSPACES`,
//!   `SUBSCRIBE`, `GET_OUTPUTS`, `GET_TREE`, `GET_VERSION`).
//! * `daemon/src/main.rs` — `i3_socket_path()` (honours `I3SOCK`), then
//!   `SUBSCRIBE ["workspace","output","window"]`, then `GET_TREE` +
//!   `GET_WORKSPACES`, then one refresh per event.
//! * `ekkisubar` — clicks shell out to `i3-msg workspace <name>`.
//!
//! So this is not a compatibility shim: it is the real integration surface.
//! Only the requests those three need are implemented, plus the tree fields
//! `reduce_i3_tree()` reads.

use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Sender};
use std::thread;

use serde_json::{json, Value};

pub const MAGIC: &[u8; 6] = b"i3-ipc";
pub const RUN_COMMAND: u32 = 0;
pub const GET_WORKSPACES: u32 = 1;
pub const SUBSCRIBE: u32 = 2;
pub const GET_OUTPUTS: u32 = 3;
pub const GET_TREE: u32 = 4;
pub const GET_VERSION: u32 = 7;
pub const EVENT_MASK: u32 = 0x8000_0000;

/// Everything the WM publishes to IPC readers. Built on demand from live state
/// so a query can never observe a half-applied transition.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub screen_w: i32,
    pub screen_h: i32,
    pub work: (i32, i32, i32, i32),
    pub active_ws: u32,
    pub workspaces: Vec<WsSnap>,
    /// Xinerama screens as (x, y, w, h), left to right. One entry on a single
    /// screen.
    pub outputs: Vec<(i32, i32, i32, i32)>,
}

#[derive(Clone, Debug)]
pub struct WsSnap {
    pub id: u32,
    pub focused: bool,
    /// The workspace drawn on its own output right now. One output can show
    /// workspace 1 while another shows 6, so this is per workspace.
    pub visible: bool,
    pub output: usize,
    pub windows: Vec<WinSnap>,
}

#[derive(Clone, Debug)]
pub struct WinSnap {
    pub id: u32,
    pub xid: u32,
    pub title: String,
    pub class: String,
    pub instance: String,
    pub ws: u32,
    pub focused: bool,
    pub floating: bool,
    pub fullscreen: bool,
}

/// A parsed i3 command. The parser is intentionally tolerant: `i3-msg` users
/// and the shell send variants such as `workspace --no-auto-back-and-forth
/// "2"` and `[con_id=5] focus`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Workspace(u32),
    MoveToWorkspace(u32),
    FocusWindow(u32),
    Kill,
    ToggleFloating(Option<bool>),
    ToggleFullscreen(Option<bool>),
    NextWindow,
    Exec(String),
    ToggleReducedMotion,
    Exit,
    Reload,
    /// Any Hyprland dispatcher by name, with its argument string.
    Dispatch(String, String),
    /// `keyword <key> <value>`: change one config value at runtime.
    Keyword(String, String),
    Noop,
    Unknown(String),
}

pub enum Inbound {
    Query { kind: u32, reply: Sender<String> },
    Command { text: String, reply: Sender<String> },
    Subscribe { reply: Sender<String>, events: Sender<String> },
}

pub struct Handle {
    pub path: PathBuf,
    _listener: thread::JoinHandle<()>,
}

/// Start the server on `path` and forward requests to the WM thread.
///
/// `wake` is the write end of the event loop's self-pipe: every forwarded
/// message also writes one byte so a blocked `poll(2)` returns immediately.
pub fn start(path: &Path, wake: i32, tx: Sender<Inbound>) -> io::Result<Handle> {
    // `$XDG_RUNTIME_DIR/i3` exists only if i3 ran in this login before.
    if let Some(dir) = path.parent() {
        if !dir.exists() {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        }
    }
    if path.exists() {
        // A stale socket from a previous run under our private runtime dir.
        let _ = std::fs::remove_file(path);
    }
    let listener = UnixListener::bind(path)?;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    let tx_for_thread = tx.clone();

    let join = thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let tx = tx_for_thread.clone();
            thread::spawn(move || {
                let _ = serve(stream, tx, wake);
            });
        }
    });

    Ok(Handle { path: path.to_path_buf(), _listener: join })
}

fn serve(mut stream: UnixStream, tx: Sender<Inbound>, wake: i32) -> io::Result<()> {
    loop {
        let mut header = [0u8; 14];
        if stream.read_exact(&mut header).is_err() {
            return Ok(());
        }
        if &header[..6] != MAGIC {
            return Ok(());
        }
        let len = u32::from_le_bytes(header[6..10].try_into().unwrap()) as usize;
        let kind = u32::from_le_bytes(header[10..14].try_into().unwrap());
        if len > 1 << 20 {
            return Ok(());
        }
        let mut payload = vec![0u8; len];
        if stream.read_exact(&mut payload).is_err() {
            return Ok(());
        }

        match kind {
            SUBSCRIBE => {
                let (reply_tx, reply_rx) = channel();
                let (event_tx, event_rx) = channel::<String>();
                tx.send(Inbound::Subscribe { reply: reply_tx, events: event_tx }).ok();
                wake_fd(wake);
                let body = reply_rx.recv().unwrap_or_else(|_| "{\"success\":true}".into());
                write_frame(&mut stream, kind, &body)?;
                // Subscribers get one frame per state change; the daemon and
                // the shell both ask for workspace/output/window.
                while let Ok(event) = event_rx.recv() {
                    if write_frame(&mut stream, EVENT_MASK, &event).is_err() {
                        return Ok(());
                    }
                }
                return Ok(());
            }
            RUN_COMMAND => {
                let text = String::from_utf8_lossy(&payload).to_string();
                let (reply_tx, reply_rx) = channel();
                tx.send(Inbound::Command { text, reply: reply_tx }).ok();
                wake_fd(wake);
                let body = reply_rx.recv().unwrap_or_else(|_| "[]".into());
                write_frame(&mut stream, kind, &body)?;
            }
            _ => {
                let (reply_tx, reply_rx) = channel();
                tx.send(Inbound::Query { kind, reply: reply_tx }).ok();
                wake_fd(wake);
                let body = reply_rx.recv().unwrap_or_else(|_| "[]".into());
                write_frame(&mut stream, kind, &body)?;
            }
        }
    }
}

fn wake_fd(fd: i32) {
    if fd < 0 {
        return;
    }
    let byte = [1u8];
    unsafe {
        libc::write(fd, byte.as_ptr() as *const libc::c_void, 1);
    }
}

fn write_frame(stream: &mut UnixStream, kind: u32, body: &str) -> io::Result<()> {
    stream.write_all(MAGIC)?;
    stream.write_all(&(body.len() as u32).to_le_bytes())?;
    stream.write_all(&kind.to_le_bytes())?;
    stream.write_all(body.as_bytes())?;
    stream.flush()
}

// --- replies -------------------------------------------------------------

pub fn reply(kind: u32, snapshot: &Snapshot) -> String {
    match kind {
        GET_WORKSPACES => workspaces_json(snapshot),
        GET_TREE => tree_json(snapshot),
        GET_OUTPUTS => outputs_json(snapshot),
        GET_VERSION => version_json(),
        _ => "[]".to_string(),
    }
}

pub fn version_json() -> String {
    json!({
        "major": 4,
        "minor": 24,
        "patch": 0,
        "human_readable": format!("4.24 (ekkisuwm {})", env!("CARGO_PKG_VERSION")),
        "loaded_config_file_name": "x11-session/i3/config",
    })
    .to_string()
}

pub fn workspaces_json(snapshot: &Snapshot) -> String {
    let rows: Vec<Value> = snapshot
        .workspaces
        .iter()
        .map(|ws| {
            let name = ws.id.to_string();
            let (x, y, width, height) = snapshot
                .outputs
                .get(ws.output)
                .copied()
                .unwrap_or((0, 0, snapshot.screen_w, snapshot.screen_h));
            json!({
                "num": ws.id,
                "name": name,
                "visible": ws.visible,
                "focused": ws.focused,
                "urgent": false,
                "output": format!("X11-{}", ws.output + 1),
                "rect": {"x": x, "y": y, "width": width, "height": height},
            })
        })
        .collect();
    Value::Array(rows).to_string()
}

pub fn outputs_json(snapshot: &Snapshot) -> String {
    let focused_output = snapshot
        .workspaces
        .iter()
        .find(|ws| ws.focused)
        .map(|ws| ws.output)
        .unwrap_or(0);
    let rows: Vec<Value> = snapshot
        .outputs
        .iter()
        .enumerate()
        .map(|(index, (x, y, width, height))| {
            let current = snapshot
                .workspaces
                .iter()
                .find(|ws| ws.output == index && ws.visible)
                .map(|ws| ws.id.to_string())
                .unwrap_or_default();
            json!({
                "name": format!("X11-{}", index + 1),
                "active": index == focused_output,
                "primary": index == 0,
                "current_workspace": current,
                "rect": {"x": x, "y": y, "width": width, "height": height},
            })
        })
        .collect();
    Value::Array(rows).to_string()
}

fn window_node(window: &WinSnap) -> Value {
    json!({
        "id": window.id,
        "type": "con",
        "name": window.title,
        "window": window.xid,
        "focused": window.focused,
        // The reducer distinguishes floating from tiled by these strings.
        "floating": if window.floating { "user_on" } else { "auto_off" },
        "fullscreen_mode": if window.fullscreen { 1 } else { 0 },
        "urgent": false,
        "window_properties": {
            "class": window.class,
            "instance": window.instance,
            "title": window.title,
        },
        "nodes": [],
        "floating_nodes": [],
    })
}

pub fn tree_json(snapshot: &Snapshot) -> String {
    let workspaces: Vec<Value> = snapshot
        .workspaces
        .iter()
        .map(|ws| {
            let mut tiled = Vec::new();
            let mut floating = Vec::new();
            for window in &ws.windows {
                if window.floating || window.fullscreen {
                    floating.push(window_node(window));
                } else {
                    tiled.push(window_node(window));
                }
            }
            json!({
                "id": 1000 + ws.id,
                "type": "workspace",
                "name": ws.id.to_string(),
                "output": "X11-1",
                "focused": ws.focused,
                "visible": ws.id == snapshot.active_ws,
                "urgent": false,
                "nodes": tiled,
                "floating_nodes": floating,
            })
        })
        .collect();

    json!({
        "id": 1,
        "type": "root",
        "name": "root",
        "nodes": [{
            "id": 2,
            "type": "output",
            "name": "X11-1",
            "output": "X11-1",
            "active": true,
            "nodes": [{
                "id": 3,
                "type": "con",
                "name": "content",
                "nodes": workspaces,
                "floating_nodes": [],
            }],
            "floating_nodes": [],
        }],
        "floating_nodes": [],
    })
    .to_string()
}

/// A change event for subscribers. The daemon only inspects the frame kind and
/// then re-reads the tree; the shell reads `change` to decide what to re-fetch.
pub fn workspace_event(snapshot: &Snapshot) -> String {
    json!({
        "change": "focus",
        "current": {
            "num": snapshot.active_ws,
            "name": snapshot.active_ws.to_string(),
            "focused": true,
            "visible": true,
            "output": "X11-1",
        },
    })
    .to_string()
}

pub fn command_reply(results: &[Result<(), String>]) -> String {
    let rows: Vec<Value> = results
        .iter()
        .map(|result| match result {
            Ok(()) => json!({"success": true}),
            Err(error) => json!({"success": false, "error": error}),
        })
        .collect();
    Value::Array(rows).to_string()
}

// --- command parsing -----------------------------------------------------

pub fn parse_commands(text: &str) -> Vec<Command> {
    text.split(';').map(str::trim).filter(|part| !part.is_empty()).map(parse_one).collect()
}

fn parse_one(text: &str) -> Command {
    // Strip an i3 criteria prefix: `[con_id=5] focus`.
    let mut rest = text.trim();
    let mut criteria_id = None;
    if rest.starts_with('[') {
        if let Some(end) = rest.find(']') {
            let criteria = &rest[1..end];
            for part in criteria.split([' ', ',']) {
                if let Some(value) = part.strip_prefix("con_id=") {
                    criteria_id = value.parse::<u32>().ok();
                }
            }
            rest = rest[end + 1..].trim();
        }
    }
    let words: Vec<&str> = rest.split_whitespace().collect();
    let Some(head) = words.first().copied() else {
        return Command::Noop;
    };
    let numeric_arg = |words: &[&str]| -> Option<u32> {
        words
            .iter()
            .rev()
            .find_map(|word| word.trim_matches('"').parse::<u32>().ok())
    };

    match head {
        "workspace" | "focus" if criteria_id.is_some() => {
            Command::FocusWindow(criteria_id.unwrap())
        }
        "workspace" => match numeric_arg(&words[1..]) {
            Some(index) => Command::Workspace(index),
            None => Command::Unknown(rest.to_string()),
        },
        "focus" => Command::NextWindow,
        "move" => {
            // `move container to workspace 3`
            if rest.contains("workspace") {
                match numeric_arg(&words[..]) {
                    Some(index) => Command::MoveToWorkspace(index),
                    None => Command::Unknown(rest.to_string()),
                }
            } else {
                Command::Unknown(rest.to_string())
            }
        }
        "kill" => Command::Kill,
        "floating" => Command::ToggleFloating(match words.get(1) {
            Some(&"enable") | Some(&"on") => Some(true),
            Some(&"disable") | Some(&"off") => Some(false),
            _ => None,
        }),
        "fullscreen" => Command::ToggleFullscreen(match words.get(1) {
            Some(&"enable") | Some(&"on") => Some(true),
            Some(&"disable") | Some(&"off") => Some(false),
            _ => None,
        }),
        "exec" => {
            let command = rest.strip_prefix("exec").unwrap_or("").trim();
            let command = command.strip_prefix("--no-startup-id").unwrap_or(command).trim();
            Command::Exec(command.trim_matches('"').to_string())
        }
        "reload" => Command::Reload,
        "restart" | "nop" => Command::Noop,
        // Hyprland-style: `dispatch togglespecialworkspace magic`.
        "dispatch" => Command::Dispatch(
            words.get(1).unwrap_or(&"").to_string(),
            words.get(2..).map(|rest| rest.join(" ")).unwrap_or_default(),
        ),
        "exit" => Command::Exit,
        "keyword" => match words.get(1) {
            Some(key) => Command::Keyword(key.to_string(), words[2..].join(" ")),
            None => Command::Unknown(rest.to_string()),
        },
        "reduced-motion" | "set-reduced-motion" => Command::ToggleReducedMotion,
        other => Command::Unknown(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_commands_the_shell_and_bar_send() {
        // `ekkisuland/i3.py::switch_workspace`
        assert_eq!(
            parse_commands("workspace --no-auto-back-and-forth \"2\""),
            vec![Command::Workspace(2)]
        );
        // `ekkisubar::switch_workspace` uses a bare i3-msg command.
        assert_eq!(parse_commands("workspace 3"), vec![Command::Workspace(3)]);
        // `i3.py::focus_window` matches by container id.
        assert_eq!(parse_commands("[con_id=1004] focus"), vec![Command::FocusWindow(1004)]);
        assert_eq!(
            parse_commands("move container to workspace number 2"),
            vec![Command::MoveToWorkspace(2)]
        );
    }

    #[test]
    fn tree_carries_the_fields_the_daemon_reducer_reads() {
        let snapshot = Snapshot {
            screen_w: 1600,
            screen_h: 900,
            work: (0, 40, 1600, 860),
            active_ws: 1,
            outputs: vec![(0, 0, 1600, 900)],
            workspaces: vec![WsSnap {
                id: 1,
                focused: true,
                visible: true,
                output: 0,
                windows: vec![WinSnap {
                    id: 1000,
                    xid: 12,
                    title: "term 1".into(),
                    class: "XTerm".into(),
                    instance: "xterm".into(),
                    ws: 1,
                    focused: true,
                    floating: false,
                    fullscreen: false,
                }],
            }],
        };
        let tree: Value = serde_json::from_str(&tree_json(&snapshot)).unwrap();
        let ws = &tree["nodes"][0]["nodes"][0]["nodes"][0];
        assert_eq!(ws["type"], "workspace");
        assert_eq!(ws["name"], "1");
        assert_eq!(ws["nodes"][0]["window"], 12);
        assert_eq!(ws["nodes"][0]["window_properties"]["class"], "XTerm");
        assert_eq!(ws["nodes"][0]["floating"], "auto_off");
    }
}
