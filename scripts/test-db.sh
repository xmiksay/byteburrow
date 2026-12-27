#!/bin/sh
# Run a command with DATABASE_URL pointed at the *test* database.
#
# Source, in order: TEST_DATABASE_URL from the environment, TEST_DATABASE_URL
# from ./.env, then an already-set DATABASE_URL (CI). Refuses to run unless
# the database name ends in `_test`, so a test run can never wipe or pollute
# a dev/prod database.
set -eu

url="${TEST_DATABASE_URL:-}"
if [ -z "$url" ] && [ -f .env ]; then
	url=$(sed -n 's/^[[:space:]]*TEST_DATABASE_URL=//p' .env | tail -n 1 | sed 's/^["'\'']//; s/["'\'']$//')
fi
[ -n "$url" ] || url="${DATABASE_URL:-}"

if [ -z "$url" ]; then
	echo "ERROR: no test database configured — set TEST_DATABASE_URL (env or .env), e.g." >&2
	echo "  TEST_DATABASE_URL=postgres:///byteburrow_test?host=/run/postgresql" >&2
	exit 1
fi

# sqlx lets a `dbname=` query parameter override the path, and decodes
# percent-encoded parameter names — refuse both rather than re-implement the
# parser (the Rust test setup re-checks the name with sqlx itself).
case "$url" in
	*\?*) query=${url#*\?} ;;
	*) query= ;;
esac
query=${query%%#*}
set -f
for pair in $(printf '%s' "$query" | tr '&' ' '); do
	key=${pair%%=*}
	case "$key" in
		*%* | *+*)
			echo "ERROR: refusing encoded query parameter name '$key' in the test database URL." >&2
			exit 1
			;;
		[Dd][Bb][Nn][Aa][Mm][Ee])
			echo "ERROR: refusing a 'dbname=' query parameter — put the database name in the URL path." >&2
			exit 1
			;;
	esac
done
set +f

# A fragment is dropped by sqlx's URL parser, so it could hide the real name
# (`.../byteburrow#_test` connects to `byteburrow`) — refuse it outright.
case "$url" in
	*\#*)
		echo "ERROR: refusing a '#' fragment in the test database URL." >&2
		exit 1
		;;
esac

# Database name = last path segment, without the query string.
name=${url%%\?*}
name=${name##*/}
case "$name" in
	?*_test) ;;
	*)
		echo "ERROR: refusing to run tests against database '$name' — the name must end in '_test'." >&2
		exit 1
		;;
esac

DATABASE_URL="$url"
export DATABASE_URL
exec "$@"
