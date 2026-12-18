#!/bin/sh
# Make one release archive: focal-<version>-<target>.tar.gz holding focal, LICENSE and README.md.
#   scripts/package.sh BINARY VERSION TARGET OUT_DIR
# The release workflow runs this for every target; scripts/e2e.py uses it to test install.sh.
set -eu
[ $# -eq 4 ] || { echo "usage: scripts/package.sh BINARY VERSION TARGET OUT_DIR" >&2; exit 2; }
binary=$1 version=$2 target=$3 out=$4
root=$(cd "$(dirname "$0")/.." && pwd)
[ -f "$binary" ] || { echo "package.sh: no binary at $binary" >&2; exit 1; }
stage=$(mktemp -d "${TMPDIR:-/tmp}/focal-package.XXXXXX")
trap 'rm -rf "$stage"' EXIT
cp "$binary" "$stage/focal"
chmod 755 "$stage/focal"
cp "$root/LICENSE" "$root/README.md" "$stage/"
mkdir -p "$out"
tar -czf "$out/focal-$version-$target.tar.gz" -C "$stage" focal LICENSE README.md
echo "$out/focal-$version-$target.tar.gz"
