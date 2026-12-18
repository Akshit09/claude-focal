# focal

focal is a small terminal app that shows every Claude Code session on your machine, grouped by the piece of work it belongs to: what each one was asked, what it produced, and how much memory it is using. It is for people who run many Claude Code sessions at once and want to stop the idle ones without losing track of them, then pick any of them up again later.

```
 focal   ● 4 running  ⏸ 1 parked   💤 2 idle ≥4h · Z to park · frees 610M      Claude 1.4G │ Mac free 38%
status     session / aim                 idle  RAM    folder      note / summary
▾ Invoice export (2 running, 0 parked, 0 past · 730M) · active · customers can download their invoices
○ idle     Add CSV export to invoices    6m    420M   shop-api    waiting for review   [open] [park] [close] [info]
💤 idle    Fix flaky checkout test       6h    310M   shop-api                         [open] [park] [close] [info]
▾ Docs 2.0 (1 running, 1 parked, 0 past · 380M) · active
● busy     Rewrite the install guide     1s    380M   docs-site                        [open] [park] [close] [info]
⏸ parked   Draft the 2.0 release notes   20h   -      docs-site                        [resume] [close] [info]
▾ Unassigned (1 running, 0 parked, 0 past · 300M)
💤 idle    Try a faster JSON parser      1d    300M   scratch                          [open] [park] [close] [info]

↑↓ move  ⏎ info  o open  p park  c close  r resume  a assign  n notes  s summary  / search  ? help
```

- **Park** stops a session and its MCP servers and frees their memory. The session stays in the list and can be resumed.
- **Close** is for finished work. The session is stopped and greyed out, and leaves the list after 7 days. Search still finds it.
- **Resume** reopens a session where it stopped (`claude --resume`).
- **Details** (⏎) show what was asked, the latest request, where Claude left off, your notes, and what the session produced: files, commits, pull requests, published pages.
- **Search** (`/`) covers every session you have ever had, by prompt, note, project or artifact.

focal is one file of about 1 MB and uses about 5 MB of memory while open. It runs on macOS and Linux.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/Akshit09/claude-focal/main/install.sh | sh
```

This downloads the build for your machine from the latest release, checks it against the release's SHA-256 list, and puts `focal` in `~/.local/bin`. It does not use `sudo`. To install somewhere else, set `FOCAL_INSTALL_DIR`. To install a particular version, add `-s -- 0.5.0` after `sh`. You can read [install.sh](install.sh) first; it is short.

To build it yourself you need Rust 1.88 or newer:

```sh
git clone https://github.com/Akshit09/claude-focal
cd claude-focal
cargo build --release --locked
mkdir -p ~/.local/bin && cp target/release/focal ~/.local/bin/focal.new && mv -f ~/.local/bin/focal.new ~/.local/bin/focal
```

The package is called `claude-focal`; the command is `focal`.

## Quick start

1. Run `focal doctor`. It prints one line per check and tells you whether focal can see Claude Code on this machine.
2. Run `focal`. Your running sessions are listed. Move with ↑ and ↓, and press ⏎ on a session to see what it is.
3. Press `p` on an idle session to park it. Its memory is freed and the row stays, marked parked.
4. Press `r` on a parked session to resume it.
5. Press `N` to create a project, then `a` on a session to put it in one.
6. Press `/` and type a few words to find an old session. Press `?` for all keys, `q` to leave.

The same actions work from a shell or a script:

```sh
focal ls                 # running and parked sessions
focal ls --json          # every known session, for scripts
focal search pr 135      # search all sessions
focal park SESSION       # also: close, resume, open, card
```

`SESSION` is a session id, its first characters, or words from its name if they match only one session.

## Keys

| Key | Action |
|---|---|
| ⏎ | details of a session; open a project; open an artifact |
| o | open: jump to the session's pane if it is running (tmux, Rex), otherwise resume it |
| p | park |
| c | close: the work is done |
| r | resume |
| a | assign to a project (a suggested project is listed first) |
| N | new project |
| e | edit the session's aim (the one line that names it) |
| n | notes, in `$EDITOR` |
| s | write the AI handoff card (the only key that calls a model) |
| Z | park every session marked 💤 |
| / | search |
| P | open the session's project |
| g, R, t, n, X | inside a project: edit its goal, rename it, mark it done or active, notes, delete it |
| q, esc | back, or quit |

The mouse works too: rows and the buttons at the end of each row can be clicked.

A project marked done stays in the list while it still has sessions in the list, then leaves it. To get back to it, find one of its sessions with `/`, open it, and press `P`. Pressing `t` there makes the project active again.

## Settings

Settings are optional. `focal config` shows what is in effect, and `focal config --init` writes `~/.config/focal/config.toml` with every default and a comment for each. A mistake in the file stops focal with a message that names the line; it never falls back silently. The same goes for the one environment variable that overrides it, `FOCAL_PARK_AFTER`.

```toml
[cards]
enabled = true        # false: never call a model
on_open = false       # true: also write a card when a session's details are opened
on_park = false       # true: also write a card when a session is parked
model = "haiku"       # any model `claude --model` accepts
# command = "ollama run qwen2.5"   # or any program: digest on standard input, card on standard output
timeout_secs = 120
max_parallel = 1

[park]
suggest_after = "4h"  # idle time before a session is marked 💤

[terminal]
kind = "auto"         # or "tmux", "rex", "plain"
```

**Token cost.** focal calls a model for one thing only: the handoff card, three lines saying what a session was doing, its state and the next step. By default a card is written only when you ask (`s`, or `focal card SESSION`). One card through Claude is about 11,000 input tokens, most of it Claude Code's own fixed overhead; on Haiku that is roughly $0.002. Set `enabled = false` to never call a model, or set `command` to a local model to spend no tokens. Everything else in focal, including the "At a glance" summary in a session's details, is read from files on your disk and costs nothing.

## Terminals

focal works in any terminal. In tmux and in the Rex terminal it can also open and close panes.

| | tmux | Rex | any other terminal |
|---|---|---|---|
| park | stops the session; panes are left alone | the same | the same |
| close | stops the session; closes its pane if that pane was only running Claude | the same | stops the session |
| resume | opens a new tmux window in the session's folder | opens a new Rex window | prints the command to run, for example `cd -- ~/code/app && claude --resume 0b6f…`, and starts nothing |
| open | switches to the session's pane | focuses the session's pane | says where the session is running |

- If you typed `claude` in a shell, close stops Claude and leaves that shell and its scrollback alone. The confirm dialog says which will happen.
- focal never switches to or closes its own pane.
- Resume refuses to start the same session twice within 30 seconds, so two key presses cannot put two Claudes on one transcript.
- focal chooses tmux when `TMUX` is set, then Rex when `REX_BLOCK` is set, then plain. Set `kind` under `[terminal]` to override.

## Safety and privacy

- focal **reads** Claude Code's folder (`~/.claude`, or `CLAUDE_CONFIG_DIR`) and never writes there.
- Its own data is in two places, both readable only by you. `~/.config/focal/` holds your projects, notes, cards and which sessions are parked or closed. `~/.cache/focal/index.json` is a cache and is safe to delete. Beside it, `~/.cache/focal/notes/` holds any note that could not be saved, so look inside before you delete that folder.
- **Nothing leaves your machine unless you ask for a handoff card.** focal has no network code, no telemetry and no update check. When you ask for a card, focal runs `claude -p` (or the command you configured) and gives it a short digest of that one session: its title, folder, git branch, your first request, your recent requests, the names of up to 25 artifacts, and the end of Claude's last reply. Where that goes is decided by your Claude Code setup. Apart from `claude` itself (to resume a session, and to ask its version in `focal doctor`), the only programs focal starts are your editor for notes, `tmux` or `rex` for panes, and your system's opener (`open` on macOS, `xdg-open` on Linux) when you open an artifact.
- Before any process is stopped, it is identified by its process ID and its start time. A process ID that has been reused by another program is never signalled.
- A session is recorded as parked or closed before it is stopped. If that cannot be saved, the session is left running.
- Only idle sessions can be parked or closed, and the confirm dialog names the child processes that will stop with it.
- Notes you type are never lost: if they cannot be saved, they are kept in a private file under `~/.cache/focal/notes/` and focal shows its path. focal does not clean those files up.

## Platforms and known limits

- **macOS** (Apple silicon and Intel) and **Linux** (x86_64 and arm64; the Linux builds are static and run on any distribution, WSL included). There is no native Windows build.
- The Intel macOS build is **not tested on Intel hardware**, and the arm64 Linux build has not been run on an arm64 machine by the project. Both are built from the same code as the tested ones; please report what you find.
- On Linux the memory shown is proportional memory plus swap (`Pss` + `SwapPss`), read from `/proc`.
- On Linux, if the system clock is stepped while sessions are running, they can show as past until focal is restarted. Nothing is signalled wrongly.
- focal reads Claude Code's session files, whose format is not documented and can change with a Claude Code update. When that happens focal says so in a red line and in `focal doctor`, instead of showing an empty list.
- Only tmux and Rex panes can be opened and closed. In other terminals, resume prints the command.
- Opening an artifact from a session's details uses `open` on macOS (a file is shown in Finder) and `xdg-open` on Linux (a file's folder is opened). Without `xdg-open`, focal says so and opens nothing.
- Sessions on other machines are not shown.

## What focal is not

- **Not an orchestrator.** It does not start agents, give them tasks or manage worktrees. It manages sessions you started yourself.
- **Not a GUI.** There is no web, desktop or mobile app, and none is planned.
- It does not track cost or usage, and it does not manage other agent tools.

## Troubleshooting

Run `focal doctor`. It checks that Claude Code's folder can be read, that its session files match running processes, that the `claude` command is there, which terminal was detected, and that focal's own files are usable and private.

```
PASS  focal 0.5.0 on macos
PASS  Claude Code home: ~/.claude (12 session files, 340 transcripts)
PASS  sessions: 9 running; 2 ended; 1 whose process ID now belongs to another program
PASS  claude command: ~/.local/bin/claude (2.1.0 (Claude Code))
PASS  terminal: tmux (focal's own pane: %3): resume, open and close use its windows and panes
PASS  settings: defaults (no file at ~/.config/focal/config.toml; `focal config --init` writes one)
PASS  table: ~/.config/focal/store.json (readable only by you)
PASS  cache: ~/.cache/focal/index.json (readable only by you)
```

(Shortened: the real output shows full paths.) A `WARN` limits focal without stopping it, for example when Claude Code is installed but has never been run. A `FAIL` names what is broken and how to fix it, and makes the command exit with 1. Please include this output when you report a problem.

Environment variables: `FOCAL_PARK_AFTER=4h` overrides `suggest_after` in the settings file (a value that is not a duration such as `30m`, `4h` or `2d` is an error); `FOCAL_CONFIG`, `FOCAL_STORE` and `FOCAL_INDEX` move focal's files; `FOCAL_CLAUDE`, `FOCAL_TMUX` and `FOCAL_REX` name the commands to use.

## Development

Two commands decide whether a change is good:

```sh
scripts/check.sh     # tests, lint, coverage, release build, sandbox suite, size budgets
scripts/e2e.py       # the real binary in a sandbox: stand-in processes, fake claude, tmux and rex
```

[docs/TESTING.md](docs/TESTING.md) explains what each one proves. [CONTRIBUTING.md](CONTRIBUTING.md) has the rules for changes; the short version is that focal does one job and stays small. Changes are listed in [CHANGELOG.md](CHANGELOG.md).

## License

MIT. See [LICENSE](LICENSE).
