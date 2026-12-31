#!/bin/sh
# Fail when Rust code reaches for the system temp directory (#151): tests
# keep their scratch next to the test binary under target/ through one
# helper — `scratch_dir` in src/test_scratch.rs (core unit tests via
# `test_support`, the integration harness via `common`) — because /tmp is
# RAM on the dev machine. Production code has no business there either.
set -eu
cd "$(dirname "$0")/.."

hits=$(grep -rnE 'temp_dir\(|tempfile|tempdir|TempDir' \
	--include='*.rs' src worker s3 tests | grep -v '^src/test_scratch\.rs:' || true)
if [ -n "$hits" ]; then
	printf '%s\n' "$hits" >&2
	echo "ERROR: use scratch_dir (src/test_scratch.rs), not the system temp dir (#151)" >&2
	exit 1
fi
