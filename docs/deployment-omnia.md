# Deployment on the Turris Omnia

ByteBurrow's core targets a Turris Omnia (ARMv7 Cortex-A9, 1–2 GB RAM,
Turris OS / OpenWrt with `procd`). This page covers the release binary, the
memory budget, a low-memory PostgreSQL profile and how to measure the
server's memory on the router (#92, #105, ADR 0012, ADR 0019).

## Binary

Every `v*` tag publishes a GitHub Release (`.github/workflows/release.yml`)
with one static musl tarball per target plus `SHA256SUMS`:

| Target | Hardware |
|---|---|
| `armv7-unknown-linux-musleabihf` | Turris Omnia |
| `x86_64-unknown-linux-musl` | any x86_64 Linux |

Each tarball holds the single `byteburrow` binary (frontend embedded; release
profile: fat LTO, one codegen unit, stripped) and the README. Local builds:
`make build-armv7` / `make build-musl` (both via `cross` and docker; output in
`target/<target>/release/byteburrow`). Use the same `cross` as the release
workflow — git revision `f86fd03` (`cargo install cross --git
https://github.com/cross-rs/cross --rev f86fd03bb70b4c6802847c18087e21391498b0b4
--locked`); the 0.2.5 release's older images carry a GCC that aws-lc-sys may reject.
`Cross.toml` pins that revision's `:main` images by digest (x86_64
`sha256:94255640…`, armv7 `sha256:56895ccd…`, aarch64 `sha256:77f8bf8e…`,
built 2026-12-18), so a later
`:main` push cannot change a build; bump the digests together with
`CROSS_REV`.
Before pushing the first `v*` tag, run the workflow once by hand (Actions →
Release → Run workflow; it only builds) to prove the CI build.

Sizes of the v0.1.0-era build (2026-12-28, Rust 1.101.0, frontend embedded):

| Target | Binary | Tarball |
|---|---|---|
| `armv7-unknown-linux-musleabihf` | 18.5 MB (17.6 MiB) | 7.9 MB |
| `x86_64-unknown-linux-musl` | 23.3 MB (22.2 MiB) | 9.0 MB |

## Memory budget

Two things share the router's RAM: the `byteburrow` process and PostgreSQL.

- **byteburrow** — measured below. The knobs: `BYTEBURROW__WORKER_THREADS`
  (web runtime threads, default one per CPU — the Omnia has 2),
  `BYTEBURROW__DB_MAX_CONNECTIONS` (default 4: the whole process's budget,
  split into the task runner's own pool of `TASK_CONCURRENCY + 1` and the
  web pool with the rest, at least 2) and `BYTEBURROW__TASK_CONCURRENCY`
  (default 1; the task runner is one extra low-priority thread with a
  current-thread runtime and that pool). If the runner thread dies, the
  process exits non-zero and procd restarts it. Uploads stream to disk
  and listings are built per request, so neither scales with file size.
  **Editing a storage** (`PUT /api/storage/{id}`, any field) waits in an
  open transaction — holding one of the web pool's 2 connections, no
  `lock_timeout` — until every write in flight on that storage commits
  (ADR 0021). Behind a long write (an S3 move copying
  large objects, which holds the other connection) no connection is left
  for any other request until that write ends: don't edit a storage while
  big moves or copies run on it, or raise `DB_MAX_CONNECTIONS`.
- **PostgreSQL** — about 100–200 MB resident with the profile below, plus one
  backend process per pooled connection (hence the small pool). It need not
  run on the router at all (ADR 0019): a remote database keeps the router to
  the `byteburrow` process alone.

### Measured RSS (x86_64 musl release binary)

Measured 2026-12-28 on a 16-core x86_64 desktop (the ARMv7 build has
smaller pointers, so expect the same or less on the router), release musl
binary at commit `07192c1` (the later #92 fixes only change the runner's
thread priority, yielding, panic handling and lease heartbeat — no buffers or
allocations on the measured paths), local PostgreSQL over the unix socket, default
settings except as noted. A scratch storage held one directory of 20 000
small files; requests were made with `curl` from the same host. Method: a
script started `byteburrow serve`, sampled `VmRSS` from `/proc/<pid>/status`
every 50 ms during each request (the *peak* column) and read `VmHWM` (the
process's all-time peak) after it — `VmHWM` also catches spikes shorter than
the sampling interval.

| Phase | `WORKER_THREADS=2` (as on the Omnia) | default (16 workers) |
|---|---|---|
| Idle, 10 s after start (migrations done) | 15.9 MB RSS, 5 threads | 16.1 MB RSS, 19 threads |
| Scan indexing 20 000 files | sampled peak 19.5 MB, VmHWM 35.4 MB | 19.6 MB, VmHWM 35.4 MB |
| 1 GiB upload (REST `PUT …/raw/…`, streamed) | peak 18.5 MB | peak 16.8 MB |
| HTML index of the 20 000-entry directory | peak 30.4 MB | peak 27.0 MB |
| WebDAV `PROPFIND Depth: 1` of it | peak 44.9 MB, VmHWM 53.9 MB | peak 48.2 MB, VmHWM 52.5 MB |
| JSON entries page (`per_page=200`) | peak 27.6 MB | peak 28.5 MB |
| 1 GiB download (`GET …/raw/…`) | peak 19.7 MB | peak 18.2 MB |
| Idle again, 10 s later | 19.2 MB RSS | 18.0 MB RSS |

Takeaways: the server idles at ~16 MB, a 1 GiB upload or download costs
~3 MB (bodies stream; nothing is buffered), and the largest spike is a
full-directory listing (~50 MB for 20 000 entries in one PROPFIND response,
built in memory) — memory returns to ~18 MB afterwards. The web worker count
barely changes RSS, only the thread count. PostgreSQL is not included.

## Installing on the Omnia

1. **Binary** — download and verify, then install:

   ```sh
   v=0.1.0; t=armv7-unknown-linux-musleabihf
   base=https://github.com/xmiksay/byteburrow/releases/download/v$v
   cd /tmp && wget "$base/byteburrow-$v-$t.tar.gz" "$base/SHA256SUMS"
   sha256sum -c SHA256SUMS 2>/dev/null | grep "$t"   # must say OK
   tar xzf "byteburrow-$v-$t.tar.gz"
   install -m 0755 "byteburrow-$v-$t/byteburrow" /usr/bin/byteburrow
   ```

2. **User and data** — keep storages (and the thumbnail directory) on the
   attached disk, not on the eMMC:

   ```sh
   useradd -r -d /srv/byteburrow -s /bin/false byteburrow   # or edit /etc/passwd
   mkdir -p /srv/byteburrow/storage /srv/byteburrow/thumbnails
   chown -R byteburrow /srv/byteburrow
   ```

3. **Environment file** `/etc/byteburrow.env` — it holds the database
   password and the master key, so only root and the service user may read
   it (procd drops to `byteburrow` before the file is sourced):
   `chown root:byteburrow /etc/byteburrow.env && chmod 640 /etc/byteburrow.env`
   (no `byteburrow` group? `chown byteburrow` and `chmod 600`):

   ```sh
   BYTEBURROW__DATABASE_URL=postgres://byteburrow:<password>@127.0.0.1:5432/byteburrow
   BYTEBURROW__SECRET_KEY=<output of: openssl rand -base64 32>
   BYTEBURROW__SERVER_ADDR=0.0.0.0:3000
   BYTEBURROW__BASE_URL=https://cloud.example.org
   BYTEBURROW__THUMBNAIL_STORAGE=/srv/byteburrow/thumbnails
   BYTEBURROW__WORKER_THREADS=2
   BYTEBURROW__DB_MAX_CONNECTIONS=4
   BYTEBURROW__TASK_CONCURRENCY=1
   RUST_LOG=byteburrow=info,tower_http=warn
   ```

   Set `BYTEBURROW__TRUST_FORWARDED_HEADERS=true` only behind a reverse proxy
   that sets `X-Forwarded-For` itself. The full list is in `.env.example`.

4. **Database and first user** (migrations also run on every start):

   ```sh
   set -a; . /etc/byteburrow.env; set +a
   byteburrow db check && byteburrow migrate up
   byteburrow user add --username admin --name Admin --admin   # prompts for the password
   ```

5. **procd init script** `/etc/init.d/byteburrow` (`chmod +x`, then
   `/etc/init.d/byteburrow enable && /etc/init.d/byteburrow start`):

   ```sh
   #!/bin/sh /etc/rc.common
   # ByteBurrow server; logs go to logd (`logread -e byteburrow`).
   START=95
   STOP=10
   USE_PROCD=1

   start_service() {
       procd_open_instance
       # The env file is sourced by a shell so the secrets never appear on a
       # command line (`ps`); `exec` keeps byteburrow as the supervised pid.
       procd_set_param command /bin/sh -c \
           'set -a; . /etc/byteburrow.env; set +a; exec /usr/bin/byteburrow serve'
       procd_set_param user byteburrow
       # Restart on exit (the server exits non-zero on any fatal error):
       # threshold 3600 s, 5 s delay, unlimited retries.
       procd_set_param respawn 3600 5 0
       procd_set_param stdout 1
       procd_set_param stderr 1
       procd_close_instance
   }
   ```

   The task runner lowers its own thread to `nice 10`; no privileges needed.

## PostgreSQL

The database must have `pgvector` 0.8 or newer (ADR 0019 — the face
matching uses its `hnsw.iterative_scan`): the baseline migration runs
`CREATE EXTENSION IF NOT EXISTS vector` and `migrate up` / `serve` fail with
"could not create the pgvector extension" when it is not installed. The
role running the migration needs the right to create it — `vector` is not a
trusted extension, so a superuser, or create it once as a superuser
beforehand. The schema is one baseline (#93) — a database created
before it is recreated, not upgraded. Two options:

- **Remote database** (recommended when another machine is always on): point
  `BYTEBURROW__DATABASE_URL` at it, over WireGuard or TLS. The router then
  carries only the `byteburrow` process.
- **On the router**: install PostgreSQL from the Turris OS feed (check that
  the feed's version has `pgvector` — `opkg list | grep -i -e postgres -e
  vector` — or build the extension for it), keep its data directory on the
  attached disk, and use a low-memory `postgresql.conf` profile (ADR 0012):

  ```ini
  # Low-memory profile for a 1-2 GB router (ADR 0012).
  max_connections = 10              # both pools (4) + migrations/admin CLI + psql
  shared_buffers = 32MB
  effective_cache_size = 256MB
  work_mem = 2MB
  maintenance_work_mem = 16MB
  temp_buffers = 4MB
  wal_buffers = 1MB
  min_wal_size = 32MB
  max_wal_size = 256MB
  max_worker_processes = 2
  max_parallel_workers = 0
  max_parallel_workers_per_gather = 0
  max_parallel_maintenance_workers = 0
  autovacuum_max_workers = 1
  jit = off
  huge_pages = off
  ```

  `max_connections` must stay above `BYTEBURROW__DB_MAX_CONNECTIONS` (both
  of byteburrow's pools together) plus
  whatever else connects (an admin `byteburrow` command uses up to 2).

## Measuring RSS on the router

`scripts/measure-rss.sh` (POSIX sh, runs on busybox) samples
`/proc/<pid>/status` — `VmRSS` (current resident set), `VmHWM` (its peak)
and the thread count:

```sh
scp scripts/measure-rss.sh root@turris:/root/
ssh root@turris
sh /root/measure-rss.sh            # pid of `byteburrow`, every 1 s until Ctrl-C
sh /root/measure-rss.sh "" 0.5 120 # every 0.5 s, 120 samples
```

Run it while doing what you want to measure, e.g. from another machine:

```sh
# idle: just watch it for a minute after startup
# storage ids are UUIDs: set STORAGE_ID to one listed by GET /api/storage
#   curl -b jar http://turris:3000/api/storage
STORAGE_ID=...
# large upload (streamed REST PUT; cookie jar from POST /api/user/login)
curl -b jar -H 'Sec-Fetch-Site: same-origin' -T big.iso \
  "http://turris:3000/api/storage/$STORAGE_ID/raw/big.iso"
# big directory listing
curl -u user:pass -X PROPFIND -H 'Depth: 1' "http://turris:3000/dav/storage/$STORAGE_ID/photos/"
```

PostgreSQL's share is `ps -o rss,args | grep [p]ostgres` (sum the backends;
shared buffers are counted in every backend that touched them, so the sum
overstates it).
