# AGENTS.md — working on ekkisuwm

Instructions for AI coding agents (Claude Code, Codex, OpenCode, Cursor, …).
Humans: see `HUMAN.md`. Product overview: `README.md`.

## What this is

ekkisuwm is the X11/XLibre window manager **and** compositor of the
Ekkisuland desktop: a Hyprland-like experience (dwindle tiling, rounded glass,
bezier animations, Hyprland-syntax config) on X11. One process: Rust owns
policy, C owns pixels.

## Layout

| Path | Role |
|---|---|
| `src/main.rs` | `Wm`: event loop, manage/unmanage, focus, workspaces, dispatchers, the per-frame draw list (`item_for`, `render`), game unredirect |
| `src/anim.rs` | `Bezier`, `Spec`, `Anim`, `AnimRect` (always retarget from the current value) |
| `src/config.rs` | Hyprland-syntax parser, animation inheritance tree, window rules, `DEFAULT_CONFIG` |
| `src/layout.rs` | `Rect`, `Dwindle` tree, `master()` |
| `src/ipc.rs` | i3 IPC server used by ekkisubar/ekkisudaemon (do not break the protocol) |
| `src/comp.rs` | `#[repr(C)] Item` + `Blur`, FFI to `csrc/` |
| `csrc/compositor.{h,c}` | Composite/Damage/GLX TFP compositor, shaders, suspend (unredirect) |
| `build.rs` | builds the C with system `cc` + `ar`, links epoxy and X libs |
| `ekkisuwm.conf` | built-in default config (`include_str!`) |
| `assets/` | logo and banner (SVG is the source; text is outlined) |

## Commands

```sh
cargo build --release
cargo test --release
cargo run --release -- --check-config          # validate the default config
cargo run --release -- --check-config --config FILE
```

Done means: builds with **zero warnings**, all tests pass, and behaviour was
observed in Xephyr when it is visible (screenshots with `import -window root`).

## Hard rules

1. **Never touch the user's live X session.** Do not run ekkisuwm, picom,
   `xdotool`, `xrandr` changes, or anything that grabs/reconfigures on `:0`
   (or whatever `$DISPLAY` the user is working on). Test only inside Xephyr
   on displays `:90`–`:120`. Read-only queries on `:0` are fine.
2. **Do not kill processes by pattern** (`pkill -f`): it can match your own
   shell or the user's programs. Kill by PID you started, or use the Ekkisuland
   launcher's `stop`.
3. **Commit, push or open PRs only when asked.** Remote: `origin` =
   `https://github.com/gab-luz/ekkisuwm`, branch `main`.
4. **No secrets and no personal data** in code, configs, logs or commits.
5. Keep the AGPL-3.0-or-later license and SPDX intent of existing files.

## Invariants (breaking these causes real bugs)

- `comp::Item` must match `ekc_item` in `csrc/compositor.h` field-for-field,
  in order. Change both or neither.
- **Configure once, animate visually.** Real windows get one
  `ConfigureWindow` per layout change (`apply_real`); per-frame motion lives
  only in the draw list (`vis`, `scale`, `alpha`, workspace offsets).
- **Parked windows are never resized.** Hidden workspaces are mapped at
  `x = HIDE_X` (−30000). X clips them to the root, so a resized pixmap there
  stays blank. `apply_real` keeps the old size while hidden.
- **Animations retarget from the on-screen value** (`Anim::set`). Never
  restart from the previous target.
- The C side is a singleton; `ekc_suspend` releases the composite overlay,
  which **destroys** the GL child window. Resume must rebuild it
  (`make_gl_window`). Never call GL while suspended.
- Focused clients have **no** click grab; unfocused ones have a SYNC grab that
  is always followed by `AllowEvents` (`REPLAY_POINTER` or `ASYNC_POINTER`).
  A missing `AllowEvents` freezes the pointer for the whole server.
- Every key/button grab is repeated for Lock and NumLock (`lock_variants`).
  On `MappingNotify`, regrab **only if** bound keycodes changed
  (`keymap_changed`); an unconditional ungrab/regrab loses chords.
- Unmaps are taken from root `SubstructureNotify` only. The WM unmaps a
  client only to minimize it, and counts that in `expected_unmaps`; any other
  unmap of a managed client means it withdrew.
- **Partial repaint:** the compositor redraws only damaged boxes. Anything
  new that changes pixels must reach the damage: through an `ekc_item` field
  (items are compared byte for byte), `content_dmg`, `C.acc`, or `C.full` /
  `ekc_damage_all()` for global state (wallpaper, colours, blur settings).
  Check a visual change by comparing a screenshot with one taken after
  `dispatch forcerendererreload`: they must be identical.
- The compositor's window order must follow X's. When a `ConfigureNotify`
  names a sibling it does not track (its own selection owner, say),
  `restack` asks the server (`position_from_server`); never fall back to the
  bottom.
- Keep the log line format
  `motion slide {from}->{to} output={n} frames={n} elapsed_ms={n} reduced={bool}`:
  the Ekkisuland acceptance suite parses it.
- i3 IPC replies must stay i3-compatible (ekkisubar/ekkisudaemon depend on
  `GET_TREE`, `GET_WORKSPACES`, `SUBSCRIBE`). Special workspaces are excluded
  from the snapshot.

## Config syntax gotchas

- `#` starts a comment, also inside values. Colours in commands:
  `rgb:13/13/17` or `##`.
- A user config clears the default `bind`, `exec-once` and rules but keeps
  default values.
- New keywords: parse in `config.rs`, read through typed getters
  (`int`, `float`, `bool`, `color`, `gradient`), resolve in `Look::from`.
  Unknown keywords go to `Config::unknown` and are reported by `--check-config`.
- New animations: add the leaf to the inheritance tree in `Config::anim` and a
  field in `Anims`.

## Testing in Xephyr

```sh
Xephyr :97 -screen 1600x900 -ac -br -noreset &       # note the PID
DISPLAY=:97 target/release/ekkisuwm --verbose --config /tmp/test.conf &
DISPLAY=:97 xterm &
DISPLAY=:97 import -window root shot.png              # look at it
i3-msg -s "$I3SOCK" 'dispatch workspace 2'            # drive it over IPC
```

- Prefer driving the WM over IPC (`dispatch <name> <arg>`) to synthetic keys.
- Xephyr is a window on the user's desktop: if it has focus, the user's
  modifier/lock state leaks in. Release stray modifiers before synthetic
  chords (`xdotool keyup Shift_L Shift_R …`).
- llvmpipe makes frames expensive (≈15 ms); judge correctness there, never
  performance. Performance, vsync and games need a real X server on a VT.
- A polkit agent in a nested session can receive real system auth prompts.
  Never type into or answer an authentication dialog.
- Full scene: the Ekkisuland repo's `x11-session/bin/ekkisux11-dev` +
  `x11-session/acceptance/run.py all` (and `--screens 2` for scene 7).

## Style

- Rust 2021, `x11rb` 0.14, no new dependencies without a reason (the offline
  cache has no `cc` crate; `build.rs` calls `cc`/`ar` directly).
- C11, `-Wall -Wextra` clean, Xlib + epoxy only.
- Comments explain *why* (protocol quirks, races), not what.
- X requests that may race a dying client ignore errors; log the rest.
