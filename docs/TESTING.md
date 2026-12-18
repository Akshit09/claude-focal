# Testing focal

Two commands decide whether a change is good. Both must end with `RESULT: PASS`.

```sh
scripts/check.sh
scripts/e2e.py
```

You need a Rust toolchain (1.88 or newer, with `clippy`) and Python 3.9 or newer. Nothing else has to be installed.

## scripts/check.sh: is the code sound?

It runs `scripts/remote-check.sh`, which prints one line per check:

| Check | What it proves |
|---|---|
| `tests` | The unit tests pass (`cargo test`). |
| `clippy` | No lint warnings, with warnings treated as errors. |
| `coverage` | At least 90% of the lines of non-test code are run by the tests. Needs `cargo-llvm-cov`; without it this is a `WARN`, not a failure. |
| release build | The optimized binary builds for this machine. On Linux, the macOS binary is also cross-built if `cargo-zigbuild` and the `aarch64-apple-darwin` target are installed; otherwise that line says `SKIP`. |
| end to end | The whole sandbox suite (`scripts/e2e.py`, below) passes against the binary that was just built. A failed or skipped sandbox check fails the run. |
| `budget …` | Binary size, number of direct libraries, lines of non-test code and number of settings are within their limits (see [CONTRIBUTING.md](../CONTRIBUTING.md)). Over the limit is a `WARN`. |

`PASS` and `SKIP` lines are fine, a `WARN` is allowed but must be explained in the pull request, and a `FAIL` fails the run. The built binaries are copied to `target/dist/` (`focal-macos`, `focal-linux`), and the logs of each step are in `out/`.

Continuous integration runs the same script on Linux and on macOS for every push to the default branch and every pull request, and again before a release is drafted (see "Releasing" in [CONTRIBUTING.md](../CONTRIBUTING.md)).

**No Rust toolchain on this machine?** Set `FOCAL_REMOTE_CHECK` to a command of your own that copies the tree to a machine that has one, runs `bash scripts/remote-check.sh` there, prints its output, copies its `out/` folder back to `./out`, and exits with its exit code. `scripts/check.sh` then runs that command instead.

## scripts/e2e.py: does the real program behave?

```sh
scripts/e2e.py                      # tests target/dist/focal-macos or focal-linux
scripts/e2e.py path/to/focal        # tests another binary
scripts/e2e.py --only park          # only the checks whose name contains "park"
scripts/e2e.py --keep               # keep the sandbox folder afterwards, to look inside
```

It runs the real binary in a sandbox:

- a throwaway Claude Code folder with generated session files and transcripts;
- stand-in "sessions": plain `sleep` processes that the script starts itself;
- fake `claude`, `tmux` and `rex` commands that only write down what they were asked to do;
- a pseudo-terminal, so the screen itself is used with real key presses.

Nothing real is touched: not your `~/.claude`, not your sessions, no tokens. The checks prove, among other things, that park stops exactly the session's own processes and records it first; that a reused process ID is never signalled; that close only closes a pane that was just Claude; that resume issues the right command in tmux, in Rex and in a plain terminal; that no model is called unless asked; that two focal windows keep each other's edits; that `focal doctor` never fails on a clean machine; that `install.sh` verifies its download and installs by renaming; that opening an artifact asks the system's opener for the right thing; and that idle memory and start time are within budget.

**On a CI runner** (the environment variable `CI` is set, as GitHub does) the machine is shared and slow, so the wall-clock limits (a key answered within 0.15 s while a huge transcript is being read, `focal ls` within 0.15 s after an append) are reported as `WARN` lines instead of failures, and `FOCAL_E2E_LARGE_MB` may shrink the huge transcript from 400 MB to as little as 100 MB. The memory limits fail everywhere. On your own machine nothing is relaxed. `scripts/remote-check.sh` shows the suite's `WARN` lines as warnings of its own; they do not fail the gate, while any `FAIL` or `SKIP` in the suite does.

A check that cannot run on a platform is reported as `SKIP` and the result becomes `PASS-PARTIAL`, which `scripts/check.sh` treats as a failure.

## Adding a sandbox check

Write a function in `scripts/e2e.py` whose name starts with `check_`. It gets the sandbox, and fails by raising `AssertionError`.

```python
def check_parking_twice_is_refused(sb):
    p, kids = sb.live_session("twice-park-1", "Parked twice")   # a stand-in session with two child processes
    assert sb.ok("park", "twice-park-1").startswith("parked")   # runs `focal park …`, expects exit code 0
    assert gone([p.pid, *kids]), "the session and its children are stopped"
    assert "not running" in sb.refused("park", "twice-park-1")  # expects exit code 1, returns what focal said
```

Useful pieces: `sb.live_session(id, title, status="idle", idle_hours=5)` starts a stand-in session; `sb.transcript(id, title, ask)` writes a past one; `sb.ok(...)` and `sb.refused(...)` run a focal command; `sb.sessions()` is `focal ls --json` by id; `sb.table()` is what focal saved; `sb.config(text)` writes a settings file; `_drive(sb, steps)` uses the screen. Pass `**IN_TMUX` or `**PLAIN` to run as if inside tmux or a plain terminal (the default is Rex).

Each check must use session ids of its own, clean up what it changes in the sandbox (settings especially), and signal nothing it did not start.

## Adding a unit test

Unit tests live beside the code they test, in `src/<module>_tests.rs`. `src/test_support.rs` has helpers for a sandbox folder and fake commands. Run one with `cargo test name_of_the_test`.
