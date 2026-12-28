#!/bin/sh
# Fail when a production source file exceeds the line cap (#91).
#
# Checked: Rust under src/ and the frontend under frontend/src/ (.vue, .ts,
# .js, .css). Exempt, by rule:
#   - generated code: frontend/src/api/schema.d.ts
#   - DB migrations: src/migration/
#   - unit-test files: tests.rs, *_tests.rs, *.spec.ts, *.test.ts
#   - integration tests under tests/ (not scanned)
# Anything else over the cap needs an ALLOWLIST line "<path>  <reason>" —
# aim for an empty allowlist. An entry whose file is gone or back under the
# cap fails too, so the list cannot go stale.
set -eu
cd "$(dirname "$0")/.."

MAX_LINES=${MAX_LINES:-400}

ALLOWLIST='
frontend/src/App.vue  split pending in #91 (frontend step)
frontend/src/components/FileExplorer.vue  split pending in #91 (frontend step)
frontend/src/components/FileViewer.vue  split pending in #91 (frontend step)
frontend/src/components/GroupManagement.vue  split pending in #91 (frontend step)
frontend/src/components/MediaViewer.vue  split pending in #91 (frontend step)
frontend/src/components/PhotoLibrary.vue  split pending in #91 (frontend step)
frontend/src/components/ShareDialog.vue  split pending in #91 (frontend step)
frontend/src/components/SharedWithMe.vue  split pending in #91 (frontend step)
frontend/src/components/StorageManagement.vue  split pending in #91 (frontend step)
frontend/src/components/UserManagement.vue  split pending in #91 (frontend step)
'

allowed() {
	printf '%s\n' "$ALLOWLIST" | awk -v f="$1" '$1 == f { found = 1 } END { exit !found }'
}

fail=0

files=$(
	{
		find src -type f -name '*.rs' \
			-not -path 'src/migration/*' -not -name 'tests.rs' -not -name '*_tests.rs'
		find frontend/src -type f \( -name '*.vue' -o -name '*.ts' -o -name '*.js' -o -name '*.css' \) \
			-not -path 'frontend/src/api/schema.d.ts' -not -name '*.spec.ts' -not -name '*.test.ts'
	} | sort
)

for f in $files; do
	n=$(wc -l <"$f")
	if [ "$n" -gt "$MAX_LINES" ] && ! allowed "$f"; then
		echo "ERROR: $f has $n lines (max $MAX_LINES) — split it by responsibility" >&2
		fail=1
	fi
done

for f in $(printf '%s\n' "$ALLOWLIST" | awk 'NF == 1 { print $1 }'); do
	echo "ERROR: allowlisted $f has no reason — add one after the path" >&2
	fail=1
done

for f in $(printf '%s\n' "$ALLOWLIST" | awk 'NF { print $1 }'); do
	if [ ! -f "$f" ]; then
		echo "ERROR: allowlisted $f no longer exists — drop its entry" >&2
		fail=1
	elif [ "$(wc -l <"$f")" -le "$MAX_LINES" ]; then
		echo "ERROR: allowlisted $f is within $MAX_LINES lines now — drop its entry" >&2
		fail=1
	fi
done

if [ "$fail" -ne 0 ]; then
	exit 1
fi
echo "All source files are within $MAX_LINES lines."
