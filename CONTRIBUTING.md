# Contributing to focal

focal is kept like a bonsai: one small tree, shaped on purpose. A change is welcome when it makes the one job better, and every addition is weighed against what could be cut instead.

## The one job

Help someone who runs many Claude Code sessions see what each one is, what it produced and what it costs in memory, then park, close or resume it.

focal will not become an agent launcher or orchestrator, and it will not get a GUI, web or mobile app. Support for other agent tools and cost tracking are not planned.

## Budgets

`scripts/check.sh` measures these on every run and prints a `WARN` line when one is exceeded. A change that trips a warning must either cut something else or say why the growth is worth it.

| Measure | Limit | Checked by |
|---|---|---|
| Release binary (macOS) | 1.2 MB | `scripts/check.sh` |
| Direct libraries | 6 | `scripts/check.sh` |
| Non-test code | 5,000 lines | `scripts/check.sh` |
| Settings in the config file | 14 | `scripts/check.sh` |
| Line coverage of non-test code | at least 90% | `scripts/check.sh` |
| Memory with the screen open and idle | 8 MB | `scripts/e2e.py` |
| Start time | 50 ms | `scripts/e2e.py` |

No source file over 800 lines. No new library without a reason written in the pull request: what it replaces, and what it adds to the binary.

## How to make a change

1. **Tests first.** Write the failing unit test (`src/*_tests.rs`) or sandbox check (`scripts/e2e.py`) that defines "done", then the code.
2. **Both scripts must pass**: `scripts/check.sh` and `scripts/e2e.py` must each end with `RESULT: PASS`. [docs/TESTING.md](docs/TESTING.md) explains them. Fix the code, not the test, unless the test is wrong, and say so if it is.
3. Update `README.md` where behaviour changed, and add a line to `CHANGELOG.md`.
4. Small commits with conventional messages (`fix:`, `feat:`, `refactor:`, `test:`, `docs:`, `ci:`, `chore:`).

## Safety rules

focal stops other people's processes, so these are not negotiable:

- Never signal a process without first checking its identity: process ID **and** start time. A reused process ID must never be touched.
- Record the change (parked, closed) before stopping anything. If the record cannot be saved, stop nothing.
- Re-read the running processes at the moment the user confirms. Never act on what was on the screen earlier.
- Never write to Claude Code's folder (`~/.claude`).
- Never call a model unless the user asked for it or turned it on in the settings.
- Tests and sandbox checks start their own stand-in processes and signal only those. They never read or write the real `~/.claude`, `~/.config/focal` or `~/.cache/focal`.

Every one of these has a test or a sandbox check. A change that touches stopping, resuming or closing needs one too.

## Releasing

1. On the default branch, set the version in `Cargo.toml`, add a `## <version>` section to `CHANGELOG.md`, and wait for a green `ci` run.
2. Tag that commit `v<version>` and push the tag. A tag on any other branch, or one that does not match `Cargo.toml`, is refused.
3. The `release` workflow runs the whole gate on Linux and macOS, builds the four binaries, runs the ones its runners can run (and the sandbox suite against the static x86_64 Linux one), and creates a **draft** release. Nothing is public yet.
4. Try the draft. Download it and point the installer at the folder:

   ```sh
   gh release download v<version> --dir /tmp/focal-rel/download/v<version>
   FOCAL_BASE_URL=file:///tmp/focal-rel FOCAL_INSTALL_DIR=/tmp/focal-try sh install.sh <version>
   /tmp/focal-try/focal doctor
   ```

5. Publish the draft (`gh release edit v<version> --draft=false`, or the button on the release page).

GitHub's "latest release" is the most recent release that is neither a draft nor a pre-release, so `install.sh` keeps installing the previous version until step 5, and a draft's files cannot be downloaded by anyone else.

## Reporting a problem

Open an issue with the output of `focal doctor`, your terminal (tmux, Rex or other), and what you expected to happen.
