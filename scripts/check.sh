#!/usr/bin/env bash
# Code-quality gate: tests, lint, coverage, release builds, the sandbox suite, budgets.
#   scripts/check.sh
# With a Rust toolchain here, it runs scripts/remote-check.sh in place. Without one, set
# FOCAL_REMOTE_CHECK to a command that copies this tree to a machine that has one, runs
# `bash scripts/remote-check.sh` there, prints what it printed, brings its out/ folder back to
# ./out and exits with its exit code. Either way the built binaries end up in target/dist/, where
# scripts/e2e.py looks for them. Exit code 0 = PASS (warnings allowed), 1 = FAIL.
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1
DIST=target/dist
mkdir -p "$DIST"
# Never let a binary from an earlier run stand in for this one.
rm -f "$DIST"/focal-* && rm -rf out

if command -v cargo >/dev/null 2>&1; then
  bash scripts/remote-check.sh
  rc=$?
else
  [ -n "${FOCAL_REMOTE_CHECK:-}" ] || { echo "FAIL  no Rust toolchain here: install one (https://rustup.rs), or set FOCAL_REMOTE_CHECK (see docs/TESTING.md)"; exit 1; }
  sh -c "$FOCAL_REMOTE_CHECK"
  rc=$?
fi
for f in out/focal-*; do
  # Rename into place (never overwrite a binary that may be running: macOS kills it).
  [ -f "$f" ] && cp "$f" "$DIST/.new" && chmod +x "$DIST/.new" && mv -f "$DIST/.new" "$DIST/$(basename "$f")"
done
if [ $rc -eq 0 ] && ! ls "$DIST"/focal-* >/dev/null 2>&1; then
  echo "FAIL  the checks passed but no binary came back; target/dist/ is empty on purpose"
  exit 1
fi
exit $rc
