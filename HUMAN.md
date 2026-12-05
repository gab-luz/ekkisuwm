<div align="center">
<img src="assets/logo.svg" width="96" alt="">

# HUMAN.md

*A guide for the people who use, test and build ekkisuwm.*

</div>

`AGENTS.md` tells AI coding agents how to work here. This file is for you.

## In one minute

ekkisuwm is the piece of Ekkisuland that puts windows on your screen. It
tiles them like Hyprland does, draws them with rounded corners, borders,
shadows and blur, and animates every change. It runs on ordinary X11 and on
XLibre, so it works on machines and drivers where Wayland is not an option,
and it steps aside when you launch a game.

## Trying it without risking your desktop

You don't have to log out. Xephyr runs a small X server inside a window:

```sh
sudo apt install xserver-xephyr        # Debian/Ubuntu
cargo build --release
Xephyr :90 -screen 1600x900 -ac -br -noreset &
DISPLAY=:90 ./target/release/ekkisuwm &
DISPLAY=:90 xterm &
```

Click into the Xephyr window, then try `Super+Return`, `Super+1…9`,
`Super+S`, and `Super`+drag. Close the Xephyr window to end it.

Two things to know:

- Xephyr draws with the CPU, so animations there can look slower than they
  will be on your GPU.
- While the Xephyr window has focus, your keyboard goes into it. A held Shift
  or Num Lock carries over too.

When you're ready for the real thing, use a spare console
(`Ctrl+Alt+F3`), log in, and run `startx` with ekkisuwm (see the README). Your
normal desktop on the first console keeps running.

## Making it yours

Your settings live in `~/.config/ekkisuwm/ekkisuwm.conf`.

ekkisuwm writes this file with the defaults the first time it starts. Save
the file and ekkisuwm picks up the change at once. If something looks wrong,
`ekkisuwm --check-config` points at the line.

To try a value without editing the file, use `ekkisuctl` (the `hyprctl` of
ekkisuwm): `ekkisuctl keyword general:gaps_out 30`. It lasts until the next
reload. `ekkisuctl clients` lists your windows, `ekkisuctl --help` shows the
rest. If you've used
Hyprland, your `general`, `decoration`, `animations`, `bind` and
`windowrulev2` lines will mostly just work.

The one surprise: `#` starts a comment, even in the middle of a line. Write
terminal colours as `rgb:13/13/17` instead of `#131317`.

## When something goes wrong

- **The screen froze or went black:** switch to another console
  (`Ctrl+Alt+F2`) and stop it with `pkill -x ekkisuwm`, or press
  `Super+Shift+E` if the keyboard still answers.
- **A game stutters or tears:** check whether it is fullscreen. ekkisuwm only
  hands the screen directly to the game in fullscreen. A window rule with
  `immediate` helps for borderless games.
- **Animations feel too much:** `Super+Shift+M` turns reduced motion on and
  off, and `ekkisu { reduced_motion = true }` makes it permanent.

## Reporting a bug

Please include:

1. what you did, what you expected, what happened;
2. the output of `ekkisuwm --verbose` around the moment it happened;
3. your config (or "default");
4. your GPU and driver, and whether it was in Xephyr or a real session;
5. a screenshot or a short recording if it is visual.

## Contributing code

- Build and test: `cargo build --release && cargo test --release`. Both must
  be clean, with no warnings.
- Look at the result. For anything visual, try it in Xephyr and include a
  screenshot in your pull request.
- Read the "Invariants" in `AGENTS.md` before touching `main.rs` or
  `csrc/compositor.c`. They are short, and each one exists because breaking it
  caused a real bug.
- Keep the i3 IPC compatible. The Ekkisuland bar depends on it.

## Working with AI agents here

AI agents work on this code too, guided by `AGENTS.md` and `CLAUDE.md`. They
are not allowed to run anything on your live session, to commit or push
without being asked, or to put personal data anywhere. If an agent
breaks one of those rules, treat it as a bug and tell us.

## Credits

Hyprland set the bar for how tiling should feel, and its configuration
language is reused here for familiarity. ekkisuwm is an independent
implementation for X11 and is not affiliated with Hyprland. The visual
language follows Caelestia and Material 3, as in the rest of Ekkisuland.
