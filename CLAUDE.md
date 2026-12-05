# CLAUDE.md

@AGENTS.md

## Claude Code specifics

- `AGENTS.md` (imported above) is the source of truth for layout, commands,
  hard rules and invariants. Keep both files consistent: put shared rules in
  `AGENTS.md`, and only Claude Code–specific notes here.
- Use the scratchpad for screenshots, test configs and logs, never the repo.
- Before claiming a visual change works, take a Xephyr screenshot and look at
  it with the Read tool.
- Long-running nested sessions: start them with `run_in_background`, record
  the PIDs you started, and stop only those.
- The permission classifier may deny killing or restarting processes; do not
  work around a denial, ask the user.
- After editing `csrc/`, check `cargo build --release` output for C warnings
  too (they come from `build.rs`).
- Commit messages end with the attribution line the harness provides; commit
  or push only when the user asks.
