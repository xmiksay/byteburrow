#!/bin/sh
# Sample a running byteburrow's memory from /proc (POSIX sh: works on the
# Turris Omnia's busybox ash as well as on a desktop).
#
#   scripts/measure-rss.sh [pid] [interval_s] [samples]
#
# pid defaults to the oldest process named `byteburrow`; interval to 1 s;
# samples to 0 (until Ctrl-C or the process exits). Each line prints the
# current resident set (VmRSS), its peak so far (VmHWM) and the thread
# count; run it while doing what you want to measure (idle, a large
# upload, a big directory listing).
set -eu

pid="${1:-$(pidof -s byteburrow 2>/dev/null || pgrep -o -x byteburrow || true)}"
interval="${2:-1}"
samples="${3:-0}"
[ -n "$pid" ] && [ -r "/proc/$pid/status" ] || {
    echo "usage: $0 [pid] [interval_s] [samples] (no byteburrow process found)" >&2
    exit 1
}

field() { awk -v k="$1:" '$1 == k { print $2 }' "/proc/$pid/status"; }

echo "time      VmRSS_kB  VmHWM_kB  threads  (pid $pid)"
n=0
while [ -r "/proc/$pid/status" ]; do
    printf '%s  %8s  %8s  %7s\n' "$(date +%H:%M:%S)" "$(field VmRSS)" "$(field VmHWM)" "$(field Threads)"
    n=$((n + 1))
    [ "$samples" -gt 0 ] && [ "$n" -ge "$samples" ] && break
    sleep "$interval"
done
