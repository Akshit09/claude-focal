#!/bin/sh
# Installs focal, a terminal manager for Claude Code sessions (prebuilt binary; macOS and Linux).
#
#   curl -fsSL https://raw.githubusercontent.com/Akshit09/claude-focal/main/install.sh | sh
#   curl -fsSL https://raw.githubusercontent.com/Akshit09/claude-focal/main/install.sh | sh -s -- 0.5.0
#
# What it does: downloads the release archive for this machine and the release's SHA256SUMS,
# checks the archive against it, and puts the one file `focal` into ~/.local/bin by renaming it
# into place. It needs no sudo and runs nothing that it downloaded.
#
#   FOCAL_VERSION       version to install (same as the argument); default: the latest release
#   FOCAL_INSTALL_DIR   where `focal` goes; default: ~/.local/bin
#   FOCAL_BASE_URL      where releases are; default: the project's GitHub releases
set -eu

REPO="Akshit09/claude-focal"

say() { printf '%s\n' "$*"; }
die() {
  printf 'install.sh: %s\n' "$*" >&2
  exit 1
}

# Print the Rust target name of this machine, or stop.
target() {
  os=$(uname -s)
  cpu=$(uname -m)
  case "$cpu" in
    arm64 | aarch64) cpu=aarch64 ;;
    x86_64 | amd64) cpu=x86_64 ;;
    *) die "unsupported processor '$cpu': focal has builds for x86_64 and arm64 only" ;;
  esac
  case "$os" in
    Darwin) say "$cpu-apple-darwin" ;;
    Linux) say "$cpu-unknown-linux-musl" ;;
    *) die "unsupported system '$os': focal has builds for macOS and Linux only (on Windows, use WSL)" ;;
  esac
}

# fetch URL FILE. Only https is ever used, redirects included. (file:// is a local folder: no
# network at all; the project's own tests use it.)
fetch() {
  case "$1" in
    https://*) proto='=https' ;;
    file://*) proto='=file' ;;
    *) die "refusing to download from $1: only https:// addresses are used" ;;
  esac
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL --proto "$proto" --proto-redir '=https' --tlsv1.2 -o "$2" "$1"
  elif [ "$proto" = '=https' ] && command -v wget >/dev/null 2>&1; then
    wget --help 2>&1 | grep -q -e '--https-only' || die "this wget cannot be held to https; install curl and run this again"
    wget -q --https-only -O "$2" "$1"
  else
    die "curl was not found; install it and run this again"
  fi
}

# Print the SHA-256 of FILE, or nothing when this machine has no tool for it.
sha256() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

main() {
  version=${1:-${FOCAL_VERSION:-latest}}
  version=${version#v}
  case "$version" in
    latest) ;;
    *[!0-9A-Za-z.+-]* | "") die "'$version' is not a version (expected something like 0.5.0)" ;;
  esac
  if [ -z "${FOCAL_INSTALL_DIR:-}" ] && [ -z "${HOME:-}" ]; then
    die "HOME is not set, so there is no ~/.local/bin; set FOCAL_INSTALL_DIR to the folder focal should go in"
  fi
  dir=${FOCAL_INSTALL_DIR:-$HOME/.local/bin}
  [ ! -d "$dir/focal" ] || die "$dir/focal is a folder; move it away, or set FOCAL_INSTALL_DIR to another folder"
  base=${FOCAL_BASE_URL:-https://github.com/$REPO/releases}
  case "$base" in
    https://* | file://*) ;;
    *) die "refusing to download from $base: only https:// addresses are used" ;;
  esac
  if [ "$version" = latest ]; then
    from="$base/latest/download"
  else
    from="$base/download/v$version"
  fi
  target=$(target)

  tmp=$(mktemp -d "${TMPDIR:-/tmp}/focal-install.XXXXXX")
  new=
  trap 'rm -rf "$tmp"; [ -n "$new" ] && rm -f "$new"' EXIT
  trap 'exit 130' INT TERM HUP

  fetch "$from/SHA256SUMS" "$tmp/SHA256SUMS" || die "could not download $from/SHA256SUMS (is there a release${1:+ $version}? are you online?)"
  # One line per archive: "<sha256>  focal-<version>-<target>.tar.gz". Ours must be there once.
  ours="^[0-9a-f]{64}  focal-[0-9A-Za-z.+-]+-$target\\.tar\\.gz\$"
  count=$(grep -cE "$ours" "$tmp/SHA256SUMS") || true
  [ "$count" != 0 ] || die "this release has no build for $target"
  [ "$count" = 1 ] || die "SHA256SUMS lists the build for $target $count times. Nothing was installed"
  line=$(grep -E "$ours" "$tmp/SHA256SUMS")
  want=${line%% *}
  asset=${line##* }
  found=${asset#focal-}
  found=${found%-"$target".tar.gz}
  [ "$version" = latest ] || [ "$found" = "$version" ] || die "asked for $version, but that release lists $asset. Nothing was installed"

  fetch "$from/$asset" "$tmp/$asset" || die "could not download $from/$asset"
  got=$(sha256 "$tmp/$asset")
  [ -n "$got" ] || die "cannot verify the download: neither sha256sum nor shasum was found. Nothing was installed"
  [ "$got" = "$want" ] || die "checksum mismatch for $asset (expected $want, got $got). Nothing was installed"

  # Only the one file is taken out of the archive.
  mkdir "$tmp/unpacked"
  tar -xzf "$tmp/$asset" -C "$tmp/unpacked" focal || die "$asset does not contain focal"
  [ -f "$tmp/unpacked/focal" ] && [ ! -L "$tmp/unpacked/focal" ] || die "$asset does not contain a plain file named focal"

  mkdir -p "$dir" || die "cannot create $dir"
  # Written beside its final place, then renamed: a focal that is running is never overwritten.
  new="$dir/.focal.new.$$"
  cp "$tmp/unpacked/focal" "$new" || die "cannot write to $dir"
  chmod 755 "$new"
  mv -f "$new" "$dir/focal" || die "cannot put focal into $dir"
  new=

  say "installed focal $found ($target) as $dir/focal"
  case ":$PATH:" in
    *":$dir:"*) say "$dir is on your PATH. Next: focal doctor" ;;
    *)
      say "$dir is not on your PATH. Add this line to your shell's startup file (~/.zshrc, ~/.bashrc):"
      say "  export PATH=\"$dir:\$PATH\""
      say "Then: focal doctor"
      ;;
  esac
}

# Nothing runs until the whole script has arrived.
main "$@"
