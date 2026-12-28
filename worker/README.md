# byteburrow-worker

The stateless processing worker of ByteBurrow ([ADR 0010](../docs/adr/0010-stateless-processing-worker.md)).
It has no database, no storage access and no state: it connects to core,
receives tasks, reads their content over HTTP and posts typed results back.
Core decides what to process and stores every result.

It runs two ops: `metadata` (EXIF: GPS, capture date, camera info) and
`thumbnails` (#119: WebP renditions of JPEG, PNG, WebP, GIF, TIFF and BMP
images). Faces (#120) and colours/keywords (#121) follow as further ops.
Core never renders thumbnails itself: without a worker they stay queued and
the clients show type icons.

## Running it

1. Create a worker token as an admin — in the SPA (*Workers*), with
   `POST /api/admin/workers`, or on the core host:
   ```bash
   byteburrow worker add gpu-box     # prints the bbwrk_… token once
   ```
2. Start the worker anywhere that reaches core:
   ```bash
   BYTEBURROW_WORKER__CORE_URL=https://cloud.example.org \
   BYTEBURROW_WORKER__TOKEN=bbwrk_… \
   byteburrow-worker
   ```
   From the repository: `make worker-run` (debug) or `make worker-build`.
   A static x86_64 binary is `make build-worker-musl`; tagged releases ship
   it as `byteburrow-worker-<version>-x86_64-unknown-linux-musl.tar.gz`.

Revoke a worker with `byteburrow worker revoke <name|id>` (or the SPA): its
connection is closed and its tasks go back to the queue.

**One token per host.** Core keeps one connection per worker: a new
connection with the same token replaces the live one (logged as a warning
with the new peer's address), so two hosts sharing a token would keep
kicking each other off. Create a token for each host.

## Configuration

Environment variables (a `.env` file in the working directory is read too):

| Variable | Required | Default | Description |
|---|---|---|---|
| `BYTEBURROW_WORKER__CORE_URL` | Yes | — | Core's base URL: `https://…` / `wss://…` (TLS) or `http://…` / `ws://…`. The control channel is `<url>/api/worker/ws`, data requests go to `<url>/api/worker/tasks/…` |
| `BYTEBURROW_WORKER__TOKEN` | Yes | — | The worker token (`bbwrk_…`). Never logged |
| `BYTEBURROW_WORKER__CAPACITY` | No | `2` | Tasks run at once (1–64); core never assigns more |
| `BYTEBURROW_WORKER__RECONNECT_MIN_SECS` | No | `1` | First reconnect delay; doubles after each failed attempt |
| `BYTEBURROW_WORKER__RECONNECT_MAX_SECS` | No | `60` | Longest reconnect delay |
| `BYTEBURROW_WORKER__THUMBNAIL_MAX_PIXELS` | No | `100000000` | Largest image (width × height) the `thumbnails` op decodes; a larger one fails permanently before its pixels are allocated. Decoding takes up to 8 bytes per pixel of memory per running task |
| `BYTEBURROW_WORKER__THUMBNAIL_QUALITY` | No | `80` | Lossy WebP quality of the thumbnails, 1–100 |

Memory: a running `thumbnails` task holds the whole original (up to the
256 MiB read limit), its decoded pixels (3–8 bytes per pixel, so up to
`THUMBNAIL_MAX_PIXELS` × 8) and the copies the resize and encode make on
top of that — the peak multiplies with `CAPACITY`. Tune `CAPACITY` and
`THUMBNAIL_MAX_PIXELS` together for the host's RAM (e.g. the defaults
allow roughly 2 × ~1.2 GB for two 100 MP images at once).

An unknown `BYTEBURROW_WORKER__*` variable is an error (a typo must not go
unnoticed). TLS (`https://`/`wss://`) trusts the public webpki roots only:
core must present a publicly trusted certificate — there is no custom-CA
option yet. On a trusted LAN or a WireGuard tunnel use `http://`/`ws://`. Logging uses `RUST_LOG` (default `byteburrow_worker=info`).

## Protocol

The contract lives in [`src/api.rs`](src/api.rs) and is compiled by both
core and the worker.

- **Control — WebSocket** `GET /api/worker/ws` with `Authorization: Bearer
  <token>`. JSON text frames, each `{"v": 1, "type": …}`:
  - worker → core: `hello {ops, capacity, worker_version, models?}` (first
    message), `heartbeat {task_id}` (extends the lease; sent every
    `heartbeat_secs` for each running task), `fail {task_id, error,
    retryable}`;
  - core → worker: `welcome {heartbeat_secs}`, `assign {task_id, kind,
    params, content_type, size, name?}` — only the inputs the op needs,
    never a path, a storage or the content hash — and `cancel {task_id}`
    (the lease is gone; the result would be refused).
  Core pushes at most `capacity` tasks at a time and refills as tasks
  finish. WebSocket pings keep the connection alive; core drops a
  connection silent for 90 s.
- **Data — plain HTTP(S)**, same Bearer token, valid only for a task leased
  to this worker (404 otherwise — the worker drops the task without a
  `fail`; 409 = content being re-hashed or changed while read, retried):
  - `GET /api/worker/tasks/{id}/content` — the file, `Range` supported (the
    `metadata` op fetches the first 256 KiB and reads the whole file only
    when the EXIF block is not in it — up to 256 MiB; a larger image with
    no EXIF in its head fails permanently, where core's own fallback would
    read it whole);
  - `POST /api/worker/tasks/{id}/result` — for `metadata`
    `application/json` `{"v": 1, "kind": "metadata", "latitude",
    "longitude", "date_unix", "custom": {"exif": {…}}}`; for `thumbnails`
    one `multipart/form-data` body with an `image/webp` part per size, named
    `mini`, `small` and `large` (`api::thumbnail_multipart`). Core requires
    all three, each at most 2 MiB and starting with the WebP signature, and
    writes nothing otherwise (400/413).
- **Liveness and leases**: the connection is the worker's liveness. When it
  ends, core returns the worker's leased tasks to the queue at once; after a
  reconnect the worker simply gets new assignments. The claim's attempt
  stays counted, so a task whose worker keeps dying (e.g. an image that
  crashes it) is `failed` after the attempts cap; once fixed, re-run it with
  `POST /api/storage/{id}/hash?path=…&mode=force`, which re-arms its
  `metadata` task. The worker reconnects
  as well after 90 s without any frame from core (core pings every 30 s).
  `CAPACITY` bounds the ops running in the process: an op that outlives its
  task keeps its slot until it returns, and new assignments wait for one.
  A second `assign` of a task already running is ignored. The reconnect
  backoff (`RECONNECT_MIN_SECS` doubling to `RECONNECT_MAX_SECS`) starts
  over after every session core welcomed.
  While a worker serving `metadata` was connected within
  `BYTEBURROW__WORKER_GRACE_SECS` (core, default 120 s), core's own runner
  leaves `metadata` to the workers.

## Code layout

Flat, one crate (ADR 0010 decision 5):

```
src/
  lib.rs      features: `api` (contract + EXIF, shared with core) and `client` (default)
  api.rs      protocol messages and results
  exif.rs     EXIF extraction (also core's fallback path)
  config.rs   BYTEBURROW_WORKER__* configuration
  client.rs   WebSocket control loop, reconnect with backoff
  http.rs     data requests (content, result)
  ops.rs      `Op` trait, `Output` (JSON or thumbnails), `all()` and the `metadata` op
  ops/thumbnails.rs  the `thumbnails` op: decode (pixel limit), EXIF orientation,
              resize (long edge 128/384/1280, never upscaled), lossy WebP
  main.rs     the binary
```

A new op is a type implementing `ops::Op` added to `ops::all()`; core
assigns its kind once it is in core's `queue::WORKER_KINDS`.

Core depends on this crate with `default-features = false, features =
["api"]`, so the client dependencies (tokio-tungstenite, ureq, rustls, and
the `image` and `webp` crates) never reach the core binary built for the
router. libwebp is compiled from the sources bundled with `libwebp-sys` and
linked statically — no system library, also in the musl release build. TLS (`wss://`, `https://`)
uses rustls with the aws-lc-rs provider only.
