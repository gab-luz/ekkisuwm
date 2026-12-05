# TODO

What ekkisuwm still needs to become a full 1:1 alternative to Hyprland on
X11/XLibre. Three tracks: **implement** (features), **compatibility** (apps,
drivers, servers) and **optimize** (latency, GPU, power).

Priority: **P0** blocks daily driving · **P1** expected by Hyprland users ·
**P2** polish. Tick an item only when the behaviour was observed: nested in
Xephyr for logic, on a real X server for anything about timing, GPUs or games.

---

## 0. Verify on real hardware first (P0)

Xephyr runs llvmpipe in a window, so none of these have been measured yet.

- [ ] Real session on a VT with NVIDIA proprietary: vsync, no tearing, no
      flicker on TFP rebinds, idle GPU ≈ 0 %.
- [ ] Same on Mesa (AMD radeonsi, Intel iris).
- [ ] On an XLibre server build, not only Xorg.
- [ ] Frame-time and input-to-photon numbers for a workspace slide, a window
      open and a drag (`--verbose` frame stats + a 240 fps camera or `xinput`
      timestamps).
- [ ] Games end to end: a native Vulkan title, a Proton/DXVK title, a
      VKD3D-Proton title, Steam Big Picture, gamescope nested. Check
      unredirect engages, alt-tab out and back, resolution changes, and
      multi-monitor fullscreen.

## 1. Implement

### Config and IPC

- [ ] **P1** `monitor =` keyword: mode, position, scale, transform, disable;
      apply with RandR (enable x11rb `randr`), not Xinerama.
- [ ] **P1** `workspace =` rules: monitor binding, `default:true`, per-workspace
      gaps/border/rounding, persistent workspaces.
- [ ] **P1** Bind flags: `binde` (repeat), `bindl` (works when locked),
      `bindr` (on release), `bindn` (non-consuming), `unbind`, submaps
      (`submap = resize`).
- [x] **P1** `ekkisuctl`, a `hyprctl`-like CLI: `dispatch`, `keyword`,
      `reload`, `clients`, `monitors`, `workspaces`, `activewindow`,
      `activeworkspace`, `version`, `--batch`, `-j`.
- [ ] **P2** `ekkisuctl getoption`, `binds`, `layers`, `splash`; shell
      completions.
- [ ] **P1** Event socket like Hyprland's `socket2` (`openwindow`,
      `closewindow`, `workspace`, `activewindow`, `fullscreen`, …), next to
      the i3 `SUBSCRIBE` events.
- [ ] **P2** `source` globs, `$env` expansion inside values, error positions
      shown on screen (Hyprland's red error bar).

### Window rules

- [ ] **P1** `windowrulev2` fields: `pin`, `pseudo`, `nofocus`, `stayfocused`,
      `idleinhibit`, `minsize`, `maxsize`, `suppressevent`, `fullscreenstate`,
      `workspace N silent`, sizes in `%`.
- [ ] **P1** Matchers: `initialClass`, `initialTitle`, `floating:1`,
      `fullscreen:1`, `workspace:`, `onworkspace:`; real regex (today it is a
      subset).
- [ ] **P2** Dynamic rules re-applied when title/class change.

### Layouts and windows

- [ ] **P1** Pseudotiling (`pseudo` dispatcher).
- [ ] **P1** Window groups (tabbed) with a drawn group bar:
      `togglegroup`, `changegroupactive`, `moveintogroup`, `moveoutofgroup`.
- [ ] **P1** `pin` (sticky across workspaces), `_NET_WM_STATE_STICKY`.
- [x] **P1** Minimize/iconify: handle `WM_CHANGE_STATE` (IconicState) and
      `_NET_WM_STATE_HIDDEN` requests. Hyprland has no minimize, but X11 apps
      and games ask for it. Park the window and restore on activate.
- [x] **P1** `_NET_WM_STATE_ABOVE`, `_MAXIMIZED_VERT/HORZ` requests from
      clients, and windows that start maximized.
- [ ] **P2** `_NET_WM_STATE_BELOW` (keep under other floats).
- [x] **P1** Modal dialogs (`_NET_WM_STATE_MODAL`): stay above their parent,
      follow it across workspaces, centred on it, not on the output.
- [ ] **P2** Master layout options: `new_status`, `orientation`,
      `swapwithmaster`, `addmaster`/`removemaster`.
- [ ] **P2** `workspace_back_and_forth`, `focusurgentorlast`, `focuscurrentorlast`,
      `movecurrentworkspacetomonitor`, `swapactiveworkspaces`.
- [ ] **P2** Open new windows inside the special workspace while it is shown
      (today they go to the regular one).

### Compositor and decorations

- [ ] **P1** Animate and decorate override-redirect windows (menus, tooltips,
      notifications): fade in/out and a shadow. Today they are drawn as-is.
- [ ] **P1** Layer-style rules for docks/bars/notifications: blur behind the
      bar, `ignorezero`, per-class animation (`layers`, `fadeLayersIn/Out`).
- [ ] **P1** Honour the SHAPE extension (bounding shape) when drawing, so
      shaped windows (conky, xeyes, some launchers) are not drawn as boxes.
- [ ] **P1** Draw ghosts (closing windows) at their stacking position, not
      above everything.
- [ ] **P2** Shadow offset, inactive shadow colour, `blur:xray`,
      `blur:ignore_opacity`, `blur:popups`, `blur:special`.
- [ ] **P2** `borderangle` loop animation, `windows` styles `gnomed` and
      `slide <side>`, `workspaces slide` with a direction per bind.
- [ ] **P2** `_NET_WM_WINDOW_OPACITY` (picom-compatible per-window opacity).
- [ ] **P2** Built-in screenshot/region capture from the compositor's scene
      (exact, includes blur and rounding).

### Input

- [ ] **P1** Touchpad gestures via XInput2: 3-finger horizontal swipe =
      workspace slide that tracks the fingers (Hyprland's
      `gestures:workspace_swipe`), with momentum.
- [ ] **P1** `input { kb_layout, kb_variant, kb_options, repeat_rate,
      repeat_delay, sensitivity, accel_profile, natural_scroll }` applied via
      XKB and XInput device properties.
- [ ] **P1** Keybindings on non-US layouts and XKB group switching (keysym
      lookup only reads group 1 today).
- [ ] **P2** Cursor: theme and size (Xcursor), `inactive_timeout` hiding,
      resize cursors on edges, `cursor:warp_on_change_workspace`.
- [ ] **P2** Resize floating windows from any edge with the mouse, no modifier.

### Session

- [ ] **P1** Idle/lock integration: `idleinhibit` rules, DPMS, `xss-lock`
      friendly, `loginctl lock-session`.
- [ ] **P1** `.desktop` session file, `ekkisuland-session.target` for systemd
      user units, XDG autostart.
- [ ] **P2** `misc:focus_on_activate`, `new_window_takes_over_fullscreen`,
      `mouse_move_enables_dpms`, `key_press_enables_dpms`.

## 2. Compatibility

### Apps

- [x] **P0** GTK client-side decorations: read `_GTK_FRAME_EXTENTS` and tile
      the *visible* rect, not the shadow margin; skip our rounding/shadow when
      the client draws its own.
- [x] **P0** Java/AWT: set `_JAVA_AWT_WM_NONREPARENTING=1` in the session
      environment (we do not reparent).
- [ ] **P1** Test JetBrains IDEs and their popups.
- [ ] **P1** Chromium/Electron (Discord, VS Code, Slack): CSD, transparency,
      fullscreen video, screen sharing.
- [ ] **P1** Firefox: PiP floats and stays on top, fullscreen video, popups.
- [ ] **P1** Input methods (fcitx5, ibus) candidate windows positioned and on top.
- [ ] **P1** OBS / screen recorders: XComposite window capture of parked
      windows, full-screen capture while compositing.
- [ ] **P1** Wine/Proton: virtual desktop mode, games that minimize on focus
      loss, launchers with shaped or ARGB splash windows, multi-window games.
- [ ] **P2** LibreOffice, GIMP and Krita (many transient/utility windows),
      Zoom/Teams (sharing indicators, override-redirect toolbars).

### EWMH / ICCCM gaps

- [ ] **P1** `_NET_WM_SYNC_REQUEST` for tear-free interactive resize.
- [ ] **P1** `_NET_WM_PING`: detect hung clients, offer force-kill.
- [ ] **P1** `_NET_WM_USER_TIME` focus-stealing prevention.
- [ ] **P1** `_NET_MOVERESIZE_WINDOW`, `_NET_RESTACK_WINDOW`,
      `_NET_WM_FULLSCREEN_MONITORS`.
- [ ] **P2** `_NET_DESKTOP_NAMES`, `_NET_DESKTOP_VIEWPORT`,
      `_NET_SHOWING_DESKTOP`, `_NET_WM_ALLOWED_ACTIONS`.

### i3 IPC (for bars, rofi, scripts)

- [ ] **P1** Commands: `move`, `focus left|right|…`, `layout`, `split`,
      `fullscreen`, `scratchpad show`, `[criteria]` selectors.
- [ ] **P1** `window` and `workspace` events with `change` types
      (`new`, `close`, `focus`, `title`, `fullscreen_mode`, `move`).
- [ ] **P2** `GET_MARKS`, `GET_BAR_CONFIG`, `GET_BINDING_MODES`,
      `GET_CONFIG`, `SEND_TICK`, so polybar and i3status-rust work unmodified.

### Drivers and servers

- [ ] **P0** NVIDIA proprietary: TFP rebind behaviour, `__GL_MaxFramesAllowed=1`,
      `__GL_YIELD`, G-Sync while composited, fallback when
      `GLX_EXT_swap_control` is missing.
- [ ] **P1** Variable refresh rate: set `_VARIABLE_REFRESH` on the output window
      for Mesa, and only for fullscreen/unredirected games.
- [ ] **P1** Multi-monitor with different refresh rates: one GLX window swaps at
      one rate; choose the primary/fastest and document the limit, or move to
      per-output pacing.
- [ ] **P1** HiDPI: `Xft.dpi`, `GDK_SCALE`/`QT_SCALE_FACTOR` from `monitor =`
      scale, and scaled borders/rounding/gaps.
- [ ] **P2** Hybrid graphics (PRIME offload), GPU hotplug/reset
      (`GL_ARB_robustness`), suspend/resume without a black screen.
- [ ] **P2** Older GL (2.1/GLES) fallback, and plain `--no-compositor` parity
      for very old hardware.

## 3. Optimize

### Rendering

- [x] **P0** Partial repaint: damage from window content, geometry, item
      changes and stacking; scissored redraw into the persistent scene FBO
      (so buffer age is not needed); no swap at all when nothing changed.
      `EKC_NO_PARTIAL=1` turns it off; `forcerendererreload` repaints all.
- [x] **P0** Occlusion culling: skip windows (and the wallpaper) fully
      covered by an opaque window within the damaged area.
- [x] **P1** Blur cache for tiles (`blur:new_optimizations`, `blur:xray`):
      tiled glass samples a blurred wallpaper rebuilt only when it changes.
- [ ] **P2** Live blur for floats: blur only damaged regions instead of
      growing the damage to the whole blurred area.
- [ ] **P1** Shadows as a cached 9-slice texture per (radius, range, power)
      instead of per-pixel SDF math every frame.
- [ ] **P1** Shader variants per mode instead of one shader with branches.
- [x] **P1** `item_for` in `compositor.c` is a linear search per window
      (O(windows × items)): sort the items by xid, or pass indices.
- [ ] **P2** EGL + DRI3/dmabuf import (zero-copy) instead of GLX TFP on Mesa.
- [ ] **P2** Per-output render targets on multi-monitor setups.

### Latency and pacing

- [ ] **P0** Measure, then minimise, input-to-photon latency: frame scheduling
      right after vblank (`GLX_OML_sync_control` /
      `GLX_INTEL_swap_event`), never more than one frame queued.
- [ ] **P1** Unredirect more often: any single opaque window covering an
      output, not only focused fullscreen ones.
- [ ] **P1** Drag/resize: use the motion event coordinates instead of a
      `QueryPointer` round trip per frame.

### X round trips and CPU

- [ ] **P1** Pipeline property requests in `adopt` (send all cookies, then
      read replies) instead of one round trip per property.
- [x] **P1** Cache the keyboard mapping: `keycode_for` fetches the full
      mapping for every bind on every grab.
- [x] **P1** Reuse the per-frame `Vec<Item>` instead of allocating each frame.
- [ ] **P2** Coalesce damage and configure events per frame.

### Power

- [x] **P1** True zero wakeups when idle: replace the 1 s config `mtime`
      poll with `inotify` (today `poll(2)` times out every second).
- [ ] **P2** Drop to the slowest refresh / stop rendering when the screen
      is blanked (DPMS off) or locked.

## 4. Quality, testing and packaging

- [x] **P0** CI on GitHub Actions: `cargo build`, `cargo test`,
      `cargo clippy -D warnings`, C built with `-Werror`.
- [ ] **P1** Headless end-to-end tests in CI (Xvfb hosting Xephyr, llvmpipe),
      with the acceptance scenes moved into this repo.
- [ ] **P1** Golden-screenshot tests for decorations (rounding, border
      gradient, shadow, blur) with a tolerance.
- [ ] **P1** Fuzz the config parser (`cargo fuzz`).
- [ ] **P1** Split `src/main.rs` (≈3200 lines) into modules: `manage`,
      `focus`, `workspace`, `input`, `draw`, `ewmh`.
- [x] **P1** Prebuilt `.deb` for Debian 12/13 and Devuan 5/6
      (`scripts/package-deb.sh`, tested by installing in each).
- [ ] **P1** Release workflow: build the `.deb` on a tag and attach it.
- [ ] **P2** Packages: AUR `PKGBUILD`, Nix flake; a man page
      (`ekkisuwm(1)`, `ekkisuwm.conf(5)`); shell completions.
- [ ] **P2** Real screenshots and a short demo video in the README (from a
      real session, not Xephyr).
- [ ] **P2** A migration tool: `ekkisuwm --import-hyprland ~/.config/hypr/hyprland.conf`
      that copies supported keys and comments out the rest.
