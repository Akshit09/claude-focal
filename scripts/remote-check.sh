#!/usr/bin/env bash
# The checks themselves: tests, lint, coverage, release builds, the sandbox suite, budgets. Runs
# wherever a Rust toolchain is (a laptop, a build machine, CI); scripts/check.sh is the front door.
# Prints one line per check (PASS / WARN / FAIL, or SKIP for a build this machine cannot make) and
# a final RESULT line. Exit code: 0 when nothing failed (warnings are allowed), 1 otherwise.
set -uo pipefail
cd "$(dirname "$0")/.."
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
export PATH="$HOME/.local/bin:$PATH"
: "${CARGO_TARGET_DIR:=$PWD/target}"
export CARGO_TARGET_DIR
MAC_TARGET=aarch64-apple-darwin
OUT=out
mkdir -p "$OUT"
# Never let a binary from an earlier run be measured or tested in place of this one.
rm -f "$OUT"/focal-*
fails=0
warns=0

pass() { echo "PASS  $1"; }
skip() { echo "SKIP  $1"; }
warn() { echo "WARN  $1"; warns=$((warns + 1)); }
fail() { echo "FAIL  $1"; fails=$((fails + 1)); }

# --- tests -------------------------------------------------------------------------------------
if cargo test --locked >"$OUT/test.log" 2>&1; then
  pass "tests: $(grep -E '^test result' "$OUT/test.log" | head -1 | sed 's/test result: ok. //; s/;.*//')"
else
  fail "tests (see below)"
  grep -E '^error|^test .* FAILED|panicked|^---- |left:|right:' "$OUT/test.log" | head -40
fi

# --- lint --------------------------------------------------------------------------------------
if cargo clippy --locked --all-targets -- -D warnings >"$OUT/clippy.log" 2>&1; then
  pass "clippy: no warnings"
else
  fail "clippy (see below)"
  grep -E '^(warning|error)' -A6 "$OUT/clippy.log" | head -40
fi
# Code that only exists on the other system is linted too, where its target is installed.
if [ "$(uname -s)" = Linux ] && rustup target list --installed 2>/dev/null | grep -qx "$MAC_TARGET"; then
  if cargo clippy --locked --all-targets --target "$MAC_TARGET" -- -D warnings >"$OUT/clippy-mac.log" 2>&1; then
    pass "clippy for macOS code: no warnings"
  else
    fail "clippy for macOS code (see below)"
    grep -E '^(warning|error)' -A6 "$OUT/clippy-mac.log" | head -40
  fi
fi

# --- coverage (budget: warn below 90% of lines) ------------------------------------------------
if command -v cargo-llvm-cov >/dev/null 2>&1; then
  # Test files are left out: counting them (always ~100% executed) would flatter the number.
  measure_cov() {
    cargo llvm-cov --locked --summary-only --ignore-filename-regex '(_tests|test_support)\.rs$' 2>"$OUT/cov.log" | awk '/^TOTAL/ {gsub("%","",$10); print $10}'
  }
  cov=$(measure_cov)
  # The first report after a rebuild sometimes comes back empty although every test passed;
  # one retry settles it. The tool's own messages are kept in out/cov.log.
  [ -z "$cov" ] && cov=$(measure_cov)
  if [ -z "$cov" ]; then
    warn "coverage: could not be measured"
  elif awk "BEGIN{exit !($cov >= 90)}"; then
    pass "coverage: ${cov}% of lines"
  else
    warn "coverage: ${cov}% of lines (budget: 90%)"
  fi
else
  warn "coverage: cargo-llvm-cov not installed"
fi

# --- release builds, and the sandbox suite against the one built for this machine ----------------
OS=$(uname -s)
# The real binary, end to end, in the sandbox. Anything short of a full pass (a failed or a
# skipped check) fails the run.
e2e() { # platform name, binary
  local log="$OUT/e2e-$(echo "$1" | tr 'A-Z' 'a-z').log" result
  python3 scripts/e2e.py "$2" >"$log" 2>&1
  result=$(grep -E '^RESULT:' "$log" | tail -1)
  case "$result" in
    "RESULT: PASS ("*) pass "$1 end to end: ${result#RESULT: PASS }, $(grep -E '^PASS  screen' "$log" | sed 's/.*(\(.*\))/\1/')" ;;
    *) fail "$1 end to end: ${result:-no result} (see below)" && grep -E '^(FAIL|SKIP)' "$log" | head -20 ;;
  esac
  while IFS= read -r line; do warn "$1 end to end: ${line#WARN  }"; done < <(grep -E '^WARN' "$log")
}
if [ "$OS" = Darwin ]; then
  if cargo build -q --locked --release 2>"$OUT/build-mac.log" && cp "$CARGO_TARGET_DIR/release/focal" "$OUT/focal-macos"; then
    pass "macOS release build"
    e2e macOS "$OUT/focal-macos"
  else
    fail "macOS release build"
    grep -E '^error' -A8 "$OUT/build-mac.log" | head -30
  fi
  skip "Linux release build: this is not Linux"
else
  # Cross-compiled when the tools are here; the "MacOSX.sdk not found" note is harmless.
  if ! command -v cargo-zigbuild >/dev/null 2>&1 || ! rustup target list --installed 2>/dev/null | grep -qx "$MAC_TARGET"; then
    skip "macOS release build: cross-building from Linux needs cargo-zigbuild and the $MAC_TARGET target"
  elif cargo zigbuild -q --locked --release --target "$MAC_TARGET" 2>"$OUT/build-mac.log" && cp "$CARGO_TARGET_DIR/$MAC_TARGET/release/focal" "$OUT/focal-macos"; then
    pass "macOS release build"
  else
    fail "macOS release build"
    grep -E '^error' -A8 "$OUT/build-mac.log" | head -30
  fi
  if cargo build -q --locked --release 2>"$OUT/build-linux.log" && cp "$CARGO_TARGET_DIR/release/focal" "$OUT/focal-linux"; then
    pass "Linux release build"
    e2e Linux "$OUT/focal-linux"
  else
    fail "Linux release build"
    grep -E '^error' -A8 "$OUT/build-linux.log" | head -30
  fi
fi

# --- budgets (warnings only; see CONTRIBUTING.md) --------------------------------------------------
budget() { # name value limit unit
  # A measurement of 0 means the measuring broke (a file moved, a pattern stopped matching).
  if [ -z "$2" ] || [ "$2" -le 0 ]; then fail "budget $1: could not be measured (got '${2:-}')"
  elif [ "$2" -le "$3" ]; then pass "budget $1: $2 $4 (limit $3)"
  else warn "budget $1: $2 $4 is over the limit of $3"; fi
}
# The size limit is set for the macOS binary, so it is measured where there is one.
if [ -f "$OUT/focal-macos" ]; then
  budget "binary size" "$(($(wc -c <"$OUT/focal-macos") / 1024))" 1228 "KB"
else
  skip "budget binary size: it is set for the macOS binary, and none was built here"
fi
# Direct libraries: keys under [dependencies] and [target.*.dependencies], plus [dependencies.x]
# style tables. Dev- and build-dependencies do not ship and are not counted.
deps=$(awk '
  /^\[(target\..+\.)?dependencies\]$/ {f=1; next}
  /^\[(target\..+\.)?dependencies\.[^]]+\]$/ {names[$0]=1; f=0; next}
  /^\[/ {f=0}
  f && /^[A-Za-z0-9_-]+ *=/ {split($0, kv, " *= *"); names[kv[1]]=1}
  END {n=0; for (k in names) n++; print n}' Cargo.toml)
budget "libraries" "$deps" 6 "direct"
# Non-test code: every src file except *_tests.rs and test_support.rs, up to its inline test module.
loc=0
while IFS= read -r f; do
  case "$f" in *_tests.rs | */test_support.rs) continue ;; esac
  n=$(awk '/^mod tests \{/{exit} {n++} END{print n+0}' "$f")
  loc=$((loc + n))
done < <(find src -name '*.rs' | sort)
budget "non-test code" "$loc" 5000 "lines"
settings=$(awk '/pub const TEMPLATE/{f=1} f && /^#? ?[a-z_]+ = /{n++} f && /^"#;/{exit} END{print n+0}' src/config.rs)
budget "config settings" "$settings" 14 "keys"

echo
if [ "$fails" -eq 0 ]; then
  echo "RESULT: PASS ($warns warning(s))"
else
  echo "RESULT: FAIL ($fails failed, $warns warning(s))"
  exit 1
fi
