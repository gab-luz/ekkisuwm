//! ekkisuctl — control a running ekkisuwm, like `hyprctl` controls Hyprland.
//!
//! It speaks the i3 IPC protocol ekkisuwm serves, so it needs no X
//! connection: the socket is `--socket`, else `$I3SOCK` (set for everything
//! ekkisuwm starts), else `$XDG_RUNTIME_DIR/i3/ipc-socket.<display>`.
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::ExitCode;

const RUN_COMMAND: u32 = 0;
const GET_WORKSPACES: u32 = 1;
const GET_OUTPUTS: u32 = 3;
const GET_TREE: u32 = 4;
const GET_VERSION: u32 = 7;

const USAGE: &str = "\
ekkisuctl — control a running ekkisuwm (like hyprctl)

usage: ekkisuctl [-j] [--socket PATH] COMMAND [ARGS]
       ekkisuctl --batch \"COMMAND ; COMMAND ...\"

commands:
  dispatch DISPATCHER [ARG]   run a dispatcher (workspace 2, togglefloating,
                              exec kitty, movetoworkspace 3, killactive ...)
  keyword KEY VALUE           change a config value until the next reload
                              (general:gaps_out 20, decoration:rounding 0)
  reload                      reload the config file
  clients                     list windows
  activewindow                the focused window
  workspaces                  list workspaces
  activeworkspace             the focused workspace
  monitors                    list outputs
  version                     ekkisuwm and ekkisuctl versions

  -j, --json                  print JSON instead of text
  --socket PATH               talk to this socket
";

fn main() -> ExitCode {
    // `ekkisuctl clients | head` must end quietly when head closes the pipe,
    // like any Unix tool, instead of panicking on the failed write.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let mut json_out = false;
    let mut socket: Option<PathBuf> = None;
    let mut batch: Option<String> = None;
    let mut rest: Vec<String> = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-j" | "--json" if rest.is_empty() => json_out = true,
            "--socket" | "-s" if rest.is_empty() => socket = args.next().map(PathBuf::from),
            "--batch" if rest.is_empty() => batch = args.next(),
            "-h" | "--help" if rest.is_empty() => {
                print!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            _ => rest.push(arg),
        }
    }
    let socket = socket.unwrap_or_else(default_socket);

    if let Some(commands) = batch {
        return run(&socket, &commands);
    }
    let Some(command) = rest.first().map(String::as_str) else {
        eprint!("{USAGE}");
        return ExitCode::from(2);
    };
    let args = rest[1..].join(" ");
    match command {
        "dispatch" => {
            if args.is_empty() {
                return fail("dispatch needs a dispatcher name");
            }
            run(&socket, &format!("dispatch {args}"))
        }
        "keyword" => {
            if rest.len() < 3 {
                return fail("usage: ekkisuctl keyword KEY VALUE");
            }
            run(&socket, &format!("keyword {args}"))
        }
        "reload" => run(&socket, "reload"),
        "clients" | "activewindow" => {
            let tree = match query(&socket, GET_TREE, "") {
                Ok(tree) => tree,
                Err(error) => return fail(&error),
            };
            let mut clients = Vec::new();
            collect_clients(&tree, "", &mut clients);
            if command == "activewindow" {
                clients.retain(|c| c["focused"] == true);
                if clients.is_empty() {
                    println!("Invalid");
                    return ExitCode::SUCCESS;
                }
            }
            if json_out {
                let value = if command == "activewindow" { clients[0].clone() } else { Value::Array(clients) };
                println!("{}", serde_json::to_string_pretty(&value).unwrap_or_default());
            } else {
                for c in &clients {
                    println!(
                        "Window {} -> {}:\n\tworkspace: {}\n\tclass: {}\n\tinitialClass: {}\n\ttitle: {}\n\tfloating: {}\n\tfullscreen: {}\n\tfocused: {}\n",
                        c["address"].as_str().unwrap_or(""),
                        c["title"].as_str().unwrap_or(""),
                        c["workspace"].as_str().unwrap_or(""),
                        c["class"].as_str().unwrap_or(""),
                        c["instance"].as_str().unwrap_or(""),
                        c["title"].as_str().unwrap_or(""),
                        flag(&c["floating"]),
                        flag(&c["fullscreen"]),
                        flag(&c["focused"]),
                    );
                }
            }
            ExitCode::SUCCESS
        }
        "workspaces" | "activeworkspace" => {
            let mut list = match query(&socket, GET_WORKSPACES, "") {
                Ok(Value::Array(list)) => list,
                Ok(_) => Vec::new(),
                Err(error) => return fail(&error),
            };
            if command == "activeworkspace" {
                list.retain(|w| w["focused"] == true);
            }
            if json_out {
                let value = if command == "activeworkspace" {
                    list.first().cloned().unwrap_or(Value::Null)
                } else {
                    Value::Array(list)
                };
                println!("{}", serde_json::to_string_pretty(&value).unwrap_or_default());
            } else {
                for w in &list {
                    println!(
                        "workspace ID {} ({}) on monitor {}:\n\tvisible: {}\n\tfocused: {}\n",
                        w["num"],
                        w["name"].as_str().unwrap_or(""),
                        w["output"].as_str().unwrap_or(""),
                        flag(&w["visible"]),
                        flag(&w["focused"]),
                    );
                }
            }
            ExitCode::SUCCESS
        }
        "monitors" => {
            let list = match query(&socket, GET_OUTPUTS, "") {
                Ok(Value::Array(list)) => list,
                Ok(_) => Vec::new(),
                Err(error) => return fail(&error),
            };
            if json_out {
                println!("{}", serde_json::to_string_pretty(&list).unwrap_or_default());
            } else {
                for (index, m) in list.iter().enumerate() {
                    let r = &m["rect"];
                    println!(
                        "Monitor {} (ID {}):\n\t{}x{} at {}x{}\n\tactive workspace: {}\n\tactive: {}\n",
                        m["name"].as_str().unwrap_or(""),
                        index,
                        r["width"],
                        r["height"],
                        r["x"],
                        r["y"],
                        m["current_workspace"].as_str().unwrap_or(""),
                        flag(&m["active"]),
                    );
                }
            }
            ExitCode::SUCCESS
        }
        "version" => {
            let wm = query(&socket, GET_VERSION, "")
                .ok()
                .and_then(|v| v["human_readable"].as_str().map(str::to_string))
                .unwrap_or_else(|| "not running".into());
            if json_out {
                println!("{}", json!({"ekkisuctl": env!("CARGO_PKG_VERSION"), "wm": wm}));
            } else {
                println!("ekkisuctl {}\nwm: {wm}", env!("CARGO_PKG_VERSION"));
            }
            ExitCode::SUCCESS
        }
        other => fail(&format!("unknown command {other:?} (see ekkisuctl --help)")),
    }
}

fn flag(value: &Value) -> u8 {
    u8::from(value.as_bool().unwrap_or(false))
}

fn fail(message: &str) -> ExitCode {
    eprintln!("ekkisuctl: {message}");
    ExitCode::FAILURE
}

/// Send commands; print `ok`, or each error, like hyprctl.
fn run(socket: &PathBuf, commands: &str) -> ExitCode {
    match query(socket, RUN_COMMAND, commands) {
        Ok(Value::Array(results)) => {
            let errors: Vec<String> = results
                .iter()
                .filter(|r| r["success"] != true)
                .map(|r| r["error"].as_str().unwrap_or("failed").to_string())
                .collect();
            if errors.is_empty() {
                println!("ok");
                ExitCode::SUCCESS
            } else {
                for error in errors {
                    eprintln!("ekkisuctl: {error}");
                }
                ExitCode::FAILURE
            }
        }
        Ok(other) => fail(&format!("unexpected reply: {other}")),
        Err(error) => fail(&error),
    }
}

fn default_socket() -> PathBuf {
    if let Some(path) = std::env::var_os("I3SOCK").filter(|p| !p.is_empty()) {
        return PathBuf::from(path);
    }
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    let display = std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into());
    let number = display.rsplit(':').next().unwrap_or("0").split('.').next().unwrap_or("0").to_string();
    PathBuf::from(runtime).join("i3").join(format!("ipc-socket.{number}"))
}

/// One i3 IPC round trip: "i3-ipc", length, type, payload.
fn query(socket: &PathBuf, kind: u32, payload: &str) -> Result<Value, String> {
    let mut stream = UnixStream::connect(socket)
        .map_err(|e| format!("cannot reach ekkisuwm at {} ({e}). Is it running?", socket.display()))?;
    let mut message = Vec::with_capacity(14 + payload.len());
    message.extend_from_slice(b"i3-ipc");
    message.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    message.extend_from_slice(&kind.to_le_bytes());
    message.extend_from_slice(payload.as_bytes());
    stream.write_all(&message).map_err(|e| e.to_string())?;
    let mut header = [0u8; 14];
    stream.read_exact(&mut header).map_err(|e| e.to_string())?;
    if &header[..6] != b"i3-ipc" {
        return Err("not an i3 IPC reply".into());
    }
    let length = u32::from_le_bytes([header[6], header[7], header[8], header[9]]) as usize;
    let mut body = vec![0u8; length];
    stream.read_exact(&mut body).map_err(|e| e.to_string())?;
    serde_json::from_slice(&body).map_err(|e| format!("bad reply: {e}"))
}

/// Walk the i3 tree and pick out windows, remembering their workspace.
fn collect_clients(node: &Value, workspace: &str, out: &mut Vec<Value>) {
    let workspace = if node["type"] == "workspace" { node["name"].as_str().unwrap_or(workspace) } else { workspace };
    if let Some(xid) = node["window"].as_u64() {
        let props = &node["window_properties"];
        out.push(json!({
            "address": format!("0x{xid:x}"),
            "id": node["id"],
            "title": node["name"].as_str().unwrap_or(""),
            "class": props["class"].as_str().unwrap_or(""),
            "instance": props["instance"].as_str().unwrap_or(""),
            "workspace": workspace,
            // Fullscreen windows sit in floating_nodes too: trust the flag.
            "floating": node["floating"] == "user_on",
            "fullscreen": node["fullscreen_mode"].as_u64().unwrap_or(0) > 0,
            "focused": node["focused"] == true,
        }));
    }
    for child in node["nodes"].as_array().into_iter().flatten() {
        collect_clients(child, workspace, out);
    }
    for child in node["floating_nodes"].as_array().into_iter().flatten() {
        collect_clients(child, workspace, out);
    }
}
