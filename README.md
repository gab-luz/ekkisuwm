<div align="center">

<img src="assets/banner.svg" alt="ekkisuland — Hyprland-class tiling and compositing for X11 and XLibre" width="100%">

<br>

**ekkisuwm** is the window manager *and* compositor of the Ekkisuland desktop:<br>
dwindle tiling, rounded glass, bezier motion and a Hyprland-syntax config — on plain X11 and XLibre.

<br>

![X11](https://img.shields.io/badge/X11%20%2F%20XLibre-native-33ccff?style=for-the-badge&labelColor=131317)
![Rust](https://img.shields.io/badge/Rust-1.85%2B-c2c1ff?style=for-the-badge&logo=rust&logoColor=c2c1ff&labelColor=131317)
![C](https://img.shields.io/badge/C11-GLX%20compositor-00ff99?style=for-the-badge&labelColor=131317)
![License](https://img.shields.io/badge/license-AGPL--3.0--or--later-f5b2e0?style=for-the-badge&labelColor=131317)

[Why](#-why) · [Features](#-features) · [Hyprland parity](#-hyprland-parity) · [Install](#-install) · [Run](#-run) · [Configure](#%EF%B8%8F-configure) · [Games](#-games) · [Architecture](#-architecture) · [Contributing](#-contributing)

</div>

---

## ✨ Why

Hyprland made tiling *feel* good: windows that pop in, slide, glow and blur,
driven by one readable config file. It is also Wayland-only. On X11 the usual
answer is a tiling WM plus picom, two programs that cannot coordinate a single
frame of motion.

ekkisuwm is one process that owns both halves:

- **policy** (layout, focus, workspaces, input) in Rust, and
- **pixels** (decorations, blur, shadows, every animation) in a small C/GLX compositor,

so a workspace slide, a window popping in and a border lighting up are the
same frame, paced by vsync. And when a game goes fullscreen, the compositor
gets out of the way entirely.

## 🌌 Features

<table>
<tr>
<td width="50%" valign="top">

**Look**
- Rounded corners with anti-aliased SDF edges
- Gradient borders with an angle (`45deg`), animated active ↔ inactive
- Soft shadows (`range`, `render_power`, colour)
- Dual-Kawase blur behind translucent windows, with Hyprland's
  `noise`, `contrast`, `brightness`, `vibrancy`
- Inactive dim, special-workspace dim, per-rule opacity
- Wallpaper from `_XROOTPMAP_ID` (feh, nitrogen) or a gradient

</td>
<td width="50%" valign="top">

**Motion**
- Hyprland bezier curves and animation tree
  (`global → windows → windowsIn/Out/Move`, `fade*`, `border`, `workspaces`, `specialWorkspace`)
- `popin N%`, `slide`, `slidevert`, `fade`, `slidefade N%`
- Every animation **retargets from what is on screen**: spam a key and it
  reverses or continues, never snaps
- Real windows are configured **once** per change; motion is visual
- Reduced motion (`Super+Shift+M`): same code path, instant

</td>
</tr>
<tr>
<td valign="top">

**Tiling**
- Dwindle (default) with `preserve_split`, `togglesplit`, split resize
- Master layout (`mfact`)
- `gaps_in` / `gaps_out` / `border_size` like Hyprland
- Super-drag a tile out and drop it back where you release it
- Floating, fullscreen, maximize, centre, move/resize by keys or mouse
- Special (scratchpad) workspaces, multi-monitor with per-output slides

</td>
<td valign="top">

**Compatibility**
- Any X11 client: GTK, Qt, Electron, Java, Wine
- Games: GL, Vulkan, Wine/Proton (DXVK, VKD3D), Steam
- Unredirects fullscreen games for direct scanout
- EWMH: struts, `_NET_WM_MOVERESIZE` (CSD), `_NET_CLOSE_WINDOW`,
  `_NET_FRAME_EXTENTS`, `_NET_WM_BYPASS_COMPOSITOR`, urgency
- ICCCM `WM_TAKE_FOCUS` and input hints
- **i3 IPC** server: bars, `i3-msg` and i3 tooling keep working

</td>
</tr>
</table>

## 🧭 Hyprland parity

An honest map of where ekkisuwm stands against Hyprland. ✅ done · 🟡 partial · ⏳ planned

| Area | Status | Notes |
|---|:-:|---|
| Config syntax (`section {}`, `a:b`, `$vars`, `source`) | ✅ | reloaded on save; `--check-config` |
| `bind`, `bindm`, `exec-once`, `exec`, `env` | ✅ | `code:NN`, `mouse:272/273`, `mouse_up/down` |
| `bezier`, `animation` with inheritance | ✅ | styles: popin, slide, slidevert, fade, slidefade |
| `windowrulev2` | 🟡 | float, tile, fullscreen, workspace, opacity, size, move, center, noborder, noshadow, noblur, rounding, noanim, immediate |
| Dwindle / master layouts | ✅ | pseudotiling ⏳ |
| Special workspaces | ✅ | `togglespecialworkspace`, `movetoworkspace special:name` |
| Rounding, borders, shadows, blur, dim | ✅ | |
| Window groups (tabbed) | ⏳ | |
| `monitor =` keyword | ⏳ | outputs come from Xinerama / RandR today |
| `hyprctl` | ✅ | `ekkisuctl`: dispatch, keyword, reload, clients, workspaces, monitors, `-j` |
| Plugins, gestures, layer rules | ⏳ | |
| Fullscreen game fast path | ✅ | unredirect + bypass hint |

The full roadmap (features, app and driver compatibility, performance) is in **[TODO.md](TODO.md)**.

## 📦 Install

### Debian and Devuan (prebuilt)

One `.deb` covers **Debian 12 "bookworm"**, **Debian 13 "trixie"**,
**Devuan 5 "daedalus"** and **Devuan 6 "excalibur"** (amd64). It has no
systemd dependency, registers ekkisuwm as an `x-window-manager` alternative,
and adds an *Ekkisuland (ekkisuwm)* session to your display manager.

```sh
sudo apt install ./ekkisuwm_0.1.0-1_amd64.deb
```

Releases will carry the `.deb`, a plain `ekkisuwm-<version>-linux-amd64`
binary and `SHA256SUMS`. To build them yourself in a clean Debian 12
container (needs Docker):

```sh
scripts/package-deb.sh          # writes dist/
scripts/package-deb.sh --test   # also installs and runs it on all four distros
```

### From source

Requirements: Rust 1.85+, a C11 compiler, and the X11/GL development headers.

```sh
# Debian / Ubuntu
sudo apt install build-essential libepoxy-dev libx11-dev libxcomposite-dev \
                 libxdamage-dev libxfixes-dev libxext-dev
# Arch
sudo pacman -S base-devel libepoxy libx11 libxcomposite libxdamage libxfixes libxext

git clone https://github.com/gab-luz/ekkisuwm
cd ekkisuwm
cargo build --release
install -Dm755 target/release/ekkisuwm ~/.local/bin/ekkisuwm
```

`build.rs` compiles `csrc/compositor.c` with your system `cc` (override with
`CC=`), so no C crates are needed.

## 🚀 Run

**Try it safely, nested** (inside your current desktop, nothing is replaced):

```sh
Xephyr :90 -screen 1600x900 -ac -br -noreset &
DISPLAY=:90 ekkisuwm --verbose &
DISPLAY=:90 xterm &
```

Xephyr renders with software GL in a window, so it shows behaviour, not
performance.

**A real session**, from a spare VT (`Ctrl+Alt+F3`, log in):

```sh
# ~/.xinitrc-ekkisu
exec ekkisuwm
```
```sh
startx ~/.xinitrc-ekkisu -- :2 vt3
```

**From your login screen** (SDDM, LightDM, GDM, …): the `.deb` adds two
sessions to the session menu, next to i3 or Plasma:

- **Ekkisuland (ekkisuwm)**: the full experience.
- **Ekkisuland (ekkisuwm, safe mode)**: `--no-compositor`, no effects. Use it
  if the screen stays black or flickers with your GPU driver.

Installing changes nothing else: your current session stays the default
(the `x-window-manager` alternative is registered at the lowest priority).
To leave, press `Super+Shift+E`; you are back at the login screen. If the
screen is unusable, `Ctrl+Alt+F3`, log in, and run `pkill -x ekkisuwm`.
The session log is in `~/.local/share/sddm/xorg-session.log` (SDDM) or
`~/.xsession-errors` (LightDM).

From source, install the entries yourself:
`sudo install -Dm644 packaging/ekkisuwm*.desktop -t /usr/share/xsessions/`.

The full Ekkisuland desktop (Slint bar, daemon, one bar per monitor) has its
own session script, `x11-session/bin/ekkisuland-x11`, in the Ekkisuland repo.

| Flag | Effect |
|---|---|
| `--config PATH` | use another config file |
| `--no-compositor` | plain WM, no drawing (for debugging or another compositor) |
| `--reduced-motion` | every animation instant |
| `--i3-socket PATH` | i3 IPC socket (default `$I3SOCK` or `$XDG_RUNTIME_DIR/i3/ipc-socket.N`) |
| `--verbose` | log keys, manage/unmanage, frame timings |
| `--print-default-config` | print the built-in config |
| `--check-config` | validate and exit |
| `--version` | print the version and exit |

## ⚙️ Configure

`~/.config/ekkisuwm/ekkisuwm.conf`. Like Hyprland, ekkisuwm writes the
defaults there on its first run, so there is always a file to edit; saved
changes apply at once. (`ekkisuwm --print-default-config` prints them.)

Most of a `hyprland.conf` pastes straight in:

```ini
$mainMod = SUPER

general {
    gaps_in = 5
    gaps_out = 20
    border_size = 2
    col.active_border = rgba(33ccffee) rgba(00ff99ee) 45deg
    col.inactive_border = rgba(595959aa)
    layout = dwindle
}

decoration {
    rounding = 10
    blur {
        enabled = true
        size = 3
        passes = 2
    }
}

animations {
    bezier = easeOutQuint, 0.23, 1, 0.32, 1
    animation = windowsIn, 1, 4.1, easeOutQuint, popin 87%
    animation = workspaces, 1, 4, easeOutQuint, slide
}

windowrulev2 = float, class:^(pavucontrol)$
windowrulev2 = immediate, class:^(steam_app_.*)$

bind = $mainMod, Return, exec, xterm
bind = $mainMod, 1, workspace, 1
bindm = $mainMod, mouse:272, movewindow
```

Ekkisuland-specific options live under `ekkisu { }`:

| Option | Default | Meaning |
|---|---|---|
| `new_window_workspace` | `6` | every new window opens here; `0` = current workspace (Hyprland) |
| `unredirect_fullscreen` | `true` | stop compositing for fullscreen games |
| `reduced_motion` | `false` | start with animations instant |

> [!NOTE]
> `#` starts a comment, so colours inside commands need `##` or another form
> (`xterm -bg rgb:13/13/17`), exactly like Hyprland.

A user config **replaces** the default binds and rules, and keeps every
default value it does not set.

### `ekkisuctl` (like `hyprctl`)

Control the running session from a terminal or a script:

```sh
ekkisuctl dispatch workspace 3          # any dispatcher a bind can use
ekkisuctl dispatch exec kitty
ekkisuctl keyword general:gaps_out 30    # until the next reload, as in Hyprland
ekkisuctl keyword decoration:rounding 0
ekkisuctl reload
ekkisuctl clients                        # also: activewindow, workspaces,
ekkisuctl -j activewindow                #   activeworkspace, monitors, version
ekkisuctl --batch "dispatch workspace 2 ; keyword general:gaps_in 2"
```

A typo is an error, not a silent no-op: `ekkisuctl keyword general:gapz_out 1`
answers `unknown keyword`. It speaks i3 IPC, so `i3-msg` works too; the
socket is published in `$I3SOCK` and on the root window (`I3_SOCKET_PATH`).

## 🎮 Games

Native GL and Vulkan games, Wine and Proton (DXVK, VKD3D-Proton) and Steam
all draw through the X server as usual. ekkisuwm adds a fast path:

1. a focused window is **fullscreen** (EWMH state, or borderless and exactly
   covering a monitor, which is what most Proton titles do),
2. it is opaque, and nothing is animating,
3. after 250 ms the compositor **unredirects**: the game presents directly,
   with no extra copy and no compositor latency.

Compositing resumes the instant anything changes (alt-tab, a notification
needs focus, a workspace switch). Apps may opt in or out with
`_NET_WM_BYPASS_COMPOSITOR` (1 forces, 2 forbids). Focused windows hold no
click grab, so input never waits on the WM.

```ini
# no rounding, border or blur for a game, always opaque
windowrulev2 = immediate, class:^(steam_app_.*|gamescope|.*\.exe)$
```

## 🏗️ Architecture

```text
 ┌──────────────────────── ekkisuwm (one process) ─────────────────────────┐
 │                                                                          │
 │  Rust: policy                               C: pixels                    │
 │  ┌──────────────┐  ┌──────────────┐         ┌──────────────────────────┐ │
 │  │ config.rs    │  │ layout.rs    │         │ compositor.c             │ │
 │  │ Hyprland     │  │ dwindle,     │  draw   │ Composite + Damage       │ │
 │  │ syntax       │  │ master       │  list   │ GLX texture-from-pixmap  │ │
 │  └──────┬───────┘  └──────┬───────┘ ──────▶ │ SDF rounding, borders,   │ │
 │         ▼                 ▼                 │ shadows, Kawase blur     │ │
 │  ┌──────────────────────────────────┐       │ vsync, unredirect        │ │
 │  │ main.rs  manage · focus · input  │       └──────────────────────────┘ │
 │  │          workspaces · anim.rs    │                                    │
 │  └──────────────┬───────────────────┘                                    │
 │                 ▼                                                        │
 │          ipc.rs: i3 IPC server  ──▶  bars, i3-msg, scripts               │
 └──────────────────────────────────────────────────────────────────────────┘
```

| File | Lines | Role |
|---|--:|---|
| `src/main.rs` | ~3200 | event loop, manage/unmanage, focus, workspaces, dispatchers, draw list, unredirect |
| `src/anim.rs` | ~240 | bezier solver, retargetable `Anim` / `AnimRect` |
| `src/config.rs` | ~580 | Hyprland-syntax parser, animation tree, window rules |
| `src/layout.rs` | ~320 | dwindle tree and master layout |
| `src/ipc.rs` | ~520 | i3 IPC server (`RUN_COMMAND`, `GET_TREE`, `SUBSCRIBE`, …) |
| `src/comp.rs` | ~115 | safe Rust wrapper over the C API |
| `csrc/compositor.c` | ~1180 | the compositor |

Three rules shape everything:

- **Configure once, animate visually.** A layout change sends each client one
  `ConfigureWindow`; the compositor animates the drawn rectangle. Clients
  never get a resize per frame.
- **Hidden workspaces stay mapped, parked off screen.** Their last frame is
  still in a pixmap, so slides show real content on both sides. A parked
  window is moved, never resized, because X clips it and it could not repaint.
- **Idle is free.** With no animation and no damage, `poll(2)` sleeps.

## 🧪 Testing

```sh
cargo test --release           # bezier, retargeting, config, rules, dwindle
cargo run --release -- --check-config
```

The end-to-end acceptance scene (tiling, drag, mid-flight reversal, close
during a transition, reduced motion, two monitors) runs in Xephyr from the
Ekkisuland repo: `x11-session/acceptance/run.py all`.

## 🤝 Contributing

Humans: start with **[HUMAN.md](HUMAN.md)**.
AI coding agents: **[AGENTS.md](AGENTS.md)** (and [CLAUDE.md](CLAUDE.md) for Claude Code).

Bug reports are most useful with `ekkisuwm --verbose` output, your config, the
GPU and driver, and whether it happens nested (Xephyr) or on a real server.

## 📜 License

[AGPL-3.0-or-later](https://www.gnu.org/licenses/agpl-3.0.html). Ekkisuland is
an independent project and is not affiliated with Hyprland; Hyprland is
referenced only to describe compatible configuration and behaviour.

<div align="center">
<br>
<img src="assets/logo.svg" width="72" alt="">
<br>
<sub>made for X11 and XLibre, with care for every frame</sub>
</div>
