//! ekkisuwm — the Ekkisuland X11 window manager and compositor.
//!
//! A Hyprland-like session for X11/XLibre:
//!   * this process owns layout (dwindle or master), focus, workspaces, input
//!     policy and every animation (bezier curves, Hyprland's animation tree);
//!   * `comp` (C, Composite + GLX) draws: rounded corners, gradient borders,
//!     shadows, blur, fades and the visual motion, all from one draw list that
//!     this file builds per frame;
//!   * real X windows are configured once per layout change, never per frame:
//!     motion is visual. Windows of hidden workspaces stay mapped, parked off
//!     screen, so a slide always shows live content;
//!   * fullscreen windows (games: GL, Vulkan, Proton/DXVK) get the compositor
//!     out of the way (unredirect) once nothing animates;
//!   * the Slint shell reads state through the i3 IPC server in `ipc.rs`.

mod anim;
mod comp;
mod config;
mod ipc;
mod layout;

use std::collections::{HashMap, VecDeque};
use std::os::fd::{AsRawFd, RawFd};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime};

use x11rb::atom_manager;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::CURRENT_TIME;

use anim::{mix_argb, Anim, AnimRect, Spec};
use comp::{Blur, Compositor, Item};
use config::{Config, Gradient};
use ipc::{Command, Inbound, Snapshot, WinSnap, WsSnap};
use layout::{Dwindle, Rect};

type AnyResult = Result<(), Box<dyn std::error::Error>>;

/// Special (scratchpad) workspaces are numbered from here.
const SPECIAL_BASE: u32 = 1000;
/// Hidden windows are parked here: mapped, rendering, never on screen.
const HIDE_X: i32 = -30000;
/// Frame pacing when the GL driver does not block in SwapBuffers.
const FRAME_FALLBACK_MS: i32 = 7;
/// Idle wake-up, for config reload checks only.
const IDLE_MS: i32 = 1000;
/// A fullscreen window must be stable this long before compositing stops.
const UNREDIRECT_DELAY: Duration = Duration::from_millis(250);
/// `code:NN` binds carry a raw keycode with this flag instead of a keysym.
const KEYCODE_FLAG: u32 = 0x8000_0000;
/// Open animations start when the client first paints, or after this.
const OPEN_WAIT: Duration = Duration::from_millis(300);

atom_manager! {
    pub Atoms: AtomsCookie {
        WM_PROTOCOLS,
        WM_DELETE_WINDOW,
        WM_TAKE_FOCUS,
        WM_STATE,
        WM_CHANGE_STATE,
        WM_TRANSIENT_FOR,
        WM_HINTS,
        WM_NORMAL_HINTS,
        _NET_SUPPORTED,
        _NET_SUPPORTING_WM_CHECK,
        _NET_WM_NAME,
        _NET_WM_PID,
        _NET_WM_STATE,
        _NET_WM_STATE_FULLSCREEN,
        _NET_WM_STATE_HIDDEN,
        _NET_WM_STATE_DEMANDS_ATTENTION,
        _NET_WM_STATE_ABOVE,
        _NET_WM_STATE_MAXIMIZED_VERT,
        _NET_WM_STATE_MAXIMIZED_HORZ,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_NORMAL,
        _NET_WM_WINDOW_TYPE_DOCK,
        _NET_WM_WINDOW_TYPE_DIALOG,
        _NET_WM_WINDOW_TYPE_UTILITY,
        _NET_WM_WINDOW_TYPE_SPLASH,
        _NET_WM_WINDOW_TYPE_NOTIFICATION,
        _NET_WM_WINDOW_TYPE_TOOLBAR,
        _NET_WM_WINDOW_TYPE_DESKTOP,
        _NET_WM_STRUT,
        _NET_WM_STRUT_PARTIAL,
        _NET_WM_DESKTOP,
        _NET_WM_MOVERESIZE,
        _NET_WM_BYPASS_COMPOSITOR,
        _NET_FRAME_EXTENTS,
        _NET_REQUEST_FRAME_EXTENTS,
        _NET_CLOSE_WINDOW,
        _NET_ACTIVE_WINDOW,
        _NET_CLIENT_LIST,
        _NET_CLIENT_LIST_STACKING,
        _NET_CURRENT_DESKTOP,
        _NET_NUMBER_OF_DESKTOPS,
        _NET_WORKAREA,
        _NET_DESKTOP_GEOMETRY,
        UTF8_STRING,
        I3_SOCKET_PATH,
        _NET_WM_STATE_MODAL,
        _NET_WM_STATE_STICKY,
        _GTK_FRAME_EXTENTS,
        _GTK_EDGE_CONSTRAINTS,
    }
}

// --- resolved settings ----------------------------------------------------

#[derive(Clone, Debug)]
struct Anims {
    windows_in: Spec,
    windows_out: Spec,
    windows_move: Spec,
    fade_in: Spec,
    fade_out: Spec,
    fade_dim: Spec,
    border: Spec,
    workspaces: Spec,
    special: Spec,
}

#[derive(Clone, Debug)]
struct Look {
    gaps_in: i32,
    gaps_out: i32,
    border: i32,
    active: Gradient,
    inactive: Gradient,
    rounding: f32,
    active_opacity: f32,
    inactive_opacity: f32,
    dim_inactive: bool,
    dim_strength: f32,
    dim_special: f32,
    shadow: bool,
    shadow_range: f32,
    shadow_power: f32,
    shadow_color: u32,
    blur: bool,
    /// Hyprland `blur:new_optimizations`: tiled windows blur a cached
    /// background instead of sampling live content behind them.
    blur_new_opt: bool,
    /// Hyprland `blur:xray`: floating windows use the cached background too.
    blur_xray: bool,
    master: bool,
    preserve_split: bool,
    mfact: f32,
    follow_mouse: bool,
    new_ws: u32,
    unredirect: bool,
    anims: Anims,
}

impl Look {
    fn from(cfg: &Config) -> Look {
        let a = |n: &str| cfg.anim(n);
        Look {
            gaps_in: cfg.int("general:gaps_in", 5),
            gaps_out: cfg.int("general:gaps_out", 20),
            border: cfg.int("general:border_size", 2),
            active: cfg.gradient("general:col.active_border", Gradient { a: 0xee33ccff, b: 0xee00ff99, angle: 45.0 }),
            inactive: cfg.gradient("general:col.inactive_border", Gradient { a: 0xaa595959, b: 0xaa595959, angle: 0.0 }),
            rounding: cfg.int("decoration:rounding", 10) as f32,
            active_opacity: cfg.float("decoration:active_opacity", 1.0),
            inactive_opacity: cfg.float("decoration:inactive_opacity", 1.0),
            dim_inactive: cfg.bool("decoration:dim_inactive", false),
            dim_strength: cfg.float("decoration:dim_strength", 0.5),
            dim_special: cfg.float("decoration:dim_special", 0.2),
            shadow: cfg.bool("decoration:shadow:enabled", cfg.bool("decoration:drop_shadow", true)),
            shadow_range: cfg.int("decoration:shadow:range", cfg.int("decoration:shadow_range", 4)) as f32,
            shadow_power: cfg.int("decoration:shadow:render_power", 3) as f32,
            shadow_color: cfg.color("decoration:shadow:color", cfg.color("decoration:col.shadow", 0xee1a1a1a)),
            blur: cfg.bool("decoration:blur:enabled", true),
            blur_new_opt: cfg.bool("decoration:blur:new_optimizations", true),
            blur_xray: cfg.bool("decoration:blur:xray", false),
            master: cfg.str("general:layout").map(|l| l.trim() == "master").unwrap_or(false),
            preserve_split: cfg.bool("dwindle:preserve_split", true),
            mfact: cfg.float("master:mfact", 0.55),
            follow_mouse: cfg.int("input:follow_mouse", 1) != 0,
            new_ws: cfg.int("ekkisu:new_window_workspace", 6).max(0) as u32,
            unredirect: cfg.bool("ekkisu:unredirect_fullscreen", true),
            anims: Anims {
                windows_in: a("windowsIn"),
                windows_out: a("windowsOut"),
                windows_move: a("windowsMove"),
                fade_in: a("fadeIn"),
                fade_out: a("fadeOut"),
                fade_dim: a("fadeDim"),
                border: a("border"),
                workspaces: a("workspaces"),
                special: a("specialWorkspace"),
            },
        }
    }
}

// --- state ----------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct WsSlide {
    from: u32,
    to: u32,
    t: Anim,
    started: Instant,
    frames: u32,
    logged: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragKind {
    Move,
    Resize,
}

#[derive(Clone, Copy, Debug)]
struct Drag {
    id: u32,
    kind: DragKind,
    off_x: i32,
    off_y: i32,
    start_ptr: (i32, i32),
    start_geom: Rect,
    last_ptr: (i32, i32),
    was_tiled: bool,
    /// Resize edges: -1 left/top, +1 right/bottom.
    edge: (i32, i32),
}

#[derive(Clone, Debug, Default)]
struct RuleFx {
    opacity: Option<(f32, f32)>,
    no_border: bool,
    no_shadow: bool,
    no_blur: bool,
    rounding: Option<f32>,
    game: bool,
    no_anim: bool,
}

struct Client {
    id: u32,
    win: Window,
    ws: u32,
    floating: bool,
    fullscreen: bool,
    maximized: bool,
    urgent: bool,
    title: String,
    class: String,
    instance: String,
    transient: Option<Window>,
    /// Where the client should be when its workspace is shown.
    layout: Rect,
    /// Last geometry sent to the server (offscreen while hidden).
    geom: Rect,
    float_geom: Option<Rect>,
    hidden_state: bool,
    vis: AnimRect,
    alpha: Anim,
    scale: Anim,
    border_t: Anim,
    dim: Anim,
    pending_open: Option<Instant>,
    fx: RuleFx,
    bypass: u32,
    input_hint: bool,
    take_focus: bool,
    /// `_GTK_FRAME_EXTENTS` (left, right, top, bottom): the client-side
    /// shadow margin around what the user sees as the window.
    csd: Frame,
    /// Last `_GTK_EDGE_CONSTRAINTS` written (tiled edges), to avoid churn.
    edges: Option<u32>,
    /// Iconified (ICCCM IconicState): unmapped by us until restored.
    minimized: bool,
    /// Unmaps we caused; their UnmapNotify is not a withdrawal.
    expected_unmaps: u32,
    above: bool,
    modal: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Frame {
    left: i32,
    right: i32,
    top: i32,
    bottom: i32,
}

impl Frame {
    fn is_empty(self) -> bool {
        self == Frame::default()
    }
    /// The window rect for a visible rect.
    fn grow(self, r: Rect) -> Rect {
        Rect { x: r.x - self.left, y: r.y - self.top, w: r.w + self.left + self.right, h: r.h + self.top + self.bottom }
    }
    /// The visible rect for a window rect.
    fn shrink(self, r: Rect) -> Rect {
        Rect {
            x: r.x + self.left,
            y: r.y + self.top,
            w: (r.w - self.left - self.right).max(1),
            h: (r.h - self.top - self.bottom).max(1),
        }
    }
}

impl Client {
    /// What the user sees as the window (without a CSD shadow margin).
    fn visible(&self) -> Rect {
        self.csd.shrink(self.layout)
    }
}

/// A window that is gone but still fading out.
struct Ghost {
    win: Window,
    ws: u32,
    rect: (f32, f32, f32, f32),
    alpha: Anim,
    scale: Anim,
    radius: f32,
    border: f32,
    colors: (u32, u32, f32),
    shadow: bool,
}

#[derive(Clone, Copy, Debug)]
struct KeyBind {
    keycode: u8,
    mods: u16,
    index: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Top,
    Bottom,
    Left,
    Right,
}

struct Wm {
    conn: RustConnection,
    root: Window,
    screen_w: i32,
    screen_h: i32,
    atoms: Atoms,

    cfg: Config,
    cfg_path: Option<PathBuf>,
    /// Modification times of the config and every file it sources.
    cfg_mtime: Vec<Option<SystemTime>>,
    cfg_checked: Instant,
    /// inotify on the directories holding the config files; -1 means poll.
    cfg_watch: RawFd,
    /// Per-frame item buffer, reused across frames.
    items: Vec<Item>,
    /// Set by `dispatch` when it does not know the dispatcher.
    unknown_dispatcher: bool,
    look: Look,
    comp: Option<Compositor>,
    want_comp: bool,

    clients: Vec<Client>,
    ghosts: Vec<Ghost>,
    docks: Vec<Window>,
    struts: Vec<(Side, i32, i32, i32)>,
    trees: HashMap<u32, Dwindle>,

    ws: u32,
    prev_ws: u32,
    ws_max: u32,
    outputs: Vec<Rect>,
    slides: Vec<WsSlide>,
    special: Option<u32>,
    special_last: Option<u32>,
    special_anim: Anim,
    special_names: Vec<String>,
    reduced: bool,

    focus: Option<u32>,
    last_focus: HashMap<u32, u32>,
    drag: Option<Drag>,
    pending_motion: bool,
    last_pointer: (i32, i32),
    next_id: u32,
    keys: Vec<KeyBind>,
    numlock: u16,
    pending: VecDeque<Event>,

    incoming: Option<Receiver<Inbound>>,
    subscribers: Vec<Sender<String>>,
    ipc: Option<ipc::Handle>,
    read_fd: RawFd,

    running: bool,
    dirty: bool,
    redraw: bool,
    verbose: bool,
    suspend_since: Option<Instant>,
    last_frame: Instant,
    last_frame_cost: Duration,
    frame_count: u64,
    frame_us_total: i64,
    frame_us_max: i64,
}

fn main() -> AnyResult {
    let mut i3_socket: Option<PathBuf> = None;
    let mut reduced = false;
    let mut anim_ms: Option<u64> = None;
    let mut verbose = false;
    let mut want_comp = true;
    let mut cfg_path: Option<PathBuf> = None;
    let mut check_config = false;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--i3-socket" => i3_socket = args.next().map(PathBuf::from),
            "--reduced-motion" => reduced = true,
            "--animation-ms" => anim_ms = args.next().and_then(|value| value.parse().ok()),
            "--config" | "-c" => cfg_path = args.next().map(PathBuf::from),
            "--no-compositor" => want_comp = false,
            "--verbose" | "-v" => verbose = true,
            "--print-default-config" => {
                print!("{}", config::DEFAULT_CONFIG);
                return Ok(());
            }
            // Acted on after all arguments, so `--config` may come either side.
            "--check-config" => check_config = true,
            "--version" | "-V" => {
                println!("ekkisuwm {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--help" | "-h" => {
                print!("{USAGE}");
                return Ok(());
            }
            other => {
                eprintln!("ekkisuwm: unknown argument {other}");
                std::process::exit(2);
            }
        }
    }

    if check_config {
        let cfg = Config::load(cfg_path.as_deref());
        for error in &cfg.errors {
            eprintln!("error: {error}");
        }
        for key in &cfg.unknown {
            eprintln!("note: unknown keyword {key} (ignored)");
        }
        println!("{} binds, {} mouse binds, {} rules, {} errors", cfg.binds.len(), cfg.mouse_binds.len(), cfg.rules.len(), cfg.errors.len());
        std::process::exit(if cfg.errors.is_empty() { 0 } else { 1 });
    }

    // Children are never waited for: let the kernel reap them.
    unsafe {
        libc::signal(libc::SIGCHLD, libc::SIG_IGN);
    }

    if cfg_path.is_none() {
        write_first_config();
    }
    let mut cfg = Config::load(cfg_path.as_deref());
    if let Some(ms) = anim_ms {
        // Legacy flag: one duration for the workspace slide.
        let line = format!("animation = workspaces, 1, {}, easeOutQuint, slide", ms as f32 / 100.0);
        let extra = Config::parse_str(&line);
        cfg.animations.extend(extra.animations);
    }
    for error in &cfg.errors {
        eprintln!("ekkisuwm: config: {error}");
    }
    reduced |= cfg.bool("ekkisu:reduced_motion", false);
    let look = Look::from(&cfg);

    let (conn, screen_num) = RustConnection::connect(None)?;
    let screen = &conn.setup().roots[screen_num];
    let root = screen.root;
    let screen_w = screen.width_in_pixels as i32;
    let screen_h = screen.height_in_pixels as i32;
    let atoms = Atoms::new(&conn)?.reply()?;
    let outputs = detect_outputs(&conn, screen_w, screen_h);
    let start_ws = if look.new_ws > 0 { look.new_ws } else { 1 };
    let now = Instant::now();
    let mut slides: Vec<WsSlide> = (0..outputs.len())
        .map(|index| idle_slide((index + 1) as u32, now))
        .collect();
    slides[ws_output_index(outputs.len(), start_ws)] = idle_slide(start_ws, now);

    let mut fds = [0 as libc::c_int; 2];
    let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) };
    if rc != 0 {
        return Err("pipe2 failed".into());
    }

    let (tx, rx) = channel::<Inbound>();
    let socket_path = i3_socket.unwrap_or_else(default_socket_path);
    let ipc = match ipc::start(&socket_path, fds[1], tx) {
        Ok(handle) => {
            eprintln!("ekkisuwm: i3 IPC on {}", handle.path.display());
            Some(handle)
        }
        Err(error) => {
            eprintln!("ekkisuwm: i3 IPC unavailable ({}): {}", socket_path.display(), error);
            None
        }
    };
    let cfg_mtime = cfg_stamp(&cfg_path, &cfg.sources);

    let mut wm = Wm {
        conn,
        root,
        screen_w,
        screen_h,
        atoms,
        cfg,
        cfg_path,
        cfg_mtime,
        cfg_checked: now,
        cfg_watch: -1,
        items: Vec::new(),
        unknown_dispatcher: false,
        look,
        comp: None,
        want_comp,
        clients: Vec::new(),
        ghosts: Vec::new(),
        docks: Vec::new(),
        struts: Vec::new(),
        trees: HashMap::new(),
        ws: start_ws,
        prev_ws: start_ws,
        ws_max: start_ws,
        outputs,
        slides,
        special: None,
        special_last: None,
        special_anim: Anim::fixed(0.0),
        special_names: Vec::new(),
        reduced,
        focus: None,
        last_focus: HashMap::new(),
        drag: None,
        pending_motion: false,
        last_pointer: (-1, -1),
        next_id: 1000,
        keys: Vec::new(),
        numlock: 0,
        pending: VecDeque::new(),
        incoming: Some(rx),
        subscribers: Vec::new(),
        ipc,
        read_fd: fds[0],
        running: true,
        dirty: true,
        redraw: true,
        verbose,
        suspend_since: None,
        last_frame: now,
        last_frame_cost: Duration::ZERO,
        frame_count: 0,
        frame_us_total: 0,
        frame_us_max: 0,
    };

    wm.run()?;
    // Stop compositing before the X connection goes, so the screen is left
    // drawing windows directly.
    wm.comp = None;
    if let Some(handle) = &wm.ipc {
        let _ = std::fs::remove_file(&handle.path);
    }
    Ok(())
}

const USAGE: &str = r#"ekkisuwm — Ekkisuland X11 window manager and compositor (Hyprland-like)

ekkisuwm [--config PATH] [--no-compositor] [--reduced-motion]
         [--i3-socket PATH] [--animation-ms N] [--verbose]
ekkisuwm --print-default-config | --check-config [--config PATH] | --version

Config: ~/.config/ekkisuwm/ekkisuwm.conf, Hyprland syntax, reloaded on save.
"#;

fn idle_slide(ws: u32, now: Instant) -> WsSlide {
    WsSlide { from: ws, to: ws, t: Anim::fixed(1.0), started: now, frames: 0, logged: true }
}

/// Like Hyprland: on the first run, write the defaults to
/// `~/.config/ekkisuwm/ekkisuwm.conf` so there is a file to edit.
fn write_first_config() {
    let path = Config::default_path();
    if path.exists() {
        return;
    }
    let header = "# ekkisuwm configuration (Hyprland syntax), written on first run.\n\
                  # Saved changes apply at once. Validate: ekkisuwm --check-config\n\
                  # Change at runtime: ekkisuctl keyword general:gaps_out 20\n\n";
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|_| std::fs::write(&path, format!("{header}{}", config::DEFAULT_CONFIG)));
    match written {
        Ok(()) => eprintln!("ekkisuwm: wrote default config to {}", path.display()),
        Err(error) => eprintln!("ekkisuwm: could not write {}: {error}", path.display()),
    }
}

fn cfg_files(path: &Option<PathBuf>, sources: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = vec![path.clone().unwrap_or_else(Config::default_path)];
    files.extend(sources.iter().cloned());
    files
}

fn cfg_stamp(path: &Option<PathBuf>, sources: &[PathBuf]) -> Vec<Option<SystemTime>> {
    cfg_files(path, sources)
        .iter()
        .map(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
        .collect()
}

fn default_socket_path() -> PathBuf {
    if let Ok(path) = std::env::var("I3SOCK") {
        if !path.is_empty() {
            return PathBuf::from(path);
        }
    }
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    let display = std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into());
    let suffix = display.trim_start_matches(':').split('.').next().unwrap_or("0");
    PathBuf::from(runtime).join("i3").join(format!("ipc-socket.{suffix}"))
}

/// Which output a workspace lives on. Workspaces are dealt out round-robin, so
/// a monitor's workspaces never move under it.
fn ws_output_index(count: usize, ws: u32) -> usize {
    if count <= 1 || ws >= SPECIAL_BASE {
        0
    } else {
        ((ws.max(1) - 1) as usize) % count
    }
}

/// The Xinerama screens left to right, or the whole root.
fn detect_outputs(conn: &RustConnection, screen_w: i32, screen_h: i32) -> Vec<Rect> {
    use x11rb::protocol::xinerama::ConnectionExt as _;
    let present = conn
        .query_extension(b"XINERAMA")
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .map(|reply| reply.present)
        .unwrap_or(false);
    if present {
        if let Some(reply) = conn.xinerama_query_screens().ok().and_then(|cookie| cookie.reply().ok()) {
            let mut rects: Vec<Rect> = reply
                .screen_info
                .iter()
                .map(|s| Rect { x: s.x_org as i32, y: s.y_org as i32, w: s.width as i32, h: s.height as i32 })
                .collect();
            rects.sort_by_key(|rect| (rect.x, rect.y));
            rects.dedup_by_key(|rect| (rect.x, rect.y, rect.w, rect.h));
            if rects.len() > 1 {
                return rects;
            }
        }
    }
    vec![Rect { x: 0, y: 0, w: screen_w, h: screen_h }]
}

/// X keysym for a Hyprland/xkb key name.
fn keysym_for(name: &str) -> Option<u32> {
    if let Some(code) = name.strip_prefix("code:") {
        return code.parse::<u32>().ok().map(|c| KEYCODE_FLAG | c);
    }
    let lower = name.to_ascii_lowercase();
    if name.chars().count() == 1 {
        let c = lower.chars().next()?;
        if c.is_ascii_graphic() {
            return Some(c as u32);
        }
    }
    let fixed = match lower.as_str() {
        "return" | "enter" => 0xff0d,
        "tab" => 0xff09,
        "space" => 0x20,
        "escape" | "esc" => 0xff1b,
        "backspace" => 0xff08,
        "delete" => 0xffff,
        "insert" => 0xff63,
        "home" => 0xff50,
        "end" => 0xff57,
        "prior" | "page_up" | "pageup" => 0xff55,
        "next" | "page_down" | "pagedown" => 0xff56,
        "left" => 0xff51,
        "up" => 0xff52,
        "right" => 0xff53,
        "down" => 0xff54,
        "print" => 0xff61,
        "comma" => 0x2c,
        "period" => 0x2e,
        "slash" => 0x2f,
        "minus" => 0x2d,
        "equal" => 0x3d,
        "plus" => 0x2b,
        "semicolon" => 0x3b,
        "apostrophe" => 0x27,
        "grave" => 0x60,
        "backslash" => 0x5c,
        "bracketleft" => 0x5b,
        "bracketright" => 0x5d,
        "xf86audioraisevolume" => 0x1008ff13,
        "xf86audiolowervolume" => 0x1008ff11,
        "xf86audiomute" => 0x1008ff12,
        "xf86audiomicmute" => 0x1008ffb2,
        "xf86audioplay" => 0x1008ff14,
        "xf86audiopause" => 0x1008ff31,
        "xf86audionext" => 0x1008ff17,
        "xf86audioprev" => 0x1008ff16,
        "xf86monbrightnessup" => 0x1008ff02,
        "xf86monbrightnessdown" => 0x1008ff03,
        _ => 0,
    };
    if fixed != 0 {
        return Some(fixed);
    }
    if let Some(n) = lower.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
        if (1..=24).contains(&n) {
            return Some(0xffbe + n - 1);
        }
    }
    None
}

/// Pointer button for a Hyprland mouse key name.
fn button_for(name: &str) -> Option<u8> {
    Some(match name {
        "mouse:272" => 1,
        "mouse:274" => 2,
        "mouse:273" => 3,
        "mouse_up" => 4,
        "mouse_down" => 5,
        "mouse_left" => 6,
        "mouse_right" => 7,
        "mouse:275" => 8,
        "mouse:276" => 9,
        _ => return None,
    })
}

/// A snapshot of the server's keysym table.
struct KeyMap {
    min: u8,
    per: usize,
    syms: Vec<u32>,
}

impl KeyMap {
    fn keycode(&self, keysym: u32) -> Option<u8> {
        let rows = || self.syms.chunks(self.per).enumerate();
        rows()
            .find(|(_, row)| row.first() == Some(&keysym))
            // Shifted symbols (e.g. `plus`) live in a later column.
            .or_else(|| rows().find(|(_, row)| row.contains(&keysym)))
            .map(|(index, _)| self.min + index as u8)
    }

    /// Raw keycodes (`code:NN`) need no map.
    fn lookup(map: Option<&KeyMap>, keysym: u32) -> Option<u8> {
        if keysym & KEYCODE_FLAG != 0 {
            return u8::try_from(keysym & 0xffff).ok();
        }
        map?.keycode(keysym)
    }
}

fn lerpf(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

impl Wm {
    // -- main loop ----------------------------------------------------------

    fn run(&mut self) -> AnyResult {
        self.setup()?;
        let x_fd = self.conn.stream().as_raw_fd();
        while self.running {
            self.pump();
            if let Some(comp) = &self.comp {
                if comp.dispatch() {
                    self.redraw = true;
                }
            }
            self.drain_ipc();
            if self.pending_motion {
                self.pending_motion = false;
                self.drag_to_pointer();
            }
            self.maybe_reload_config();

            let now = Instant::now();
            self.tick(now);
            self.update_unredirect(now);
            let animating = self.animating(now);
            let can_draw = self.comp.as_ref().map(|c| !c.suspended()).unwrap_or(false);
            if can_draw && (self.redraw || animating) {
                self.render(now);
            }
            if self.dirty {
                self.publish();
            }
            let _ = self.conn.flush();

            // Events read while handling replies sit in x11rb's buffer, where
            // poll(2) cannot see them.
            match self.conn.poll_for_event() {
                Ok(Some(event)) => {
                    self.pending.push_back(event);
                    continue;
                }
                Ok(None) => {}
                Err(error) => {
                    eprintln!("ekkisuwm: X connection closed: {error}");
                    break;
                }
            }

            let timeout = if animating && can_draw {
                let vsynced = self.comp.as_ref().map(|c| c.vsync()).unwrap_or(false);
                if vsynced && self.last_frame_cost >= Duration::from_millis(2) {
                    0
                } else {
                    let since = self.last_frame.elapsed().as_millis() as i32;
                    (FRAME_FALLBACK_MS - since).max(0)
                }
            } else if self.redraw && can_draw {
                0
            } else {
                self.idle_timeout(now)
            };
            let comp_fd = self.comp.as_ref().map(|c| c.fd()).unwrap_or(-1);
            // poll(2) skips entries whose fd is negative.
            let mut pfds = [
                libc::pollfd { fd: x_fd, events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: self.read_fd, events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: comp_fd, events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: self.cfg_watch, events: libc::POLLIN, revents: 0 },
            ];
            unsafe {
                libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, timeout);
            }
            if pfds[1].revents & libc::POLLIN != 0 {
                let mut scratch = [0u8; 256];
                while unsafe { libc::read(self.read_fd, scratch.as_mut_ptr() as *mut libc::c_void, scratch.len()) } > 0 {}
            }
            if pfds[3].revents & libc::POLLIN != 0 {
                self.config_event();
            }
        }
        self.log_frame_stats();
        Ok(())
    }

    /// How long to sleep with nothing animating: until the unredirect delay
    /// runs out, or forever when inotify tells us about config changes.
    fn idle_timeout(&self, now: Instant) -> i32 {
        let mut timeout = if self.cfg_watch >= 0 { -1 } else { IDLE_MS };
        let suspended = self.comp.as_ref().map(|c| c.suspended()).unwrap_or(true);
        if let (Some(since), false) = (self.suspend_since, suspended) {
            let left = UNREDIRECT_DELAY.saturating_sub(now.duration_since(since)).as_millis() as i32 + 1;
            timeout = if timeout < 0 { left } else { timeout.min(left) };
        }
        timeout
    }

    fn pump(&mut self) {
        loop {
            let event = match self.pending.pop_front() {
                Some(event) => event,
                None => match self.conn.poll_for_event() {
                    Ok(Some(event)) => event,
                    Ok(None) => break,
                    Err(error) => {
                        eprintln!("ekkisuwm: X connection closed: {error}");
                        self.running = false;
                        break;
                    }
                },
            };
            if let Err(error) = self.handle(event) {
                eprintln!("ekkisuwm: event error: {error}");
            }
        }
    }

    fn effective_reduced(&self) -> bool {
        self.reduced || self.comp.is_none()
    }

    /// An animation spec, or an instant one under reduced motion.
    fn spec(&self, pick: fn(&Anims) -> &Spec) -> Spec {
        let mut spec = pick(&self.look.anims).clone();
        if self.effective_reduced() {
            spec.enabled = false;
        }
        spec
    }

    // -- setup --------------------------------------------------------------

    fn setup(&mut self) -> AnyResult {
        self.check_no_other_wm()?;
        let mask = EventMask::SUBSTRUCTURE_REDIRECT
            | EventMask::SUBSTRUCTURE_NOTIFY
            | EventMask::STRUCTURE_NOTIFY
            | EventMask::PROPERTY_CHANGE
            | EventMask::FOCUS_CHANGE;
        self.conn
            .change_window_attributes(self.root, &ChangeWindowAttributesAux::new().event_mask(mask))?
            .check()?;
        self.set_root_cursor();
        self.set_ewmh_support()?;
        self.create_check_window()?;
        self.advertise_ipc();
        self.detect_numlock();
        self.grab_bindings();
        self.watch_config();

        if self.want_comp {
            match Compositor::start() {
                Ok(comp) => {
                    eprintln!("ekkisuwm: compositor on (vsync {})", if comp.vsync() { "on" } else { "off" });
                    self.comp = Some(comp);
                    self.apply_comp_settings();
                }
                Err(error) => eprintln!("ekkisuwm: compositor off: {error}"),
            }
        }

        self.clients.clear();
        self.scan_existing()?;
        self.refresh_struts();
        self.relayout_all(false);
        self.focus_workspace(self.ws);
        // We do not reparent; without this Java/AWT apps draw grey or
        // misplace popups. A config `env =` line still wins.
        if std::env::var_os("_JAVA_AWT_WM_NONREPARENTING").is_none() {
            std::env::set_var("_JAVA_AWT_WM_NONREPARENTING", "1");
        }
        for (key, value) in self.cfg.env.clone() {
            std::env::set_var(key, value);
        }
        for command in self.cfg.exec_once.clone() {
            self.spawn(&command);
        }
        for command in self.cfg.exec.clone() {
            self.spawn(&command);
        }
        Ok(())
    }

    fn apply_comp_settings(&self) {
        let Some(comp) = &self.comp else { return };
        let bg = self.cfg.str("misc:background").and_then(config::parse_gradient);
        let (top, bottom) = bg.map(|g| (g.a, g.b)).unwrap_or((0xff1e1e2e, 0xff11111b));
        comp.set_background(top, bottom);
        let passes = if self.look.blur { self.cfg.int("decoration:blur:passes", 2) } else { 0 };
        comp.set_blur(Blur {
            passes,
            size: self.cfg.float("decoration:blur:size", 3.0),
            noise: self.cfg.float("decoration:blur:noise", 0.0117),
            brightness: self.cfg.float("decoration:blur:brightness", 0.8172),
            contrast: self.cfg.float("decoration:blur:contrast", 0.8916),
            vibrancy: self.cfg.float("decoration:blur:vibrancy", 0.1696),
        });
    }

    fn set_root_cursor(&self) {
        let Ok(font) = self.conn.generate_id() else { return };
        if self.conn.open_font(font, b"cursor").is_err() {
            return;
        }
        let Ok(cursor) = self.conn.generate_id() else { return };
        // 68 = XC_left_ptr in the cursor font.
        let _ = self.conn.create_glyph_cursor(cursor, font, font, 68, 69, 0, 0, 0, 0xffff, 0xffff, 0xffff);
        let _ = self.conn.change_window_attributes(self.root, &ChangeWindowAttributesAux::new().cursor(cursor));
        let _ = self.conn.close_font(font);
    }

    fn check_no_other_wm(&self) -> AnyResult {
        let existing = self.prop_u32(self.root, self.atoms._NET_SUPPORTING_WM_CHECK);
        if let Some(window) = existing.first().copied().filter(|window| *window != 0) {
            if self.conn.get_window_attributes(window).ok().and_then(|c| c.reply().ok()).is_some() {
                return Err(format!("another window manager owns this screen (check window 0x{window:x})").into());
            }
        }
        Ok(())
    }

    /// Let i3 clients find the socket the way they find i3's: the
    /// `I3_SOCKET_PATH` root property (i3-msg, bars) and `$I3SOCK` in
    /// everything we start.
    fn advertise_ipc(&self) {
        let Some(ipc) = &self.ipc else { return };
        let path = ipc.path.to_string_lossy().into_owned();
        let _ = self.conn.change_property8(PropMode::REPLACE, self.root, self.atoms.I3_SOCKET_PATH, self.atoms.UTF8_STRING, path.as_bytes());
        std::env::set_var("I3SOCK", &path);
    }

    fn set_ewmh_support(&self) -> AnyResult {
        let a = &self.atoms;
        let supported = [
            a._NET_SUPPORTED,
            a._NET_SUPPORTING_WM_CHECK,
            a._NET_WM_NAME,
            a._NET_WM_STATE,
            a._NET_WM_STATE_FULLSCREEN,
            a._NET_WM_STATE_HIDDEN,
            a._NET_WM_STATE_DEMANDS_ATTENTION,
            a._NET_WM_WINDOW_TYPE,
            a._NET_WM_WINDOW_TYPE_DOCK,
            a._NET_WM_WINDOW_TYPE_DIALOG,
            a._NET_WM_WINDOW_TYPE_SPLASH,
            a._NET_WM_STRUT,
            a._NET_WM_STRUT_PARTIAL,
            a._NET_WM_DESKTOP,
            a._NET_WM_MOVERESIZE,
            a._NET_WM_BYPASS_COMPOSITOR,
            a._NET_FRAME_EXTENTS,
            a._NET_REQUEST_FRAME_EXTENTS,
            a._NET_CLOSE_WINDOW,
            a._NET_ACTIVE_WINDOW,
            a._NET_CLIENT_LIST,
            a._NET_CLIENT_LIST_STACKING,
            a._NET_CURRENT_DESKTOP,
            a._NET_NUMBER_OF_DESKTOPS,
            a._NET_WORKAREA,
            a._NET_DESKTOP_GEOMETRY,
            a.UTF8_STRING,
            a._GTK_FRAME_EXTENTS,
            a._GTK_EDGE_CONSTRAINTS,
            a._NET_WM_STATE_ABOVE,
            a._NET_WM_STATE_MAXIMIZED_VERT,
            a._NET_WM_STATE_MAXIMIZED_HORZ,
            a._NET_WM_STATE_MODAL,
        ];
        self.conn.change_property32(PropMode::REPLACE, self.root, a._NET_SUPPORTED, AtomEnum::ATOM, &supported)?;
        Ok(())
    }

    fn create_check_window(&mut self) -> AnyResult {
        let window = self.conn.generate_id()?;
        self.conn.create_window(
            x11rb::COPY_FROM_PARENT as u8,
            window,
            self.root,
            -1,
            -1,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new().override_redirect(1),
        )?;
        for target in [window, self.root] {
            self.conn.change_property32(PropMode::REPLACE, target, self.atoms._NET_SUPPORTING_WM_CHECK, AtomEnum::WINDOW, &[window])?;
        }
        self.conn.change_property8(PropMode::REPLACE, window, self.atoms._NET_WM_NAME, self.atoms.UTF8_STRING, b"ekkisuwm")?;
        Ok(())
    }

    // -- bindings -----------------------------------------------------------

    fn detect_numlock(&mut self) {
        self.numlock = 0;
        let Some(numlock_code) = self.keycode_for(0xff7f) else { return };
        let Ok(reply) = self.conn.get_modifier_mapping().map(|c| c.reply()) else { return };
        let Ok(map) = reply else { return };
        let per = map.keycodes_per_modifier() as usize;
        for (index, chunk) in map.keycodes.chunks(per.max(1)).enumerate() {
            if chunk.contains(&numlock_code) {
                self.numlock = 1 << index;
            }
        }
    }

    /// The lock-modifier combinations every grab is repeated for, so Caps Lock
    /// and Num Lock never break a binding.
    fn lock_variants(&self) -> Vec<u16> {
        let caps = u16::from(ModMask::LOCK);
        let mut v = vec![0, caps];
        if self.numlock != 0 {
            v.push(self.numlock);
            v.push(self.numlock | caps);
        }
        v
    }

    fn clean_mods(&self, state: u16) -> u16 {
        state & !(u16::from(ModMask::LOCK) | self.numlock) & 0x00ff
    }

    /// The whole keyboard mapping, fetched in one round trip.
    fn keymap(&self) -> Option<KeyMap> {
        let setup = self.conn.setup();
        let min = setup.min_keycode;
        let count = setup.max_keycode - min + 1;
        let mapping = self.conn.get_keyboard_mapping(min, count).ok()?.reply().ok()?;
        Some(KeyMap { min, per: mapping.keysyms_per_keycode.max(1) as usize, syms: mapping.keysyms })
    }

    fn keycode_for(&self, keysym: u32) -> Option<u8> {
        if keysym & KEYCODE_FLAG != 0 {
            return u8::try_from(keysym & 0xffff).ok();
        }
        self.keymap()?.keycode(keysym)
    }

    /// Keyboard binds resolved to keycodes for the current keymap.
    fn resolve_keys(&self) -> Vec<KeyBind> {
        let mut keys = Vec::new();
        let map = self.keymap();
        for (index, bind) in self.cfg.binds.iter().enumerate() {
            if button_for(&bind.key).is_some() {
                continue;
            }
            let Some(keysym) = keysym_for(&bind.key) else { continue };
            let Some(keycode) = KeyMap::lookup(map.as_ref(), keysym) else { continue };
            keys.push(KeyBind { keycode, mods: bind.mods, index });
        }
        keys
    }

    /// After a MappingNotify: regrab only if a bound key moved. Tools like
    /// xdotool remap scratch keycodes around every synthetic key, and an
    /// ungrab/regrab cycle each time would let chords slip past the grabs.
    fn keymap_changed(&mut self) {
        let numlock = self.numlock;
        self.detect_numlock();
        let keys = self.resolve_keys();
        let same = numlock == self.numlock
            && keys.len() == self.keys.len()
            && keys.iter().zip(&self.keys).all(|(a, b)| a.keycode == b.keycode && a.mods == b.mods && a.index == b.index);
        if !same {
            self.grab_bindings();
        }
    }

    fn grab_bindings(&mut self) {
        let _ = self.conn.ungrab_key(Grab::ANY, self.root, ModMask::ANY);
        let _ = self.conn.ungrab_button(ButtonIndex::ANY, self.root, ModMask::ANY);
        self.keys.clear();
        let variants = self.lock_variants();
        let binds = self.cfg.binds.clone();
        let map = self.keymap();
        for (index, bind) in binds.iter().enumerate() {
            if let Some(button) = button_for(&bind.key) {
                for extra in &variants {
                    let _ = self.conn.grab_button(
                        false,
                        self.root,
                        EventMask::BUTTON_PRESS,
                        GrabMode::ASYNC,
                        GrabMode::ASYNC,
                        x11rb::NONE,
                        x11rb::NONE,
                        ButtonIndex::from(button),
                        ModMask::from(bind.mods | extra),
                    );
                }
                continue;
            }
            let Some(keysym) = keysym_for(&bind.key) else {
                eprintln!("ekkisuwm: unknown key {:?} in bind", bind.key);
                continue;
            };
            let Some(keycode) = KeyMap::lookup(map.as_ref(), keysym) else { continue };
            for extra in &variants {
                let _ = self.conn.grab_key(true, self.root, ModMask::from(bind.mods | extra), keycode, GrabMode::ASYNC, GrabMode::ASYNC);
            }
            self.keys.push(KeyBind { keycode, mods: bind.mods, index });
        }
        for bind in self.cfg.mouse_binds.clone() {
            let Some(button) = button_for(&bind.key) else { continue };
            for extra in &variants {
                let _ = self.conn.grab_button(
                    false,
                    self.root,
                    EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                    x11rb::NONE,
                    x11rb::NONE,
                    ButtonIndex::from(button),
                    ModMask::from(bind.mods | extra),
                );
            }
        }
        let _ = self.conn.flush();
        if self.verbose {
            eprintln!("ekkisuwm: {} key bindings, {} mouse bindings", self.keys.len(), self.cfg.mouse_binds.len());
        }
    }

    /// Unfocused clients get a synchronous click grab (click to focus/raise,
    /// then the click is replayed to the app). Focused clients get none, so a
    /// game's clicks are never frozen waiting for the WM.
    fn set_click_grab(&self, window: Window, focused: bool) {
        let _ = self.conn.ungrab_button(ButtonIndex::ANY, window, ModMask::ANY);
        if !focused {
            let _ = self.conn.grab_button(
                false,
                window,
                EventMask::BUTTON_PRESS,
                GrabMode::SYNC,
                GrabMode::ASYNC,
                x11rb::NONE,
                x11rb::NONE,
                ButtonIndex::ANY,
                ModMask::ANY,
            );
        }
    }

    // -- config -------------------------------------------------------------

    /// Without inotify, look at the files' mtimes once a second.
    fn maybe_reload_config(&mut self) {
        if self.cfg_watch >= 0 || self.cfg_checked.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.cfg_checked = Instant::now();
        self.reload_if_changed();
    }

    fn reload_if_changed(&mut self) {
        let stamp = cfg_stamp(&self.cfg_path, &self.cfg.sources);
        if stamp != self.cfg_mtime {
            self.reload_config();
            // Sources may have changed: stamp and watch the new set.
            self.cfg_mtime = cfg_stamp(&self.cfg_path, &self.cfg.sources);
            self.watch_config();
        }
    }

    /// Watch the directories that hold the config files. Directories, not
    /// files, because editors save by writing a new file and renaming it.
    fn watch_config(&mut self) {
        if self.cfg_watch >= 0 {
            unsafe { libc::close(self.cfg_watch) };
            self.cfg_watch = -1;
        }
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return;
        }
        let mut dirs: Vec<PathBuf> = Vec::new();
        for file in cfg_files(&self.cfg_path, &self.cfg.sources) {
            if let Some(dir) = file.parent() {
                let dir = if dir.as_os_str().is_empty() { PathBuf::from(".") } else { dir.to_path_buf() };
                if !dirs.contains(&dir) {
                    dirs.push(dir);
                }
            }
        }
        let mask = libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_CREATE | libc::IN_DELETE | libc::IN_ATTRIB;
        let mut watched = 0;
        for dir in &dirs {
            let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()) else { continue };
            if unsafe { libc::inotify_add_watch(fd, c.as_ptr(), mask) } >= 0 {
                watched += 1;
            }
        }
        if watched == 0 {
            unsafe { libc::close(fd) };
            return;
        }
        self.cfg_watch = fd;
    }

    fn config_event(&mut self) {
        let mut buf = [0u8; 4096];
        while unsafe { libc::read(self.cfg_watch, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) } > 0 {}
        self.reload_if_changed();
    }

    fn reload_config(&mut self) {
        let cfg = Config::load(self.cfg_path.as_deref());
        for error in &cfg.errors {
            eprintln!("ekkisuwm: config: {error}");
        }
        eprintln!("ekkisuwm: config reloaded ({} binds)", cfg.binds.len());
        self.cfg = cfg;
        self.apply_config();
    }

    /// Make the running state follow `self.cfg`.
    fn apply_config(&mut self) {
        self.look = Look::from(&self.cfg);
        self.grab_bindings();
        self.apply_comp_settings();
        self.relayout_all(true);
        self.redraw = true;
    }

    fn spawn(&self, command: &str) {
        let _ = std::process::Command::new("sh").arg("-c").arg(command).spawn();
    }

    // -- properties ---------------------------------------------------------

    fn prop_u32(&self, window: Window, property: Atom) -> Vec<u32> {
        self.conn
            .get_property(false, window, property, AtomEnum::ANY, 0, 1024)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .and_then(|reply| reply.value32().map(|values| values.collect()))
            .unwrap_or_default()
    }

    fn prop_bytes(&self, window: Window, property: Atom) -> Vec<u8> {
        self.conn
            .get_property(false, window, property, AtomEnum::ANY, 0, 4096)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .map(|reply| reply.value)
            .unwrap_or_default()
    }

    fn prop_string(&self, window: Window, property: Atom) -> Option<String> {
        let bytes = self.prop_bytes(window, property);
        if bytes.is_empty() {
            return None;
        }
        let trimmed: Vec<u8> = bytes.into_iter().take_while(|byte| *byte != 0).collect();
        Some(String::from_utf8_lossy(&trimmed).to_string())
    }

    /// WM_CLASS is `instance\0class\0`.
    fn class_of(&self, window: Window) -> (String, String) {
        let raw = self.prop_bytes(window, u32::from(AtomEnum::WM_CLASS));
        let mut parts = raw.split(|byte| *byte == 0);
        let instance = String::from_utf8_lossy(parts.next().unwrap_or(&[])).to_string();
        let class = String::from_utf8_lossy(parts.next().unwrap_or(&[])).to_string();
        (class, instance)
    }

    fn title_of(&self, window: Window) -> String {
        self.prop_string(window, self.atoms._NET_WM_NAME)
            .or_else(|| self.prop_string(window, AtomEnum::WM_NAME.into()))
            .unwrap_or_default()
    }

    fn window_types(&self, window: Window) -> Vec<u32> {
        self.prop_u32(window, self.atoms._NET_WM_WINDOW_TYPE)
    }

    fn is_dock(&self, window: Window) -> bool {
        if self.window_types(window).contains(&self.atoms._NET_WM_WINDOW_TYPE_DOCK) {
            return true;
        }
        // The bar maps first and sets its type afterwards.
        let (class, _) = self.class_of(window);
        matches!(class.to_ascii_lowercase().as_str(), "ekkisubar" | "ekkisudock" | "ekkisuland-bar")
    }

    fn is_desktop(&self, window: Window) -> bool {
        self.window_types(window).contains(&self.atoms._NET_WM_WINDOW_TYPE_DESKTOP)
    }

    fn is_fullscreen_prop(&self, window: Window) -> bool {
        self.prop_u32(window, self.atoms._NET_WM_STATE).contains(&self.atoms._NET_WM_STATE_FULLSCREEN)
    }

    /// (input hint, supports WM_TAKE_FOCUS, urgent)
    fn focus_model(&self, window: Window) -> (bool, bool, bool) {
        let hints = self.prop_u32(window, self.atoms.WM_HINTS);
        let flags = hints.first().copied().unwrap_or(0);
        let input = if flags & 1 != 0 { hints.get(1).copied().unwrap_or(1) != 0 } else { true };
        let urgent = flags & 256 != 0;
        let take = self.prop_u32(window, self.atoms.WM_PROTOCOLS).contains(&self.atoms.WM_TAKE_FOCUS);
        (input, take, urgent)
    }

    /// min == max size hints: a fixed-size window (dialog, launcher, splash).
    fn fixed_size(&self, window: Window) -> bool {
        let h = self.prop_u32(window, self.atoms.WM_NORMAL_HINTS);
        if h.len() < 9 {
            return false;
        }
        let flags = h[0];
        flags & 16 != 0 && flags & 32 != 0 && h[5] > 0 && h[5] == h[7] && h[6] == h[8]
    }

    fn absolute_geometry(&self, window: Window) -> Rect {
        let Some(g) = self.conn.get_geometry(window).ok().and_then(|c| c.reply().ok()) else { return Rect::default() };
        let (x, y) = self
            .conn
            .translate_coordinates(window, self.root, 0, 0)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| (r.dst_x as i32, r.dst_y as i32))
            .unwrap_or((g.x as i32, g.y as i32));
        Rect { x, y, w: g.width as i32, h: g.height as i32 }
    }

    fn frame_extents(&self, window: Window) -> Frame {
        let v = self.prop_u32(window, self.atoms._GTK_FRAME_EXTENTS);
        if v.len() < 4 {
            return Frame::default();
        }
        // Clamp: a broken client must not push a window off its tile.
        let c = |x: u32| (x as i32).clamp(0, 200);
        Frame { left: c(v[0]), right: c(v[1]), top: c(v[2]), bottom: c(v[3]) }
    }

    fn set_cardinal(&self, window: Window, property: Atom, values: &[u32]) {
        let _ = self.conn.change_property32(PropMode::REPLACE, window, property, AtomEnum::CARDINAL, values);
    }

    fn write_net_state(&self, index: usize) {
        let c = &self.clients[index];
        let mut atoms = Vec::new();
        if c.fullscreen {
            atoms.push(self.atoms._NET_WM_STATE_FULLSCREEN);
        }
        if c.hidden_state {
            atoms.push(self.atoms._NET_WM_STATE_HIDDEN);
        }
        if c.urgent {
            atoms.push(self.atoms._NET_WM_STATE_DEMANDS_ATTENTION);
        }
        if c.maximized {
            atoms.push(self.atoms._NET_WM_STATE_MAXIMIZED_VERT);
            atoms.push(self.atoms._NET_WM_STATE_MAXIMIZED_HORZ);
        }
        if c.above {
            atoms.push(self.atoms._NET_WM_STATE_ABOVE);
        }
        if c.modal {
            atoms.push(self.atoms._NET_WM_STATE_MODAL);
        }
        let _ = self.conn.change_property32(PropMode::REPLACE, c.win, self.atoms._NET_WM_STATE, AtomEnum::ATOM, &atoms);
    }

    // -- manage -------------------------------------------------------------

    fn scan_existing(&mut self) -> AnyResult {
        let tree = self.conn.query_tree(self.root)?.reply()?;
        for window in tree.children {
            let Some(attributes) = self.conn.get_window_attributes(window).ok().and_then(|c| c.reply().ok()) else { continue };
            if attributes.override_redirect || attributes.map_state != MapState::VIEWABLE {
                continue;
            }
            if self.is_dock(window) {
                self.adopt_dock(window);
                continue;
            }
            if self.is_desktop(window) {
                continue;
            }
            let _ = self.adopt(window, false);
        }
        Ok(())
    }

    fn adopt_dock(&mut self, window: Window) {
        // Always map: the bar maps, sets its type and struts, unmaps itself
        // and remaps.
        let _ = self.conn.map_window(window);
        if self.docks.contains(&window) {
            // A remap after the unmap/set-props/map dance: its struts are
            // back. MapNotify refreshes them too, once the map has happened.
            self.refresh_struts();
            self.relayout_all(true);
            self.dirty = true;
            return;
        }
        self.docks.push(window);
        let _ = self.conn.change_window_attributes(
            window,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY),
        );
        self.refresh_struts();
        self.dirty = true;
    }

    fn special_id(&mut self, name: &str) -> u32 {
        let name = if name.is_empty() { "special" } else { name };
        if let Some(index) = self.special_names.iter().position(|n| n == name) {
            return SPECIAL_BASE + index as u32;
        }
        self.special_names.push(name.to_string());
        SPECIAL_BASE + self.special_names.len() as u32 - 1
    }

    fn adopt(&mut self, window: Window, focus: bool) -> AnyResult {
        if self.clients.iter().any(|client| client.win == window) {
            return Ok(());
        }
        let attributes = self.conn.get_window_attributes(window)?.reply()?;
        if attributes.override_redirect {
            return Ok(());
        }
        let geometry = self.absolute_geometry(window);
        let transient = self.prop_u32(window, self.atoms.WM_TRANSIENT_FOR).first().copied().filter(|p| *p != 0);
        let types = self.window_types(window);
        let a = &self.atoms;
        let dialog = types.iter().any(|kind| {
            [a._NET_WM_WINDOW_TYPE_DIALOG, a._NET_WM_WINDOW_TYPE_UTILITY, a._NET_WM_WINDOW_TYPE_NOTIFICATION, a._NET_WM_WINDOW_TYPE_TOOLBAR, a._NET_WM_WINDOW_TYPE_SPLASH]
                .contains(kind)
        });
        let (class, instance) = self.class_of(window);
        let title = self.title_of(window);
        let mut fullscreen = self.is_fullscreen_prop(window);
        let mut floating = transient.is_some() || dialog || self.fixed_size(window);
        let (input_hint, take_focus, urgent) = self.focus_model(window);
        let bypass = self.prop_u32(window, self.atoms._NET_WM_BYPASS_COMPOSITOR).first().copied().unwrap_or(0);
        let csd = self.frame_extents(window);
        let states = self.prop_u32(window, self.atoms._NET_WM_STATE);
        let above = states.contains(&self.atoms._NET_WM_STATE_ABOVE);
        let modal = states.contains(&self.atoms._NET_WM_STATE_MODAL);
        let start_maximized = states.contains(&self.atoms._NET_WM_STATE_MAXIMIZED_VERT)
            && states.contains(&self.atoms._NET_WM_STATE_MAXIMIZED_HORZ);

        // A window that maps exactly over an output (borderless "fake
        // fullscreen", common with Wine/Proton and SDL) is fullscreen.
        if !fullscreen && self.outputs.contains(&geometry) {
            fullscreen = true;
        }

        // Window rules.
        let mut fx = RuleFx::default();
        let mut ws_rule: Option<u32> = None;
        let mut size_rule: Option<(i32, i32)> = None;
        let mut move_rule: Option<(i32, i32)> = None;
        let mut center = false;
        for effect in self.cfg.rules_for(&class, &title, floating) {
            let words: Vec<&str> = effect.split_whitespace().collect();
            match words.first().copied().unwrap_or("") {
                "float" | "floating" => floating = true,
                "tile" | "tiled" => floating = false,
                "fullscreen" => fullscreen = true,
                "workspace" => {
                    let arg = words.get(1).copied().unwrap_or("");
                    ws_rule = if let Some(name) = arg.strip_prefix("special:") {
                        Some(self.special_id(name))
                    } else if arg == "special" {
                        Some(self.special_id("special"))
                    } else {
                        arg.parse().ok()
                    };
                }
                "opacity" => {
                    let active = words.get(1).and_then(|v| v.parse().ok()).unwrap_or(1.0);
                    let inactive = words.get(2).and_then(|v| v.parse().ok()).unwrap_or(active);
                    fx.opacity = Some((active, inactive));
                }
                "noborder" => fx.no_border = true,
                "noshadow" => fx.no_shadow = true,
                "noblur" => fx.no_blur = true,
                "norounding" => fx.rounding = Some(0.0),
                "rounding" => fx.rounding = words.get(1).and_then(|v| v.parse().ok()),
                "noanim" => fx.no_anim = true,
                "immediate" => {
                    fx.game = true;
                    fx.no_blur = true;
                }
                "center" => center = true,
                "size" => {
                    size_rule = match (words.get(1).and_then(|v| v.parse().ok()), words.get(2).and_then(|v| v.parse().ok())) {
                        (Some(w), Some(h)) => Some((w, h)),
                        _ => None,
                    }
                }
                "move" => {
                    move_rule = match (words.get(1).and_then(|v| v.parse().ok()), words.get(2).and_then(|v| v.parse().ok())) {
                        (Some(x), Some(y)) => Some((x, y)),
                        _ => None,
                    }
                }
                _ => {}
            }
        }

        let ws = ws_rule
            .or_else(|| {
                // Dialogs follow their parent's workspace.
                transient.and_then(|parent| self.clients.iter().find(|c| c.win == parent).map(|c| c.ws))
            })
            .unwrap_or(if self.look.new_ws > 0 { self.look.new_ws } else { self.ws });

        let _ = self.conn.change_window_attributes(
            window,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::ENTER_WINDOW | EventMask::PROPERTY_CHANGE | EventMask::FOCUS_CHANGE),
        );
        let _ = self.conn.change_property32(PropMode::REPLACE, window, self.atoms.WM_STATE, self.atoms.WM_STATE, &[1, 0]);
        self.set_cardinal(window, self.atoms._NET_FRAME_EXTENTS, &[0, 0, 0, 0]);
        let _ = self.conn.change_save_set(SetMode::INSERT, window);

        let id = self.next_id;
        self.next_id += 1;
        let mut placed = geometry;
        if let Some((w, h)) = size_rule {
            placed.w = w;
            placed.h = h;
        }
        if floating {
            placed = match transient.and_then(|p| self.clients.iter().find(|c| c.win == p)) {
                // Dialogs open centred on their parent, like every other WM.
                Some(parent) => {
                    let pr = parent.visible();
                    let w = placed.w.max(120);
                    let h = placed.h.max(60);
                    Rect { x: pr.x + (pr.w - w) / 2, y: pr.y + (pr.h - h) / 2, w, h }
                }
                None => self.center_floating(placed, ws),
            };
            // `center` wins over `move`; floats are centred by default.
            if let Some((x, y)) = move_rule.filter(|_| !center) {
                placed.x = x;
                placed.y = y;
            }
        }
        let now = Instant::now();
        self.clients.push(Client {
            id,
            win: window,
            ws,
            floating,
            fullscreen: false,
            maximized: false,
            urgent,
            title,
            class,
            instance,
            transient,
            layout: placed,
            geom: Rect { x: i32::MIN, y: i32::MIN, w: 0, h: 0 },
            float_geom: if floating { Some(placed) } else { None },
            hidden_state: false,
            vis: AnimRect::fixed(placed.x as f32, placed.y as f32, placed.w as f32, placed.h as f32),
            alpha: Anim::fixed(1.0),
            scale: Anim::fixed(1.0),
            border_t: Anim::fixed(0.0),
            dim: Anim::fixed(0.0),
            pending_open: None,
            fx,
            bypass,
            input_hint,
            take_focus,
            csd,
            edges: None,
            minimized: false,
            expected_unmaps: 0,
            above,
            modal,
        });
        let index = self.clients.len() - 1;
        self.ws_max = self.ws_max.max(if ws < SPECIAL_BASE { ws } else { 1 });
        self.set_cardinal(window, self.atoms._NET_WM_DESKTOP, &[ws.saturating_sub(1)]);

        // Existing tiles make room before the new one is mapped.
        self.relayout(ws, true);
        let index = self.clients.iter().position(|c| c.id == id).unwrap_or(index);
        // Appear at the final rect: the motion is popin + fade, not a slide.
        let rect = self.clients[index].layout;
        self.clients[index].vis.snap(rect.f());
        self.apply_real(index);
        let shown = self.shown(index);
        if shown && !self.effective_reduced() && !self.clients[index].fx.no_anim && self.comp.is_some() {
            self.clients[index].alpha.snap(0.0);
            self.clients[index].pending_open = Some(now);
        }
        let _ = self.conn.map_window(window);
        self.set_click_grab(window, false);
        if fullscreen {
            self.set_fullscreen(index, true);
        } else if start_maximized {
            self.clients[index].maximized = true;
            self.relayout(ws, false);
        }
        self.write_net_state(index);
        self.restack();
        if focus && shown {
            self.focus_id(id);
        }
        self.dirty = true;
        self.redraw = true;
        if self.verbose {
            eprintln!("manage 0x{window:x} id={id} ws={ws} floating={floating} class={}", self.clients[index].class);
        }
        Ok(())
    }

    fn center_floating(&self, geometry: Rect, ws: u32) -> Rect {
        let work = self.work_area_at(self.ws_output(ws));
        let w = geometry.w.max(200).min(work.w);
        let h = geometry.h.max(120).min(work.h);
        Rect { x: work.x + (work.w - w) / 2, y: work.y + (work.h - h) / 2, w, h }
    }

    /// Stop managing a window; it fades out if it was on screen.
    fn remove_client(&mut self, window: Window, animate: bool) {
        let Some(index) = self.clients.iter().position(|client| client.win == window) else { return };
        if animate && self.shown(index) {
            self.add_ghost(index);
        }
        let client = self.clients.remove(index);
        if let Some(tree) = self.trees.get_mut(&client.ws) {
            tree.remove(client.id);
        }
        if self.focus == Some(client.id) {
            self.focus = None;
        }
        if self.drag.map(|d| d.id) == Some(client.id) {
            self.drag = None;
            let _ = self.conn.ungrab_pointer(CURRENT_TIME);
        }
        let _ = self.conn.change_property32(PropMode::REPLACE, window, self.atoms.WM_STATE, self.atoms.WM_STATE, &[0, 0]);
        self.relayout(client.ws, true);
        if self.focus.is_none() {
            // Hyprland: focus falls to the window under the cursor, else last.
            self.focus_workspace(self.ws);
        }
        self.restack();
        self.dirty = true;
        self.redraw = true;
        if self.verbose {
            eprintln!("unmanage 0x{window:x}");
        }
    }

    fn add_ghost(&mut self, index: usize) {
        let now = Instant::now();
        let out_spec = self.spec(|a| &a.windows_out);
        let fade = self.spec(|a| &a.fade_out);
        let c = &self.clients[index];
        if c.fx.no_anim || !out_spec.enabled && !fade.enabled {
            return;
        }
        let item = self.item_for(index, now);
        let mut alpha = Anim::fixed(item.alpha);
        alpha.animate_from(item.alpha, 0.0, &fade, now);
        let mut scale = Anim::fixed(1.0);
        if let Some(s) = out_spec.popin_scale() {
            scale.animate_from(1.0, s, &out_spec, now);
        }
        let v = c.vis.value(now);
        self.ghosts.push(Ghost {
            win: c.win,
            ws: c.ws,
            rect: v,
            alpha,
            scale,
            radius: item.radius,
            border: item.border,
            colors: (item.border_a, item.border_b, item.border_angle),
            shadow: item.shadow_range > 0.0,
        });
    }

    // -- outputs, struts ----------------------------------------------------

    fn ws_output(&self, ws: u32) -> usize {
        if ws >= SPECIAL_BASE {
            return ws_output_index(self.outputs.len(), self.ws);
        }
        ws_output_index(self.outputs.len(), ws)
    }

    /// The workspace an output shows (the slide's destination).
    fn visible_on(&self, out: usize) -> u32 {
        self.slides[out].to
    }

    fn is_special(ws: u32) -> bool {
        ws >= SPECIAL_BASE
    }

    /// Is this client's workspace on screen (or arriving)?
    fn shown(&self, index: usize) -> bool {
        if self.clients[index].minimized {
            return false;
        }
        let ws = self.clients[index].ws;
        if Self::is_special(ws) {
            return self.special == Some(ws);
        }
        self.visible_on(self.ws_output(ws)) == ws
    }

    fn refresh_struts(&mut self) {
        let mut spans = Vec::new();
        for dock in self.docks.clone() {
            let viewable = self
                .conn
                .get_window_attributes(dock)
                .ok()
                .and_then(|c| c.reply().ok())
                .map(|a| a.map_state == MapState::VIEWABLE)
                .unwrap_or(false);
            if !viewable {
                continue;
            }
            let partial = self.prop_u32(dock, self.atoms._NET_WM_STRUT_PARTIAL);
            let plain = if partial.len() >= 4 { partial.clone() } else { self.prop_u32(dock, self.atoms._NET_WM_STRUT) };
            if plain.len() < 4 {
                continue;
            }
            let span = |i: usize, default: (i32, i32)| -> (i32, i32) {
                if partial.len() >= 12 {
                    (partial[i] as i32, partial[i + 1] as i32 + 1)
                } else {
                    default
                }
            };
            let full_w = (0, self.screen_w);
            let full_h = (0, self.screen_h);
            for (side, size, (start, end)) in [
                (Side::Left, plain[0], span(4, full_h)),
                (Side::Right, plain[1], span(6, full_h)),
                (Side::Top, plain[2], span(8, full_w)),
                (Side::Bottom, plain[3], span(10, full_w)),
            ] {
                if size > 0 {
                    let limit = if matches!(side, Side::Top | Side::Bottom) { self.screen_h / 2 } else { self.screen_w / 2 };
                    spans.push((side, (size as i32).min(limit), start, end));
                }
            }
        }
        self.struts = spans;
    }

    /// Output rectangle minus the struts of docks that overlap it.
    fn work_area_at(&self, out: usize) -> Rect {
        let r = self.outputs[out];
        let (mut top, mut bottom, mut left, mut right) = (0, 0, 0, 0);
        for (side, size, start, end) in &self.struts {
            match side {
                Side::Top if r.x < *end && r.right() > *start => top = top.max(*size - r.y),
                Side::Bottom if r.x < *end && r.right() > *start => bottom = bottom.max(*size - (self.screen_h - r.bottom())),
                Side::Left if r.y < *end && r.bottom() > *start => left = left.max(*size - r.x),
                Side::Right if r.y < *end && r.bottom() > *start => right = right.max(*size - (self.screen_w - r.right())),
                _ => {}
            }
        }
        let (top, bottom, left, right) = (top.max(0), bottom.max(0), left.max(0), right.max(0));
        Rect { x: r.x + left, y: r.y + top, w: (r.w - left - right).max(1), h: (r.h - top - bottom).max(1) }
    }

    fn desktop_work_area(&self) -> Rect {
        let mut areas = (0..self.outputs.len()).map(|out| self.work_area_at(out));
        let Some(first) = areas.next() else { return Rect { x: 0, y: 0, w: self.screen_w, h: self.screen_h } };
        areas.fold(first, |acc, r| {
            let x = acc.x.min(r.x);
            let y = acc.y.min(r.y);
            Rect { x, y, w: acc.right().max(r.right()) - x, h: acc.bottom().max(r.bottom()) - y }
        })
    }

    fn redetect_outputs(&mut self) {
        let outputs = detect_outputs(&self.conn, self.screen_w, self.screen_h);
        if outputs == self.outputs {
            return;
        }
        eprintln!("ekkisuwm: outputs changed: {outputs:?}");
        let now = Instant::now();
        let old = self.slides.clone();
        self.outputs = outputs;
        self.slides = (0..self.outputs.len())
            .map(|i| old.get(i).copied().unwrap_or_else(|| idle_slide((i + 1) as u32, now)))
            .collect();
        for slide in self.slides.iter_mut() {
            slide.t.snap(1.0);
            slide.from = slide.to;
        }
        self.refresh_struts();
        self.relayout_all(false);
    }

    // -- layout -------------------------------------------------------------

    fn relayout_all(&mut self, animate: bool) {
        let mut wss: Vec<u32> = self.clients.iter().map(|c| c.ws).collect();
        wss.sort_unstable();
        wss.dedup();
        for ws in wss {
            self.relayout(ws, animate);
        }
    }

    /// Tile rectangles for a workspace, including gaps (before border inset).
    fn tiles(&mut self, ws: u32) -> Vec<(u32, Rect)> {
        let out = self.ws_output(ws);
        let area = self.work_area_at(out).inset(self.look.gaps_out);
        let ids: Vec<u32> = self
            .clients
            .iter()
            .filter(|c| c.ws == ws && !c.floating && !c.fullscreen && !c.maximized && !c.minimized)
            .map(|c| c.id)
            .collect();
        let gap = self.look.gaps_in * 2;
        if self.look.master {
            return layout::master(&ids, area, gap, self.look.mfact);
        }
        let focus = self.focus;
        let preserve = self.look.preserve_split;
        let tree = self.trees.entry(ws).or_default();
        for stale in tree.ids() {
            if !ids.contains(&stale) {
                tree.remove(stale);
            }
        }
        for id in &ids {
            if !tree.contains(*id) {
                let rects = tree.layout(area, gap);
                let target = focus.filter(|f| tree.contains(*f));
                tree.insert(*id, target, &rects, preserve);
            }
        }
        tree.layout(area, gap)
    }

    /// Recompute where every client of `ws` belongs, then move the real
    /// windows once and animate their visual rectangles.
    fn relayout(&mut self, ws: u32, animate: bool) {
        let tiles = self.tiles(ws);
        let border = self.look.border;
        let out = self.ws_output(ws);
        let full = self.outputs[out];
        let maxed = self.work_area_at(out).inset(self.look.gaps_out);
        let now = Instant::now();
        let spec = self.spec(|a| &a.windows_move);
        let dragging = self.drag.map(|d| d.id);
        let indices: Vec<usize> = (0..self.clients.len()).filter(|i| self.clients[*i].ws == ws).collect();
        for index in indices {
            let c = &mut self.clients[index];
            let target = if c.fullscreen {
                full
            } else if c.maximized {
                if c.csd.is_empty() { maxed.inset(border) } else { c.csd.grow(maxed) }
            } else if c.floating {
                c.float_geom.unwrap_or(c.layout)
            } else if let Some((_, tile)) = tiles.iter().find(|(id, _)| *id == c.id) {
                if !c.csd.is_empty() {
                    // The visible part of a CSD window fills the tile; its
                    // shadow margin hangs over the gap.
                    c.csd.grow(*tile)
                } else {
                    let b = if c.fx.no_border { 0 } else { border };
                    tile.inset(b)
                }
            } else {
                c.layout
            };
            c.layout = target;
            let tiled = !c.floating && !c.fullscreen;
            if c.edges != Some(tiled as u32) {
                c.edges = Some(tiled as u32);
                // GTK drops its shadow and rounded corners on tiled edges
                // (bits: top/right/bottom/left tiled = 1, 4, 16, 64).
                let bits: u32 = if tiled { 1 | 4 | 16 | 64 } else { 0 };
                let window = c.win;
                let _ = self.conn.change_property32(PropMode::REPLACE, window, self.atoms._GTK_EDGE_CONSTRAINTS, AtomEnum::CARDINAL, &[bits]);
            }
            let c = &mut self.clients[index];
            if dragging == Some(c.id) || !animate || c.pending_open.is_some() {
                c.vis.snap(target.f());
            } else {
                c.vis.set(target.f(), &spec, now);
            }
            self.apply_real(index);
        }
        self.redraw = true;
    }

    /// Put the real window where input should find it: its layout rect when
    /// its workspace is shown, parked off screen (still mapped) otherwise.
    fn apply_real(&mut self, index: usize) {
        let shown = self.shown(index);
        let c = &self.clients[index];
        // A parked window keeps its size: X clips it to the root, so it could
        // not repaint a resized (blank) pixmap until it is shown again. The
        // new size is applied when its workspace comes back.
        let target = if shown {
            c.layout
        } else if c.geom.w > 0 {
            Rect { x: HIDE_X, y: c.layout.y, w: c.geom.w, h: c.geom.h }
        } else {
            Rect { x: HIDE_X, y: c.layout.y, w: c.layout.w, h: c.layout.h }
        };
        let window = c.win;
        if c.geom != target {
            let size_changed = c.geom.w != target.w || c.geom.h != target.h;
            let mut aux = ConfigureWindowAux::new().x(target.x).y(target.y);
            if size_changed {
                aux = aux.width(target.w.max(1) as u32).height(target.h.max(1) as u32).border_width(0);
            }
            let _ = self.conn.configure_window(window, &aux);
            if !size_changed {
                self.send_configure_notify(window, target);
            }
            self.clients[index].geom = target;
        }
        if self.clients[index].hidden_state == shown {
            self.clients[index].hidden_state = !shown;
            self.write_net_state(index);
        }
    }

    /// ICCCM 4.1.5: a moved (not resized) client is told its new position.
    fn send_configure_notify(&self, window: Window, r: Rect) {
        let event = ConfigureNotifyEvent {
            response_type: CONFIGURE_NOTIFY_EVENT,
            sequence: 0,
            event: window,
            window,
            above_sibling: x11rb::NONE,
            x: r.x as i16,
            y: r.y as i16,
            width: r.w as u16,
            height: r.h as u16,
            border_width: 0,
            override_redirect: false,
        };
        let _ = self.conn.send_event(false, window, EventMask::STRUCTURE_NOTIFY, event);
    }

    /// X stacking: tiled < floating < docks < fullscreen < special.
    fn restack(&mut self) {
        let mut order: Vec<Window> = Vec::new();
        let shown: Vec<bool> = (0..self.clients.len()).map(|i| self.shown(i)).collect();
        let focus = self.focus;
        let mut floats: Vec<&Client> = self
            .clients
            .iter()
            .enumerate()
            .filter(|(i, c)| shown[*i] && c.floating && !c.fullscreen && !Self::is_special(c.ws))
            .map(|(_, c)| c)
            .collect();
        // Bottom to top: plain floats, dialogs (above their parents), the
        // focused float, then `_NET_WM_STATE_ABOVE` windows.
        floats.sort_by_key(|c| (c.above, c.transient.is_some() || c.modal, Some(c.id) == focus));
        order.extend(floats.iter().map(|c| c.win));
        order.extend(self.docks.iter().copied());
        order.extend(
            self.clients.iter().enumerate().filter(|(i, c)| shown[*i] && c.fullscreen && !Self::is_special(c.ws)).map(|(_, c)| c.win),
        );
        order.extend(self.clients.iter().enumerate().filter(|(i, c)| shown[*i] && Self::is_special(c.ws)).map(|(_, c)| c.win));
        for window in &order {
            let _ = self.conn.configure_window(*window, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
        }
        let stacking: Vec<u32> = self.clients.iter().map(|c| c.win).collect();
        let _ = self.conn.change_property32(PropMode::REPLACE, self.root, self.atoms._NET_CLIENT_LIST_STACKING, AtomEnum::WINDOW, &stacking);
        self.redraw = true;
    }

    // -- animation ----------------------------------------------------------

    fn animating(&self, now: Instant) -> bool {
        self.slides.iter().any(|s| s.t.active(now))
            || self.special_anim.active(now)
            || !self.ghosts.is_empty()
            || self.clients.iter().any(|c| {
                c.pending_open.is_some()
                    || c.vis.active(now)
                    || c.alpha.active(now)
                    || c.scale.active(now)
                    || c.border_t.active(now)
                    || c.dim.active(now)
            })
    }

    /// Per-iteration housekeeping: start open animations once a window has
    /// content, retire ghosts, and log finished slides.
    fn tick(&mut self, now: Instant) {
        let fade_in = self.spec(|a| &a.fade_in);
        let win_in = self.spec(|a| &a.windows_in);
        for index in 0..self.clients.len() {
            let Some(since) = self.clients[index].pending_open else { continue };
            let ready = self.comp.as_ref().map(|c| c.ready(self.clients[index].win)).unwrap_or(true);
            if ready || now.duration_since(since) > OPEN_WAIT {
                let c = &mut self.clients[index];
                c.pending_open = None;
                c.alpha.animate_from(0.0, 1.0, &fade_in, now);
                if let Some(s) = win_in.popin_scale() {
                    c.scale.animate_from(s, 1.0, &win_in, now);
                } else if win_in.style_word() == "slide" {
                    // Slide in from below.
                    let r = c.layout.f();
                    c.vis.y.animate_from(r.1 + r.3 * 0.3, r.1, &win_in, now);
                }
                self.redraw = true;
            }
        }
        let before = self.ghosts.len();
        self.ghosts.retain(|g| g.alpha.active(now) || g.scale.active(now));
        if self.ghosts.len() != before {
            self.redraw = true;
        }
        for out in 0..self.slides.len() {
            let slide = &mut self.slides[out];
            if !slide.logged && !slide.t.active(now) {
                slide.logged = true;
                let elapsed = now.duration_since(slide.started).as_secs_f32() * 1000.0;
                eprintln!(
                    "motion slide {}->{} output={} frames={} elapsed_ms={:.0} reduced={}",
                    slide.from,
                    slide.to,
                    out,
                    slide.frames,
                    if self.reduced { 0.0 } else { elapsed },
                    self.reduced
                );
                slide.from = slide.to;
                self.redraw = true;
            }
        }
        if self.special.is_none() && !self.special_anim.active(now) && self.special_anim.target() == 0.0 {
            self.special_last = None;
        }
    }

    /// Workspace transition offset and opacity for `ws` on its output, or
    /// None when it is not on screen at all.
    fn ws_visual(&self, ws: u32, now: Instant) -> Option<(f32, f32, f32)> {
        if Self::is_special(ws) {
            let a = self.special_anim.value(now);
            let showing = self.special == Some(ws) || (self.special.is_none() && self.special_last == Some(ws));
            if !showing || a <= 0.001 {
                return None;
            }
            let out = self.outputs[self.ws_output(ws)];
            let style = self.look.anims.special.style_word();
            return Some(match style {
                "fade" => (0.0, 0.0, a),
                "slide" => ((1.0 - a) * out.w as f32, 0.0, 1.0),
                _ => (0.0, -(1.0 - a) * out.h as f32, 1.0),
            });
        }
        let out = self.ws_output(ws);
        let s = &self.slides[out];
        if ws != s.from && ws != s.to {
            return None;
        }
        let t = s.t.value(now);
        if s.from == s.to || !s.t.active(now) {
            return (ws == s.to).then_some((0.0, 0.0, 1.0));
        }
        let rect = self.outputs[out];
        let dir = if s.to > s.from { 1.0 } else { -1.0 };
        let style = self.look.anims.workspaces.style.clone();
        let mut words = style.split_whitespace();
        let kind = words.next().unwrap_or("slide");
        let pct = words.next().and_then(|p| p.trim_end_matches('%').parse::<f32>().ok()).map(|p| p / 100.0);
        let vertical = kind.ends_with("vert");
        let span = if vertical { rect.h as f32 } else { rect.w as f32 };
        let incoming = ws == s.to;
        let (offset, alpha) = match kind {
            "fade" => (0.0, if incoming { t } else { 1.0 - t }),
            "slidefade" | "slidefadevert" => {
                let d = span * pct.unwrap_or(0.2);
                if incoming { (dir * (1.0 - t) * d, t) } else { (-dir * t * d, 1.0 - t) }
            }
            _ => {
                let d = span * pct.unwrap_or(1.0);
                if incoming { (dir * (1.0 - t) * d, 1.0) } else { (-dir * t * d, 1.0) }
            }
        };
        Some(if vertical { (0.0, offset, alpha) } else { (offset, 0.0, alpha) })
    }

    fn item_for(&self, index: usize, now: Instant) -> Item {
        let c = &self.clients[index];
        let mut item = Item { xid: c.win, ..Default::default() };
        let Some((dx, dy, ws_alpha)) = self.ws_visual(c.ws, now) else {
            item.hidden = 1;
            return item;
        };
        let (mut x, mut y, mut w, mut h) = c.vis.value(now);
        let s = c.scale.value(now);
        if (s - 1.0).abs() > 1e-4 {
            let (cx, cy) = (x + w / 2.0, y + h / 2.0);
            w *= s;
            h *= s;
            x = cx - w / 2.0;
            y = cy - h / 2.0;
        }
        item.x = x + dx;
        item.y = y + dy;
        item.w = w;
        item.h = h;
        let t = c.border_t.value(now).clamp(0.0, 1.0);
        // Fullscreen, games, and CSD windows that draw their own shadow and
        // corners get no decorations from us.
        let bare = c.fullscreen || c.fx.game || !c.csd.is_empty();
        let (op_active, op_inactive) = c.fx.opacity.unwrap_or((self.look.active_opacity, self.look.inactive_opacity));
        item.alpha = (c.alpha.value(now) * ws_alpha * lerpf(op_inactive, op_active, t)).clamp(0.0, 1.0);
        item.radius = if bare { 0.0 } else { c.fx.rounding.unwrap_or(self.look.rounding) };
        if !bare && !c.fx.no_border && self.look.border > 0 {
            item.border = self.look.border as f32;
            item.border_a = mix_argb(self.look.inactive.a, self.look.active.a, t);
            item.border_b = mix_argb(self.look.inactive.b, self.look.active.b, t);
            item.border_angle = lerpf(self.look.inactive.angle, self.look.active.angle, t);
        }
        if !bare && !c.fx.no_shadow && self.look.shadow {
            item.shadow_range = self.look.shadow_range;
            item.shadow_power = self.look.shadow_power;
            item.shadow_color = self.look.shadow_color;
        }
        item.blur = if bare || c.fx.no_blur || !self.look.blur {
            0
        } else if self.look.blur_new_opt && (!c.floating || self.look.blur_xray) && !Self::is_special(c.ws) {
            2 // cached background blur: tiles only ever have the wallpaper behind them
        } else {
            1 // live blur of whatever is behind
        };
        item.opaque = c.fx.game as i32;
        let mut dim = c.dim.value(now);
        if !Self::is_special(c.ws) && self.special_anim.value(now) > 0.0 && self.ws_output(c.ws) == self.ws_output(self.ws) {
            dim = dim.max(self.look.dim_special * self.special_anim.value(now));
        }
        item.dim = dim;
        // Clip to the output while it slides so nothing leaks onto a neighbour.
        let out = self.ws_output(c.ws);
        if self.slides[out].t.active(now) && !Self::is_special(c.ws) {
            let r = self.outputs[out];
            item.clip_x = r.x as f32;
            item.clip_y = r.y as f32;
            item.clip_w = r.w as f32;
            item.clip_h = r.h as f32;
        }
        item
    }

    fn render(&mut self, now: Instant) {
        let mut items = std::mem::take(&mut self.items);
        items.clear();
        items.extend((0..self.clients.len()).map(|i| self.item_for(i, now)));
        for g in &self.ghosts {
            let Some((dx, dy, ws_alpha)) = self.ws_visual(g.ws, now).or(Some((0.0, 0.0, 1.0))) else { continue };
            let s = g.scale.value(now);
            let (x, y, w, h) = g.rect;
            let (cx, cy) = (x + w / 2.0, y + h / 2.0);
            items.push(Item {
                xid: g.win,
                x: cx - w * s / 2.0 + dx,
                y: cy - h * s / 2.0 + dy,
                w: w * s,
                h: h * s,
                alpha: g.alpha.value(now) * ws_alpha,
                radius: g.radius,
                border: g.border,
                border_a: g.colors.0,
                border_b: g.colors.1,
                border_angle: g.colors.2,
                shadow_range: if g.shadow { self.look.shadow_range } else { 0.0 },
                shadow_power: self.look.shadow_power,
                shadow_color: self.look.shadow_color,
                ..Default::default()
            });
        }
        let Some(comp) = &self.comp else {
            self.items = items;
            return;
        };
        let started = Instant::now();
        let cpu_us = comp.frame(&items);
        // Keep the buffer: no allocation per frame once it has grown.
        self.items = items;
        self.last_frame_cost = started.elapsed();
        self.last_frame = Instant::now();
        self.redraw = false;
        self.frame_count += 1;
        self.frame_us_total += cpu_us;
        self.frame_us_max = self.frame_us_max.max(cpu_us);
        for slide in self.slides.iter_mut() {
            if slide.t.active(now) {
                slide.frames += 1;
            }
        }
        if self.verbose && self.frame_count % 600 == 0 {
            self.log_frame_stats();
        }
    }

    fn log_frame_stats(&self) {
        if self.frame_count > 0 {
            let (gpu_frames, area) = self.comp.as_ref().map(|c| c.stats()).unwrap_or((0, 0.0));
            eprintln!(
                "ekkisuwm: frames={} drawn={} mean_redraw={:.1}% avg_render_us={} max_render_us={}",
                self.frame_count,
                gpu_frames,
                area * 100.0,
                self.frame_us_total / self.frame_count as i64,
                self.frame_us_max
            );
        }
    }

    /// Fullscreen games present directly: stop compositing while a fullscreen
    /// window is focused and nothing animates; resume the moment that ends.
    fn update_unredirect(&mut self, now: Instant) {
        let Some(comp) = &self.comp else { return };
        let candidate = self.look.unredirect
            && self.drag.is_none()
            && self.ghosts.is_empty()
            && self.special.is_none()
            && !self.animating(now)
            && self.focus.and_then(|id| self.clients.iter().position(|c| c.id == id)).is_some_and(|i| {
                let c = &self.clients[i];
                let out = self.outputs[self.ws_output(c.ws)];
                self.shown(i)
                    && (c.fullscreen || c.visible() == out)
                    && c.bypass != 2
                    && (c.bypass == 1 || c.fx.game || !comp.argb(c.win))
            });
        if candidate {
            let since = *self.suspend_since.get_or_insert(now);
            if !comp.suspended() && now.duration_since(since) >= UNREDIRECT_DELAY {
                comp.suspend(true);
                if self.verbose {
                    eprintln!("ekkisuwm: fullscreen: compositing suspended (direct scanout)");
                }
            }
        } else {
            self.suspend_since = None;
            if comp.suspended() {
                comp.suspend(false);
                self.redraw = true;
                if self.verbose {
                    eprintln!("ekkisuwm: compositing resumed");
                }
            }
        }
    }

    /// Make sure compositing is back before anything starts moving.
    fn wake_compositor(&mut self) {
        self.suspend_since = None;
        if let Some(comp) = &self.comp {
            if comp.suspended() {
                comp.suspend(false);
                self.redraw = true;
                if self.verbose {
                    eprintln!("ekkisuwm: compositing resumed");
                }
            }
        }
    }

    // -- focus --------------------------------------------------------------

    fn focus_id(&mut self, id: u32) {
        let Some(mut index) = self.clients.iter().position(|client| client.id == id) else { return };
        // A window with an open modal dialog hands focus to the dialog.
        let parent = self.clients[index].win;
        if let Some(dialog) = (0..self.clients.len())
            .find(|i| self.clients[*i].modal && self.clients[*i].transient == Some(parent) && self.shown(*i))
        {
            index = dialog;
        }
        let id = self.clients[index].id;
        let now = Instant::now();
        let previous = self.focus;
        let border = self.spec(|a| &a.border);
        let dim = self.spec(|a| &a.fade_dim);
        let dim_to = if self.look.dim_inactive { self.look.dim_strength } else { 0.0 };
        if previous != Some(id) {
            if let Some(prev) = previous.and_then(|p| self.clients.iter().position(|c| c.id == p)) {
                self.clients[prev].border_t.set(0.0, &border, now);
                self.clients[prev].dim.set(dim_to, &dim, now);
                self.set_click_grab(self.clients[prev].win, false);
            }
        }
        let window = self.clients[index].win;
        let (input, take) = (self.clients[index].input_hint, self.clients[index].take_focus);
        if input {
            let _ = self.conn.set_input_focus(InputFocus::POINTER_ROOT, window, CURRENT_TIME);
        }
        if take {
            let event = ClientMessageEvent::new(32, window, self.atoms.WM_PROTOCOLS, [self.atoms.WM_TAKE_FOCUS, CURRENT_TIME, 0, 0, 0]);
            let _ = self.conn.send_event(false, window, EventMask::NO_EVENT, event);
        }
        self.set_click_grab(window, true);
        self.focus = Some(id);
        let c = &mut self.clients[index];
        c.border_t.set(1.0, &border, now);
        c.dim.set(0.0, &dim, now);
        if c.urgent {
            c.urgent = false;
            self.write_net_state(index);
        }
        let ws = self.clients[index].ws;
        self.last_focus.insert(ws, id);
        let _ = self.conn.change_property32(PropMode::REPLACE, self.root, self.atoms._NET_ACTIVE_WINDOW, AtomEnum::WINDOW, &[window]);
        if self.clients[index].floating {
            self.restack();
        }
        self.dirty = true;
        self.redraw = true;
    }

    fn clear_focus(&mut self) {
        if let Some(prev) = self.focus.and_then(|p| self.clients.iter().position(|c| c.id == p)) {
            let border = self.spec(|a| &a.border);
            self.clients[prev].border_t.set(0.0, &border, Instant::now());
            self.set_click_grab(self.clients[prev].win, false);
        }
        let _ = self.conn.set_input_focus(InputFocus::POINTER_ROOT, self.root, CURRENT_TIME);
        self.focus = None;
        let _ = self.conn.change_property32(PropMode::REPLACE, self.root, self.atoms._NET_ACTIVE_WINDOW, AtomEnum::WINDOW, &[0]);
        self.dirty = true;
        self.redraw = true;
    }

    fn focus_workspace(&mut self, ws: u32) {
        let target_ws = self.special.unwrap_or(ws);
        let remembered = self
            .last_focus
            .get(&target_ws)
            .copied()
            .filter(|id| self.clients.iter().any(|c| c.id == *id && c.ws == target_ws));
        let target = remembered.or_else(|| {
            self.clients
                .iter()
                .find(|c| c.ws == target_ws && !c.floating)
                .or_else(|| self.clients.iter().find(|c| c.ws == target_ws))
                .map(|c| c.id)
        });
        match target {
            Some(id) => self.focus_id(id),
            None if target_ws != ws => {
                // Empty special workspace: fall back to the regular one.
                let fallback = self.clients.iter().find(|c| c.ws == ws).map(|c| c.id);
                match fallback {
                    Some(id) => self.focus_id(id),
                    None => self.clear_focus(),
                }
            }
            None => self.clear_focus(),
        }
    }

    fn focus_next(&mut self) {
        let ws = self.special.unwrap_or(self.ws);
        let ids: Vec<u32> = self.clients.iter().filter(|c| c.ws == ws).map(|c| c.id).collect();
        if ids.is_empty() {
            return;
        }
        let position = self.focus.and_then(|id| ids.iter().position(|c| *c == id)).map(|i| (i + 1) % ids.len()).unwrap_or(0);
        let id = ids[position];
        self.focus_id(id);
        if let Some(index) = self.clients.iter().position(|c| c.id == id) {
            if self.clients[index].floating {
                let _ = self.conn.configure_window(self.clients[index].win, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
            }
        }
    }

    /// The nearest shown client in a direction from the focused one.
    fn neighbour(&self, dir: &str) -> Option<usize> {
        let index = self.focus.and_then(|id| self.clients.iter().position(|c| c.id == id))?;
        let me = self.clients[index].visible();
        let (mx, my) = me.center();
        let mut best: Option<(i64, usize)> = None;
        for (i, c) in self.clients.iter().enumerate() {
            if i == index || !self.shown(i) {
                continue;
            }
            let r = c.visible();
            let (cx, cy) = r.center();
            let (ok, primary, secondary) = match dir {
                "l" | "left" => (r.right() <= me.x + 2, (mx - cx) as i64, (my - cy).abs() as i64),
                "r" | "right" => (r.x >= me.right() - 2, (cx - mx) as i64, (my - cy).abs() as i64),
                "u" | "up" => (r.bottom() <= me.y + 2, (my - cy) as i64, (mx - cx).abs() as i64),
                "d" | "down" => (r.y >= me.bottom() - 2, (cy - my) as i64, (mx - cx).abs() as i64),
                _ => (false, 0, 0),
            };
            if !ok {
                continue;
            }
            let score = primary + 2 * secondary;
            if best.is_none_or(|(s, _)| score < s) {
                best = Some((score, i));
            }
        }
        best.map(|(_, i)| i)
    }

    // -- workspaces ---------------------------------------------------------

    fn switch_workspace(&mut self, target: u32) {
        let target = target.clamp(1, SPECIAL_BASE - 1);
        if self.special.is_some() {
            self.toggle_special(None);
        }
        if target == self.ws {
            return;
        }
        let out = self.ws_output(target);
        if self.visible_on(out) == target && !self.slides[out].t.active(Instant::now()) {
            // Already on screen on its own monitor: take focus, move nothing.
            self.prev_ws = self.ws;
            self.ws = target;
            self.focus_workspace(target);
            self.dirty = true;
            return;
        }
        self.wake_compositor();
        let now = Instant::now();
        let spec = self.spec(|a| &a.workspaces);
        let current = self.slides[out];
        let t = current.t.value(now);
        let mid_flight = current.t.active(now);
        let new_slide = if mid_flight && target == current.from {
            // Reverse: continue from what is on screen.
            let mut anim = Anim::fixed(1.0 - t);
            anim.animate_from(1.0 - t, 1.0, &spec, now);
            WsSlide { from: current.to, to: target, t: anim, started: now, frames: 0, logged: false }
        } else {
            let from = if mid_flight && t < 0.5 { current.from } else { current.to };
            let mut anim = Anim::fixed(0.0);
            anim.animate_from(0.0, 1.0, &spec, now);
            WsSlide { from, to: target, t: anim, started: now, frames: 0, logged: false }
        };
        let old_visible = current.to;
        self.slides[out] = new_slide;
        self.prev_ws = self.ws;
        self.ws = target;
        self.ws_max = self.ws_max.max(target);
        self.relayout(target, false);
        for index in 0..self.clients.len() {
            let ws = self.clients[index].ws;
            if ws == target || ws == old_visible || ws == current.from {
                self.apply_real(index);
            }
        }
        self.restack();
        self.focus_workspace(target);
        self.dirty = true;
        self.redraw = true;
        if self.verbose {
            eprintln!("workspace {} -> {} output={out}", new_slide.from, target);
        }
    }

    fn toggle_special(&mut self, name: Option<&str>) {
        self.wake_compositor();
        let now = Instant::now();
        let spec = self.spec(|a| &a.special);
        let wanted = name.map(|n| self.special_id(n));
        match (self.special, wanted) {
            (Some(shown), Some(w)) if shown != w => {
                // Swap one special workspace for another.
                self.special = Some(w);
                self.special_last = Some(w);
            }
            (Some(shown), _) => {
                self.special = None;
                self.special_last = Some(shown);
                self.special_anim.set(0.0, &spec, now);
            }
            (None, Some(w)) => {
                self.special = Some(w);
                self.special_last = Some(w);
                self.special_anim.set(1.0, &spec, now);
                self.relayout(w, false);
            }
            (None, None) => return,
        }
        for index in 0..self.clients.len() {
            if Self::is_special(self.clients[index].ws) {
                self.apply_real(index);
            }
        }
        self.restack();
        self.focus_workspace(self.ws);
        self.redraw = true;
    }

    fn resolve_workspace(&self, arg: &str) -> Option<u32> {
        let arg = arg.trim();
        let occupied = |ws: u32| self.clients.iter().any(|c| c.ws == ws);
        if let Ok(n) = arg.parse::<u32>() {
            return Some(n.max(1));
        }
        if arg == "previous" {
            return Some(self.prev_ws);
        }
        if arg == "empty" {
            return (1..SPECIAL_BASE).find(|ws| !occupied(*ws));
        }
        if let Some(rel) = arg.strip_prefix("e") {
            let step: i32 = rel.parse().ok()?;
            let mut list: Vec<u32> = self.clients.iter().map(|c| c.ws).filter(|w| !Self::is_special(*w)).collect();
            list.push(self.ws);
            list.sort_unstable();
            list.dedup();
            let pos = list.iter().position(|w| *w == self.ws)? as i32;
            let n = list.len() as i32;
            return Some(list[((pos + step) % n + n) as usize % n as usize]);
        }
        let rel = arg.strip_prefix('r').unwrap_or(arg);
        let step: i32 = rel.parse().ok()?;
        Some((self.ws as i32 + step).max(1) as u32)
    }

    fn move_to_workspace(&mut self, arg: &str, follow: bool) {
        let Some(id) = self.focus else { return };
        let Some(index) = self.clients.iter().position(|c| c.id == id) else { return };
        let target = if let Some(name) = arg.strip_prefix("special") {
            let name = name.trim_start_matches(':').to_string();
            self.special_id(&name)
        } else {
            match self.resolve_workspace(arg) {
                Some(ws) => ws,
                None => return,
            }
        };
        let old = self.clients[index].ws;
        if old == target {
            return;
        }
        self.clients[index].ws = target;
        self.set_cardinal(self.clients[index].win, self.atoms._NET_WM_DESKTOP, &[target.saturating_sub(1)]);
        // Dialogs travel with their parent.
        let parent = self.clients[index].win;
        for i in 0..self.clients.len() {
            if self.clients[i].transient == Some(parent) && self.clients[i].ws == old {
                self.clients[i].ws = target;
                let w = self.clients[i].win;
                self.set_cardinal(w, self.atoms._NET_WM_DESKTOP, &[target.saturating_sub(1)]);
                self.apply_real(i);
            }
        }
        if let Some(tree) = self.trees.get_mut(&old) {
            tree.remove(id);
        }
        if !Self::is_special(target) {
            self.ws_max = self.ws_max.max(target);
        }
        self.relayout(old, true);
        self.relayout(target, false);
        let index = self.clients.iter().position(|c| c.id == id).unwrap_or(index);
        self.apply_real(index);
        if follow && !Self::is_special(target) {
            self.switch_workspace(target);
            self.focus_id(id);
        } else {
            self.focus_workspace(self.ws);
        }
        self.restack();
        self.dirty = true;
    }

    fn set_fullscreen(&mut self, index: usize, on: bool) {
        if self.clients[index].fullscreen == on {
            return;
        }
        self.wake_compositor();
        self.clients[index].fullscreen = on;
        if on {
            self.clients[index].maximized = false;
        }
        self.write_net_state(index);
        let ws = self.clients[index].ws;
        self.relayout(ws, true);
        self.restack();
        self.dirty = true;
    }

    fn toggle_floating(&mut self, force: Option<bool>) {
        let Some(id) = self.focus else { return };
        let Some(index) = self.clients.iter().position(|c| c.id == id) else { return };
        let want = force.unwrap_or(!self.clients[index].floating);
        if want == self.clients[index].floating {
            return;
        }
        self.clients[index].floating = want;
        if want {
            let ws = self.clients[index].ws;
            let current = self.clients[index].layout;
            // Hyprland pops a floated tile to a centred, slightly smaller box.
            let work = self.work_area_at(self.ws_output(ws));
            let w = (current.w as f32 * 0.85) as i32;
            let h = (current.h as f32 * 0.85) as i32;
            let rect = self.center_floating(Rect { x: 0, y: 0, w: w.min(work.w), h: h.min(work.h) }, ws);
            self.clients[index].float_geom = Some(rect);
            self.clients[index].fullscreen = false;
        }
        let ws = self.clients[index].ws;
        self.relayout(ws, true);
        self.restack();
        self.dirty = true;
    }

    /// Iconify: fade the window out and unmap it (ICCCM IconicState).
    fn minimize(&mut self, index: usize) {
        if self.clients[index].minimized {
            return;
        }
        self.wake_compositor();
        if self.shown(index) {
            self.add_ghost(index);
        }
        let id = self.clients[index].id;
        let window = self.clients[index].win;
        let ws = self.clients[index].ws;
        let c = &mut self.clients[index];
        c.minimized = true;
        c.expected_unmaps += 1;
        let _ = self.conn.unmap_window(window);
        let _ = self.conn.change_property32(PropMode::REPLACE, window, self.atoms.WM_STATE, self.atoms.WM_STATE, &[3, 0]);
        self.relayout(ws, true);
        if let Some(index) = self.clients.iter().position(|c| c.id == id) {
            self.write_net_state(index);
        }
        if self.focus == Some(id) {
            self.focus = None;
            self.focus_workspace(self.ws);
        }
        self.restack();
        self.dirty = true;
        self.redraw = true;
        if self.verbose {
            eprintln!("minimize 0x{window:x}");
        }
    }

    /// Bring a minimized window back on its workspace, focused.
    fn restore(&mut self, id: u32) {
        let Some(index) = self.clients.iter().position(|c| c.id == id) else { return };
        if !self.clients[index].minimized {
            return;
        }
        self.wake_compositor();
        let window = self.clients[index].win;
        let ws = self.clients[index].ws;
        self.ghosts.retain(|g| g.win != window);
        self.clients[index].minimized = false;
        let _ = self.conn.change_property32(PropMode::REPLACE, window, self.atoms.WM_STATE, self.atoms.WM_STATE, &[1, 0]);
        if !Self::is_special(ws) && ws != self.visible_on(self.ws_output(ws)) {
            self.switch_workspace(ws);
        } else if Self::is_special(ws) && self.special != Some(ws) {
            let name = self.special_names.get((ws - SPECIAL_BASE) as usize).cloned().unwrap_or_default();
            self.toggle_special(Some(&name));
        }
        self.relayout(ws, true);
        if let Some(index) = self.clients.iter().position(|c| c.id == id) {
            let rect = self.clients[index].layout;
            let animate = !self.effective_reduced() && self.comp.is_some();
            let c = &mut self.clients[index];
            c.vis.snap(rect.f());
            if animate {
                c.alpha.snap(0.0);
                c.pending_open = Some(Instant::now());
            }
            let _ = self.conn.map_window(window);
            self.write_net_state(index);
        }
        self.focus_id(id);
        self.restack();
        self.dirty = true;
        self.redraw = true;
        if self.verbose {
            eprintln!("restore 0x{window:x}");
        }
    }

    fn close_focused(&mut self) {
        let Some(id) = self.focus else { return };
        let Some(index) = self.clients.iter().position(|c| c.id == id) else { return };
        self.close_window(self.clients[index].win);
    }

    fn close_window(&self, window: Window) {
        let protocols = self.prop_u32(window, self.atoms.WM_PROTOCOLS);
        if protocols.contains(&self.atoms.WM_DELETE_WINDOW) {
            let event = ClientMessageEvent::new(32, window, self.atoms.WM_PROTOCOLS, [self.atoms.WM_DELETE_WINDOW, CURRENT_TIME, 0, 0, 0]);
            let _ = self.conn.send_event(false, window, EventMask::NO_EVENT, event);
        } else {
            let _ = self.conn.kill_client(window);
        }
        let _ = self.conn.flush();
    }

    // -- pointer ------------------------------------------------------------

    fn query_pointer(&self) -> (i32, i32) {
        self.conn
            .query_pointer(self.root)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| (r.root_x as i32, r.root_y as i32))
            .unwrap_or((0, 0))
    }

    fn start_drag(&mut self, id: u32, kind: DragKind) {
        let Some(index) = self.clients.iter().position(|c| c.id == id) else { return };
        if self.clients[index].fullscreen {
            return;
        }
        self.wake_compositor();
        let (px, py) = self.query_pointer();
        let geometry = self.clients[index].layout;
        let ws = self.clients[index].ws;
        let mut was_tiled = false;
        if !self.clients[index].floating {
            if kind == DragKind::Resize {
                // Tiled resize moves the split under the window.
                self.drag = Some(Drag {
                    id,
                    kind,
                    off_x: 0,
                    off_y: 0,
                    start_ptr: (px, py),
                    start_geom: geometry,
                    last_ptr: (px, py),
                    was_tiled: true,
                    edge: (if px < geometry.center().0 { -1 } else { 1 }, if py < geometry.center().1 { -1 } else { 1 }),
                });
                self.grab_drag_pointer();
                return;
            }
            // Lift the tile out; it is re-inserted where it is dropped.
            was_tiled = true;
            self.clients[index].floating = true;
            self.clients[index].float_geom = Some(geometry);
            if let Some(tree) = self.trees.get_mut(&ws) {
                tree.remove(id);
            }
        }
        self.drag = Some(Drag {
            id,
            kind,
            off_x: geometry.x - px,
            off_y: geometry.y - py,
            start_ptr: (px, py),
            start_geom: geometry,
            last_ptr: (px, py),
            was_tiled,
            edge: (if px < geometry.center().0 { -1 } else { 1 }, if py < geometry.center().1 { -1 } else { 1 }),
        });
        self.grab_drag_pointer();
        self.focus_id(id);
        self.relayout(ws, true);
        self.restack();
        let _ = self.conn.configure_window(self.clients[index].win, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
        self.dirty = true;
    }

    fn grab_drag_pointer(&self) {
        let _ = self.conn.grab_pointer(
            false,
            self.root,
            EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
            x11rb::NONE,
            x11rb::NONE,
            CURRENT_TIME,
        );
    }

    fn drag_to_pointer(&mut self) {
        let Some(mut drag) = self.drag else { return };
        let Some(index) = self.clients.iter().position(|c| c.id == drag.id) else { return };
        let (px, py) = self.query_pointer();
        if (px, py) == drag.last_ptr {
            return;
        }
        let ws = self.clients[index].ws;
        if drag.was_tiled && drag.kind == DragKind::Resize {
            let area = self.work_area_at(self.ws_output(ws)).inset(self.look.gaps_out);
            let gap = self.look.gaps_in * 2;
            let (dx, dy) = ((px - drag.last_ptr.0) * drag.edge.0, (py - drag.last_ptr.1) * drag.edge.1);
            if let Some(tree) = self.trees.get_mut(&ws) {
                tree.resize(drag.id, dx, dy, area, gap);
            }
            drag.last_ptr = (px, py);
            self.drag = Some(drag);
            self.relayout(ws, false);
            return;
        }
        let rect = match drag.kind {
            DragKind::Move => {
                let g = drag.start_geom;
                Rect { x: px + drag.off_x, y: py + drag.off_y, w: g.w, h: g.h }
            }
            DragKind::Resize => {
                let g = drag.start_geom;
                let (dx, dy) = (px - drag.start_ptr.0, py - drag.start_ptr.1);
                let mut r = g;
                if drag.edge.0 < 0 {
                    r.x = g.x + dx.min(g.w - 50);
                    r.w = (g.w - dx).max(50);
                } else {
                    r.w = (g.w + dx).max(50);
                }
                if drag.edge.1 < 0 {
                    r.y = g.y + dy.min(g.h - 50);
                    r.h = (g.h - dy).max(50);
                } else {
                    r.h = (g.h + dy).max(50);
                }
                r
            }
        };
        drag.last_ptr = (px, py);
        self.drag = Some(drag);
        let c = &mut self.clients[index];
        c.float_geom = Some(rect);
        c.layout = rect;
        c.vis.snap(rect.f());
        self.apply_real(index);
        self.redraw = true;
    }

    fn end_drag(&mut self) {
        let Some(drag) = self.drag.take() else { return };
        let _ = self.conn.ungrab_pointer(CURRENT_TIME);
        if let Some(index) = self.clients.iter().position(|c| c.id == drag.id) {
            let ws = self.clients[index].ws;
            if drag.was_tiled && drag.kind == DragKind::Move {
                // Drop: back into the tiling, next to the tile under the cursor.
                let (px, py) = self.query_pointer();
                let target = self
                    .clients
                    .iter()
                    .find(|c| c.id != drag.id && c.ws == ws && !c.floating && c.visible().contains(px, py))
                    .map(|c| c.id);
                self.clients[index].floating = false;
                let area = self.work_area_at(self.ws_output(ws)).inset(self.look.gaps_out);
                let gap = self.look.gaps_in * 2;
                let preserve = self.look.preserve_split;
                let tree = self.trees.entry(ws).or_default();
                let rects = tree.layout(area, gap);
                tree.insert(drag.id, target, &rects, preserve);
                // The visual continues from where it was dropped.
                let rect = self.clients[index].layout;
                self.clients[index].vis.snap(rect.f());
                self.relayout(ws, true);
            } else {
                self.relayout(ws, false);
            }
        }
        self.restack();
        self.dirty = true;
    }

    // -- events -------------------------------------------------------------

    fn client_index(&self, window: Window) -> Option<usize> {
        self.clients.iter().position(|c| c.win == window)
    }

    fn handle(&mut self, event: Event) -> AnyResult {
        match event {
            Event::MapRequest(event) => {
                let window = event.window;
                let override_redirect = self
                    .conn
                    .get_window_attributes(window)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|a| a.override_redirect)
                    .unwrap_or(false);
                if override_redirect {
                    let _ = self.conn.map_window(window);
                } else if self.is_dock(window) {
                    self.adopt_dock(window);
                    self.relayout_all(true);
                } else if self.is_desktop(window) {
                    let _ = self.conn.map_window(window);
                } else if let Some(index) = self.client_index(window) {
                    // A minimized client mapping itself again: restore it.
                    if self.clients[index].minimized {
                        let id = self.clients[index].id;
                        self.restore(id);
                    } else {
                        let _ = self.conn.map_window(window);
                    }
                } else {
                    self.adopt(window, true)?;
                }
            }
            Event::ConfigureRequest(event) => self.configure_request(event),
            Event::UnmapNotify(event) => {
                // Selected through SubstructureNotify on the root only, so each
                // unmap arrives once. The WM itself never unmaps clients.
                let window = event.window;
                if self.docks.contains(&window) {
                    self.refresh_struts();
                    self.relayout_all(true);
                    return Ok(());
                }
                if let Some(index) = self.client_index(window) {
                    if self.clients[index].expected_unmaps > 0 {
                        self.clients[index].expected_unmaps -= 1;
                    } else {
                        self.remove_client(window, true);
                    }
                }
            }
            Event::DestroyNotify(event) => {
                let window = event.window;
                if self.docks.contains(&window) {
                    self.docks.retain(|dock| *dock != window);
                    self.refresh_struts();
                    self.relayout_all(true);
                }
                self.remove_client(window, true);
            }
            Event::MapNotify(event) => {
                if self.docks.contains(&event.window) {
                    self.refresh_struts();
                    self.relayout_all(true);
                    self.dirty = true;
                }
            }
            Event::ConfigureNotify(event) => {
                if event.window == self.root {
                    let (w, h) = (event.width as i32, event.height as i32);
                    if (w, h) != (self.screen_w, self.screen_h) {
                        // A RandR mode change (a game switching resolution).
                        self.screen_w = w;
                        self.screen_h = h;
                    }
                    self.redetect_outputs();
                }
            }
            Event::PropertyNotify(event) => self.property_notify(event),
            Event::ButtonPress(event) => self.button_press(event),
            Event::ButtonRelease(_) => {
                self.end_drag();
            }
            Event::MotionNotify(event) => {
                if self.drag.is_some() {
                    self.pending_motion = true;
                }
                self.last_pointer = (event.root_x as i32, event.root_y as i32);
            }
            Event::EnterNotify(event) => self.enter_notify(event),
            Event::KeyPress(event) => {
                let mods = self.clean_mods(u16::from(event.state));
                let hit = self.keys.iter().find(|k| k.keycode == event.detail && k.mods == mods).copied();
                if self.verbose {
                    eprintln!("key code={} state=0x{:x} mods=0x{:x} bound={}", event.detail, u16::from(event.state), mods, hit.is_some());
                }
                if let Some(hit) = hit {
                    let bind = self.cfg.binds[hit.index].clone();
                    self.dispatch(&bind.dispatcher, &bind.arg);
                }
            }
            Event::ClientMessage(event) => self.client_message(event),
            Event::MappingNotify(event) => {
                // xdotool and IMEs remap scratch keycodes constantly; only a
                // keyboard or modifier change needs new grabs.
                if event.request != Mapping::POINTER {
                    self.keymap_changed();
                }
            }
            Event::Error(error) => {
                // Requests race clients that are going away; BadWindow and
                // friends from those are expected.
                let quiet = matches!(
                    error.request_name,
                    Some("ConfigureWindow") | Some("GrabButton") | Some("UngrabButton") | Some("SetInputFocus") | Some("ChangeProperty") | Some("SendEvent") | Some("ChangeWindowAttributes") | Some("MapWindow") | Some("ChangeSaveSet")
                );
                if !quiet || self.verbose {
                    eprintln!("ekkisuwm: X error: {error:?}");
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn configure_request(&mut self, event: ConfigureRequestEvent) {
        let mask = u16::from(event.value_mask);
        let has = |bit: ConfigWindow| mask & u16::from(bit) != 0;
        let Some(index) = self.client_index(event.window) else {
            // Unmanaged: grant everything but stacking relative to our stack.
            let mut aux = ConfigureWindowAux::new();
            if has(ConfigWindow::X) {
                aux = aux.x(event.x as i32);
            }
            if has(ConfigWindow::Y) {
                aux = aux.y(event.y as i32);
            }
            if has(ConfigWindow::WIDTH) {
                aux = aux.width(event.width as u32);
            }
            if has(ConfigWindow::HEIGHT) {
                aux = aux.height(event.height as u32);
            }
            if has(ConfigWindow::BORDER_WIDTH) {
                aux = aux.border_width(event.border_width as u32);
            }
            if has(ConfigWindow::STACK_MODE) && !has(ConfigWindow::SIBLING) {
                aux = aux.stack_mode(event.stack_mode);
            }
            let _ = self.conn.configure_window(event.window, &aux);
            return;
        };
        let c = &self.clients[index];
        let mut want = c.layout;
        if has(ConfigWindow::X) {
            want.x = event.x as i32;
        }
        if has(ConfigWindow::Y) {
            want.y = event.y as i32;
        }
        if has(ConfigWindow::WIDTH) {
            want.w = event.width as i32;
        }
        if has(ConfigWindow::HEIGHT) {
            want.h = event.height as i32;
        }
        // A request for exactly an output's rectangle is a game going
        // borderless-fullscreen.
        if !c.fullscreen && (has(ConfigWindow::WIDTH) || has(ConfigWindow::HEIGHT)) && self.outputs.contains(&want) {
            self.set_fullscreen(index, true);
            return;
        }
        if c.floating && !c.fullscreen {
            let rect = Rect { w: want.w.max(1), h: want.h.max(1), ..want };
            let c = &mut self.clients[index];
            c.float_geom = Some(rect);
            c.layout = rect;
            c.vis.snap(rect.f());
            self.apply_real(index);
            self.redraw = true;
        } else {
            // Tiled and fullscreen clients keep the geometry the WM gave them.
            let r = self.clients[index].geom;
            self.send_configure_notify(event.window, r);
        }
    }

    fn property_notify(&mut self, event: PropertyNotifyEvent) {
        let window = event.window;
        let atom = event.atom;
        if atom == self.atoms._NET_WM_STRUT || atom == self.atoms._NET_WM_STRUT_PARTIAL {
            self.refresh_struts();
            self.relayout_all(true);
            self.dirty = true;
            return;
        }
        if let Some(index) = self.client_index(window) {
            if atom == self.atoms._NET_WM_NAME || atom == u32::from(AtomEnum::WM_NAME) {
                self.clients[index].title = self.title_of(window);
                self.dirty = true;
            } else if atom == self.atoms.WM_HINTS {
                let (input, take, urgent) = self.focus_model(window);
                let is_focus = self.focus == Some(self.clients[index].id);
                let c = &mut self.clients[index];
                c.input_hint = input;
                c.take_focus = take;
                if urgent && !is_focus && !c.urgent {
                    c.urgent = true;
                    self.write_net_state(index);
                    self.dirty = true;
                }
            } else if atom == self.atoms._GTK_FRAME_EXTENTS {
                let csd = self.frame_extents(window);
                let c = &mut self.clients[index];
                if csd != c.csd {
                    // Keep what the user sees where it is; only the margin moves.
                    if let Some(g) = c.float_geom {
                        c.float_geom = Some(csd.grow(c.csd.shrink(g)));
                    }
                    c.csd = csd;
                    let ws = c.ws;
                    self.relayout(ws, false);
                }
            } else if atom == self.atoms._NET_WM_BYPASS_COMPOSITOR {
                self.clients[index].bypass = self.prop_u32(window, atom).first().copied().unwrap_or(0);
            } else if atom == self.atoms.WM_TRANSIENT_FOR {
                self.clients[index].transient = self.prop_u32(window, atom).first().copied().filter(|p| *p != 0);
            }
        } else if self.docks.contains(&window) && atom == self.atoms._NET_WM_WINDOW_TYPE {
            self.refresh_struts();
            self.relayout_all(true);
        }
    }

    fn button_press(&mut self, event: ButtonPressEvent) {
        let mods = self.clean_mods(u16::from(event.state));
        if event.event == self.root {
            // A root grab: a modifier binding (Super+drag, Super+scroll).
            let target = self.client_index(event.child).map(|i| self.clients[i].id);
            for bind in self.cfg.mouse_binds.clone() {
                if button_for(&bind.key) == Some(event.detail) && bind.mods == mods {
                    if let Some(id) = target {
                        let kind = if bind.dispatcher == "resizewindow" { DragKind::Resize } else { DragKind::Move };
                        let shown = self.clients.iter().position(|c| c.id == id).map(|i| self.shown(i)).unwrap_or(false);
                        if shown {
                            self.start_drag(id, kind);
                        }
                    }
                    return;
                }
            }
            for bind in self.cfg.binds.clone() {
                if button_for(&bind.key) == Some(event.detail) && bind.mods == mods {
                    self.dispatch(&bind.dispatcher, &bind.arg);
                    return;
                }
            }
            return;
        }
        // A click on an unfocused client (its synchronous grab): focus it,
        // raise it if it floats, then hand the click to the application.
        if let Some(index) = self.client_index(event.event) {
            if self.shown(index) {
                let id = self.clients[index].id;
                self.focus_id(id);
                if self.clients[index].floating {
                    let _ = self.conn.configure_window(self.clients[index].win, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
                }
                let _ = self.conn.allow_events(Allow::REPLAY_POINTER, CURRENT_TIME);
            } else {
                // A parked window: the click is swallowed.
                let _ = self.conn.allow_events(Allow::ASYNC_POINTER, CURRENT_TIME);
            }
        } else {
            let _ = self.conn.allow_events(Allow::REPLAY_POINTER, CURRENT_TIME);
        }
    }

    fn enter_notify(&mut self, event: EnterNotifyEvent) {
        let pointer = (event.root_x as i32, event.root_y as i32);
        // Ignore crossings caused by windows moving under a still pointer.
        let moved = pointer != self.last_pointer;
        self.last_pointer = pointer;
        if !self.look.follow_mouse || !moved || self.drag.is_some() {
            return;
        }
        if event.mode != NotifyMode::NORMAL || event.detail == NotifyDetail::INFERIOR {
            return;
        }
        if self.slides.iter().any(|s| s.t.active(Instant::now())) {
            return;
        }
        if let Some(index) = self.client_index(event.event) {
            let id = self.clients[index].id;
            if self.shown(index) && self.focus != Some(id) {
                if self.special.is_some() && !Self::is_special(self.clients[index].ws) {
                    return;
                }
                self.focus_id(id);
            }
        }
    }

    fn client_message(&mut self, event: ClientMessageEvent) {
        let data = event.data.as_data32();
        let a = self.atoms;
        let index = self.client_index(event.window);
        if event.type_ == a._NET_CURRENT_DESKTOP {
            self.switch_workspace(data[0].max(1));
        } else if event.type_ == a._NET_ACTIVE_WINDOW {
            if let Some(index) = index {
                let id = self.clients[index].id;
                let ws = self.clients[index].ws;
                if self.clients[index].minimized {
                    // A taskbar click, or a game un-minimizing itself.
                    self.restore(id);
                } else if self.shown(index) {
                    self.focus_id(id);
                } else if data[0] == 2 && !Self::is_special(ws) {
                    // Pager / user request (source 2): go there.
                    self.switch_workspace(ws);
                    self.focus_id(id);
                } else {
                    self.clients[index].urgent = true;
                    self.write_net_state(index);
                    self.dirty = true;
                }
            }
        } else if event.type_ == a._NET_WM_STATE {
            let Some(index) = index else { return };
            let fs = a._NET_WM_STATE_FULLSCREEN;
            if data[1] == fs || data[2] == fs {
                let on = match data[0] {
                    0 => false,
                    1 => true,
                    _ => !self.clients[index].fullscreen,
                };
                self.set_fullscreen(index, on);
            }
            let attention = a._NET_WM_STATE_DEMANDS_ATTENTION;
            if data[1] == attention || data[2] == attention {
                let focused = self.focus == Some(self.clients[index].id);
                self.clients[index].urgent = data[0] != 0 && !focused;
                self.write_net_state(index);
                self.dirty = true;
            }
            // 0 = remove, 1 = add, 2 = toggle.
            let want = |current: bool| match data[0] {
                0 => false,
                1 => true,
                _ => !current,
            };
            let has = |atom: Atom| data[1] == atom || data[2] == atom;
            if has(a._NET_WM_STATE_ABOVE) {
                self.clients[index].above = want(self.clients[index].above);
                self.write_net_state(index);
                self.restack();
            }
            if has(a._NET_WM_STATE_MAXIMIZED_VERT) || has(a._NET_WM_STATE_MAXIMIZED_HORZ) {
                let on = want(self.clients[index].maximized);
                if on != self.clients[index].maximized && !self.clients[index].fullscreen {
                    self.wake_compositor();
                    self.clients[index].maximized = on;
                    self.write_net_state(index);
                    let ws = self.clients[index].ws;
                    self.relayout(ws, true);
                }
            }
            if has(a._NET_WM_STATE_MODAL) {
                self.clients[index].modal = want(self.clients[index].modal);
                self.write_net_state(index);
            }
            if has(a._NET_WM_STATE_HIDDEN) {
                if want(self.clients[index].minimized) {
                    self.minimize(index);
                } else if self.clients[index].minimized {
                    let id = self.clients[index].id;
                    self.restore(id);
                }
            }
        } else if event.type_ == a.WM_CHANGE_STATE {
            // ICCCM 4.1.4: data[0] == IconicState (3) asks to be iconified.
            if let (Some(index), 3) = (index, data[0]) {
                self.minimize(index);
            }
        } else if event.type_ == a._NET_CLOSE_WINDOW {
            self.close_window(event.window);
        } else if event.type_ == a._NET_REQUEST_FRAME_EXTENTS {
            self.set_cardinal(event.window, self.atoms._NET_FRAME_EXTENTS, &[0, 0, 0, 0]);
        } else if event.type_ == a._NET_WM_MOVERESIZE {
            // Client-side decorations (GTK headerbars) start move/resize here.
            let Some(index) = index else { return };
            let id = self.clients[index].id;
            match data[2] {
                8 => self.start_drag(id, DragKind::Move),
                0..=7 => self.start_drag(id, DragKind::Resize),
                11 => self.end_drag(),
                _ => {}
            }
        }
    }

    // -- dispatchers --------------------------------------------------------

    /// Run one Hyprland dispatcher.
    fn dispatch(&mut self, name: &str, arg: &str) {
        let arg = arg.trim();
        match name {
            "exec" => self.spawn(arg),
            "killactive" => self.close_focused(),
            "forcekillactive" => {
                if let Some(index) = self.focus.and_then(|id| self.clients.iter().position(|c| c.id == id)) {
                    let _ = self.conn.kill_client(self.clients[index].win);
                }
            }
            "togglefloating" => self.toggle_floating(None),
            "setfloating" => self.toggle_floating(Some(true)),
            "settiled" => self.toggle_floating(Some(false)),
            "fullscreen" => {
                if let Some(index) = self.focus.and_then(|id| self.clients.iter().position(|c| c.id == id)) {
                    if arg == "1" {
                        self.wake_compositor();
                        let c = &mut self.clients[index];
                        c.maximized = !c.maximized;
                        c.fullscreen = false;
                        let ws = c.ws;
                        self.write_net_state(index);
                        self.relayout(ws, true);
                    } else {
                        let on = !self.clients[index].fullscreen;
                        self.set_fullscreen(index, on);
                    }
                }
            }
            "workspace" => {
                if let Some(name) = arg.strip_prefix("special") {
                    self.toggle_special(Some(name.trim_start_matches(':')));
                } else if let Some(ws) = self.resolve_workspace(arg) {
                    self.switch_workspace(ws);
                }
            }
            "movetoworkspace" => self.move_to_workspace(arg, true),
            "movetoworkspacesilent" => self.move_to_workspace(arg, false),
            "togglespecialworkspace" => {
                let name = if arg.is_empty() { "special" } else { arg };
                self.toggle_special(Some(name));
            }
            "movefocus" => {
                if let Some(index) = self.neighbour(arg) {
                    let id = self.clients[index].id;
                    self.focus_id(id);
                }
            }
            "movewindow" | "swapwindow" => {
                let Some(me) = self.focus.and_then(|id| self.clients.iter().position(|c| c.id == id)) else { return };
                if self.clients[me].floating {
                    let (dx, dy) = match arg {
                        "l" => (-40, 0),
                        "r" => (40, 0),
                        "u" => (0, -40),
                        "d" => (0, 40),
                        _ => (0, 0),
                    };
                    let mut r = self.clients[me].layout;
                    r.x += dx;
                    r.y += dy;
                    self.clients[me].float_geom = Some(r);
                    let ws = self.clients[me].ws;
                    self.relayout(ws, true);
                } else if let Some(other) = self.neighbour(arg) {
                    let (a, b) = (self.clients[me].id, self.clients[other].id);
                    let ws = self.clients[me].ws;
                    if self.clients[other].ws == ws && !self.clients[other].floating {
                        if let Some(tree) = self.trees.get_mut(&ws) {
                            tree.swap(a, b);
                        }
                        if self.look.master {
                            self.clients.swap(me, other);
                        }
                        self.relayout(ws, true);
                    }
                }
            }
            "togglesplit" => {
                let Some(id) = self.focus else { return };
                let Some(index) = self.clients.iter().position(|c| c.id == id) else { return };
                let ws = self.clients[index].ws;
                let area = self.work_area_at(self.ws_output(ws)).inset(self.look.gaps_out);
                let gap = self.look.gaps_in * 2;
                if let Some(tree) = self.trees.get_mut(&ws) {
                    let rects = tree.layout(area, gap);
                    tree.toggle_split(id, &rects);
                }
                self.relayout(ws, true);
            }
            "resizeactive" => {
                let Some(index) = self.focus.and_then(|id| self.clients.iter().position(|c| c.id == id)) else { return };
                let mut parts = arg.split_whitespace().map(|v| v.parse::<i32>().unwrap_or(0));
                let (dx, dy) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
                let ws = self.clients[index].ws;
                if self.clients[index].floating {
                    let mut r = self.clients[index].layout;
                    r.w = (r.w + dx).max(50);
                    r.h = (r.h + dy).max(50);
                    self.clients[index].float_geom = Some(r);
                } else {
                    let id = self.clients[index].id;
                    let area = self.work_area_at(self.ws_output(ws)).inset(self.look.gaps_out);
                    let gap = self.look.gaps_in * 2;
                    if let Some(tree) = self.trees.get_mut(&ws) {
                        tree.resize(id, dx, dy, area, gap);
                    }
                }
                self.relayout(ws, true);
            }
            "centerwindow" => {
                let Some(index) = self.focus.and_then(|id| self.clients.iter().position(|c| c.id == id)) else { return };
                if self.clients[index].floating {
                    let ws = self.clients[index].ws;
                    let r = self.center_floating(self.clients[index].layout, ws);
                    self.clients[index].float_geom = Some(r);
                    self.relayout(ws, true);
                }
            }
            "cyclenext" => self.focus_next(),
            "focuswindow" => {
                let target = self.clients.iter().position(|c| config::pattern_match(arg.trim_start_matches("class:"), &c.class));
                if let Some(index) = target {
                    let (id, ws) = (self.clients[index].id, self.clients[index].ws);
                    if self.clients[index].minimized {
                        self.restore(id);
                    } else if !self.shown(index) && !Self::is_special(ws) {
                        self.switch_workspace(ws);
                    }
                    self.focus_id(id);
                }
            }
            "togglereducedmotion" => self.toggle_reduced(),
            "forcerendererreload" => {
                if let Some(comp) = &self.comp {
                    comp.damage_all();
                }
                self.redraw = true;
            }
            "exit" => {
                eprintln!("ekkisuwm: exit requested");
                self.running = false;
            }
            "pseudo" | "pin" | "layoutmsg" => {}
            other => {
                eprintln!("ekkisuwm: unknown dispatcher {other}");
                self.unknown_dispatcher = true;
            }
        }
        self.dirty = true;
    }

    fn toggle_reduced(&mut self) {
        self.reduced = !self.reduced;
        eprintln!("ekkisuwm: reduced motion {}", if self.reduced { "on" } else { "off" });
        if self.reduced {
            // Finish everything in flight now.
            let now = Instant::now();
            for slide in self.slides.iter_mut() {
                if slide.t.active(now) {
                    slide.t.snap(1.0);
                }
            }
            self.special_anim.snap(self.special_anim.target());
            for c in self.clients.iter_mut() {
                c.vis.snap(c.layout.f());
                c.alpha.snap(1.0);
                c.scale.snap(1.0);
                c.border_t.snap(c.border_t.target());
                c.dim.snap(c.dim.target());
                c.pending_open = None;
            }
            self.ghosts.clear();
            self.redraw = true;
        }
    }

    // -- IPC ----------------------------------------------------------------

    fn drain_ipc(&mut self) {
        let mut batch = Vec::new();
        if let Some(receiver) = &self.incoming {
            while let Ok(message) = receiver.try_recv() {
                batch.push(message);
            }
        }
        for message in batch {
            match message {
                Inbound::Query { kind, reply } => {
                    let _ = reply.send(ipc::reply(kind, &self.snapshot()));
                }
                Inbound::Command { text, reply } => {
                    let results: Vec<Result<(), String>> = ipc::parse_commands(&text).into_iter().map(|c| self.run_command(c)).collect();
                    self.dirty = true;
                    let _ = reply.send(ipc::command_reply(&results));
                }
                Inbound::Subscribe { reply, events } => {
                    let _ = reply.send("{\"success\":true}".to_string());
                    self.subscribers.push(events);
                    self.dirty = true;
                }
            }
        }
    }

    fn run_command(&mut self, command: Command) -> Result<(), String> {
        match command {
            Command::Workspace(index) => self.switch_workspace(index),
            Command::MoveToWorkspace(index) => {
                if self.focus.is_none() {
                    return Err("no focused window".into());
                }
                self.move_to_workspace(&index.max(1).to_string(), false);
            }
            Command::FocusWindow(id) => {
                let Some(index) = self.clients.iter().position(|c| c.id == id) else {
                    return Err(format!("no container with id {id}"));
                };
                let ws = self.clients[index].ws;
                if self.clients[index].minimized {
                    self.restore(id);
                } else if !self.shown(index) && !Self::is_special(ws) {
                    self.switch_workspace(ws);
                }
                self.focus_id(id);
            }
            Command::Kill => self.close_focused(),
            Command::ToggleFloating(force) => self.toggle_floating(force),
            Command::ToggleFullscreen(force) => {
                if let Some(index) = self.focus.and_then(|id| self.clients.iter().position(|c| c.id == id)) {
                    let on = force.unwrap_or(!self.clients[index].fullscreen);
                    self.set_fullscreen(index, on);
                }
            }
            Command::NextWindow => self.focus_next(),
            Command::Exec(command) => {
                return std::process::Command::new("sh").arg("-c").arg(command).spawn().map(|_| ()).map_err(|e| format!("exec failed: {e}"));
            }
            Command::ToggleReducedMotion => self.toggle_reduced(),
            Command::Exit => {
                eprintln!("ekkisuwm: exit requested over IPC");
                self.running = false;
            }
            Command::Reload => self.reload_config(),
            Command::Dispatch(name, arg) => {
                self.unknown_dispatcher = false;
                self.dispatch(&name, &arg);
                if self.unknown_dispatcher {
                    return Err(format!("unknown dispatcher: {name}"));
                }
            }
            Command::Keyword(key, value) => {
                self.cfg.keyword(&key, &value)?;
                self.apply_config();
            }
            Command::Noop => {}
            Command::Unknown(raw) => return Err(format!("unknown command: {raw}")),
        }
        Ok(())
    }

    fn snapshot(&self) -> Snapshot {
        let windows: Vec<WinSnap> = self
            .clients
            .iter()
            .filter(|c| !Self::is_special(c.ws))
            .map(|c| WinSnap {
                id: c.id,
                xid: c.win,
                title: c.title.clone(),
                class: c.class.clone(),
                instance: c.instance.clone(),
                ws: c.ws,
                focused: self.focus == Some(c.id),
                floating: c.floating,
                fullscreen: c.fullscreen,
            })
            .collect();
        let max_ws = windows.iter().map(|w| w.ws).chain([self.ws, self.ws_max]).max().unwrap_or(3).max(1);
        let workspaces = (1..=max_ws)
            .map(|id| {
                let out = self.ws_output(id);
                WsSnap {
                    id,
                    focused: id == self.ws,
                    visible: self.visible_on(out) == id,
                    output: out,
                    windows: windows.iter().filter(|w| w.ws == id).cloned().collect(),
                }
            })
            .collect();
        let work = self.desktop_work_area();
        Snapshot {
            screen_w: self.screen_w,
            screen_h: self.screen_h,
            work: (work.x, work.y, work.w, work.h),
            active_ws: self.ws,
            workspaces,
            outputs: self.outputs.iter().map(|r| (r.x, r.y, r.w, r.h)).collect(),
        }
    }

    fn publish(&mut self) {
        let snapshot = self.snapshot();
        let event = ipc::workspace_event(&snapshot);
        self.subscribers.retain(|subscriber| subscriber.send(event.clone()).is_ok());
        self.set_cardinal(self.root, self.atoms._NET_CURRENT_DESKTOP, &[snapshot.active_ws]);
        self.set_cardinal(self.root, self.atoms._NET_NUMBER_OF_DESKTOPS, &[self.ws_max.max(1)]);
        self.set_cardinal(self.root, self.atoms._NET_DESKTOP_GEOMETRY, &[snapshot.screen_w as u32, snapshot.screen_h as u32]);
        let w = snapshot.work;
        self.set_cardinal(self.root, self.atoms._NET_WORKAREA, &[w.0 as u32, w.1 as u32, w.2 as u32, w.3 as u32]);
        let list: Vec<u32> = self.clients.iter().map(|c| c.win).collect();
        let _ = self.conn.change_property32(PropMode::REPLACE, self.root, self.atoms._NET_CLIENT_LIST, AtomEnum::WINDOW, &list);
        self.dirty = false;
    }
}
