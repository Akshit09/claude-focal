# Changelog

## 0.5.0

The first public release.

- One screen that lists every Claude Code session on the machine, grouped by project, with its state, idle time and real memory use (MCP servers included).
- Park (stop a session and free its memory, keep it resumable), close (the work is done), resume and open.
- Details for each session, read from its transcript at no cost: what was asked, the latest request, where Claude left off, and what it produced (files, commits, pull requests, published pages). An artifact can be opened from there, on macOS (`open`) and on Linux (`xdg-open`).
- Your own notes and a one-line aim for each session; projects with a goal and notes.
- An optional AI handoff card (What / State / Next), written only when you ask for it. It can use any Claude model or a local program.
- Search across every session ever run, by prompt, note, project or artifact.
- Works in any terminal. In tmux and Rex it also opens, focuses and closes panes.
- The same actions as commands for scripts: `focal ls [--json]`, `search`, `park`, `close`, `resume`, `open`, `card`.
- `focal doctor` checks that focal can do its job on this machine.
- macOS (Apple silicon and Intel) and Linux (x86_64 and arm64, static binaries), with a one-line installer that verifies checksums.

Known status of the builds: the Apple-silicon macOS and x86_64 Linux builds are tested. The Intel macOS build is **not tested on Intel hardware**, and the arm64 Linux build has not been run on an arm64 machine. Reports are welcome.
