#!/bin/sh
# Self-check for scripts/test-db.sh: every URL below must be refused or
# accepted as listed. Runs `true` as the guarded command, so nothing connects.
set -eu
guard="$(dirname "$0")/test-db.sh"
fail=0

check() {
	expect=$1 url=$2
	if TEST_DATABASE_URL="$url" "$guard" true 2>/dev/null; then got=run; else got=refuse; fi
	if [ "$got" != "$expect" ]; then
		echo "FAIL: expected $expect, got $got for $url" >&2
		fail=1
	fi
}

check run    'postgres:///byteburrow_test?host=/run/postgresql'
check run    'postgres://u:p@localhost:5432/byteburrow_test'
check refuse 'postgres:///byteburrow?host=/run/postgresql'
check refuse 'postgres:///_test'
check refuse 'postgres:///byteburrow_test/'
check refuse 'postgres:///byteburrow_test#x'
check refuse 'postgres:///byteburrow#_test'
check refuse 'postgres:///byteburrow?host=/run#_test'
check refuse 'postgres:///byteburrow_test?host=/run/postgresql&dbname=byteburrow'
check refuse 'postgres:///byteburrow_test?dbname=byteburrow'
check refuse 'postgres:///byteburrow_test?DBNAME=byteburrow'
check refuse 'postgres:///byteburrow_test?db%6Eame=byteburrow'
check refuse 'postgres:///byteburrow_test?db+name=x'

[ "$fail" -eq 0 ] && echo "test-db guard: all cases OK"
exit "$fail"
