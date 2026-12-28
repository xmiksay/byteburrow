#!/usr/bin/env bash
# Package a built release binary: dist/byteburrow-<version>-<target>.tar.gz
# with the single `byteburrow` binary plus README/LICENSE when present.
# Usage: scripts/package-release.sh <target> <version>
# (run `make cross-build TARGET=<target>` first; SHA256SUMS is written by
# the release workflow over every tarball in dist/).
set -euo pipefail

target="${1:?usage: package-release.sh <target> <version>}"
version="${2:?usage: package-release.sh <target> <version>}"
binary="target/${target}/release/byteburrow"
[ -x "$binary" ] || { echo "ERROR: $binary not built" >&2; exit 1; }

name="byteburrow-${version}-${target}"
stage="dist/${name}"
rm -rf "$stage"
mkdir -p "$stage"
cp "$binary" "$stage/"
for doc in README.md LICENSE LICENSE.md LICENSE-MIT LICENSE-APACHE; do
    [ -f "$doc" ] && cp "$doc" "$stage/"
done
tar -C dist -czf "dist/${name}.tar.gz" "$name"
rm -rf "$stage"
echo "dist/${name}.tar.gz"
