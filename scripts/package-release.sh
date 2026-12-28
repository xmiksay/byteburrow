#!/usr/bin/env bash
# Package a built release binary: dist/<binary>-<version>-<target>.tar.gz
# with the single binary (`byteburrow` by default, or `byteburrow-worker`)
# plus README/LICENSE when present.
# Usage: scripts/package-release.sh <target> <version> [binary]
# (run `make cross-build TARGET=<target>` / `make cross-build-worker` first;
# SHA256SUMS is written by the release workflow over every tarball in dist/).
set -euo pipefail

target="${1:?usage: package-release.sh <target> <version>}"
version="${2:?usage: package-release.sh <target> <version>}"
bin="${3:-byteburrow}"
binary="target/${target}/release/${bin}"
[ -x "$binary" ] || { echo "ERROR: $binary not built" >&2; exit 1; }

name="${bin}-${version}-${target}"
stage="dist/${name}"
rm -rf "$stage"
mkdir -p "$stage"
cp "$binary" "$stage/"
readme=README.md
[ "$bin" = byteburrow-worker ] && readme=worker/README.md
for doc in "$readme" LICENSE LICENSE.md LICENSE-MIT LICENSE-APACHE; do
    [ -f "$doc" ] && cp "$doc" "$stage/"
done
tar -C dist -czf "dist/${name}.tar.gz" "$name"
rm -rf "$stage"
echo "dist/${name}.tar.gz"
