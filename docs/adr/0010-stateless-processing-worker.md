# 0010. Stateless processing worker with static ops; core owns hashing, tree and queue

Status: Proposed — stays Proposed until a prototype confirms the design in code
Validated by: — (the implemented parts are covered by the tests listed under each Implementation section)
Date: 2026-12-27

Supersedes ADR 0006 (FFI loading dropped) and ADR 0007 (once Accepted).

## Context

The core must run on a Turris Omnia (ARMv7, 1–2 GB RAM, static musl). Heavy
work in-process does not fit there: full image decodes for thumbnails cost
≈100 MB per 24 MP photo per job, and classifier plugins loaded as cdylibs via
`libloading` (ADR 0006) — face detection and embedding (ADR 0007), colour
classification, LLM keyword extraction — cannot load at all on a static musl
build, where `dlopen` does not work. An in-memory job channel loses jobs on
restart and drops them when full.

A PC on the LAN can run the heavy work, including llama.cpp (vision) for
keyword extraction.

## Decision

1. **Core (Turris) keeps everything that needs context**: file tree and entry
   rows, SHA-256 hashing (streamed), reverse geocoding, face matching,
   permissions, and the durable processing queue. EXIF (`metadata`) and audio
   tags / video probe (`audio_meta`) run on a worker with a core fallback
   (see *Worker protocol* item 5 and *Audio tags and video probe*). **Dedup
   happens here**: per-content work is keyed by hash, so a copy or move never
   reaches the worker.
2. **Durable queue in core**: table `task(id, hash, kind, params, params_key,
   status, lease_until, attempts, next_attempt_at, last_error, created_at,
   worker_id)`, unique `(hash, kind, params_key)` (decision 9). Enqueued after
   hashing when the hash has no result of that kind yet. Tasks are claimed
   with a lease (`status = leased`, `lease_until`, `FOR UPDATE SKIP LOCKED`);
   an expired lease returns the task to the queue, a reported failure
   schedules a retry with exponential backoff, an attempts cap leaves the task
   `failed`. Survives restarts; nothing is dropped.
3. **`byteburrow-worker` is stateless and context-free, and it connects to
   core** — core never calls the worker, so a worker can run anywhere that
   reaches core (same host, another host, behind NAT), and several workers can
   share one queue. The worker has no DB, no persistent state, no paths, no
   knowledge of users or storages; its config is its own env (core URL +
   worker token, model and LLM settings). It never touches a storage directly:
   content comes from core by task id. Control travels over a WebSocket, data
   over separate HTTP requests (*Worker protocol* below):
   - `GET /api/worker/ws` — the control channel: the worker's hello, core's
     assignments, heartbeats, failures, cancels.
   - `GET /api/worker/tasks/{task_id}/content` → the file bytes, streamed
     (Range supported). The task id is opaque — no hash or path leaves core.
   - `POST /api/worker/tasks/{task_id}/result` — JSON per kind, or
     `multipart/form-data` for thumbnails. Core validates it, stores it in
     typed tables (ADR 0020 for faces) and completes the task.
   Inside, the worker may orchestrate its own sub-services (llama.cpp
   `/v1/chat/completions`, OpenAI-compatible) — orchestration is allowed,
   state is not.
4. **Worker offline → wait.** Core does no image work; worker-only tasks
   (`thumbnails`, `faces`, `analyze`) stay queued until a worker takes them,
   and clients show a type icon until the thumbnail exists. Only `metadata`
   and `audio_meta` fall back to core while no worker serving them is alive.
5. **Ops live inside the worker, statically compiled — no `dlopen`.** Each op
   (`thumbnails`, `metadata`, `faces`, `analyze`, `audio_meta`) is a type
   implementing the `Op` trait in a module of the worker crate
   (`worker/src/ops/`), registered statically in `ops::all`; there is no FFI,
   no `unsafe`, no Rust-ABI coupling, no plugin-API crate, no registry/loader
   layer and no per-op crates. Each op is its own task kind and decodes the
   content it needs. Models run in the worker (faces: tract, ADR 0020) or as
   HTTP services the worker calls (llama.cpp); **out-of-tree extensibility is
   HTTP**, not `.so`: a third-party model is a service the worker calls, or a
   whole alternative worker implementing the same stateless contract. Every
   tunable comes from the worker's own config with a built-in default;
   invalid values fail loudly at startup. Every embedding carries
   `model_id`/`model_version`/`dim`.
   Core has no `src/plugin`, `libloading`, `plugin_dir`,
   `make build-plugins`, `BYTEBURROW__PLUGIN__*` or `image` crate, and needs
   no worker config (workers connect to it).
6. `POST /api/face/rematch` is a queued core task (202), not run inside the
   request.
7. **Worker credentials**: a worker token is a separate credential kind
   (stored as a keyed hash like app passwords, ADR 0009/0014), created and
   revoked by an admin, valid **only** for `/api/worker/…` and only for the
   tasks it holds a lease on. Content requests count as data access of the
   task's storage owner for logging, but a worker token can reach no other
   API, path or file.
8. **Thumbnails: stored by core, served publicly, icon fallback by type.**
   Thumbnails the worker returns are stored by core under
   `BYTEBURROW__THUMBNAIL_STORAGE` (hash-sharded layout,
   `storage::thumbnail::get_thumbnail_path`) and served **without login** at
   `GET /thumbnail/{hash}/{size}`, outside `/api` and outside the share rate
   limit; there is no authenticated thumbnail route. Both segments are
   validated before any filesystem access — `hash` exactly 64 lowercase hex
   characters, `size` one of a fixed enum — else 400; missing → 404. The file
   is streamed with the right content type and `Cache-Control: public,
   max-age=31536000, immutable` (content-addressed, so it never changes). The
   SHA-256 content hash is the capability: unguessable without the file.
   Accepted consequences: anyone who already has a file can check whether this
   server holds a thumbnail of it; and because the content hash appears in
   every listing (including share listings), anyone who has seen a listing —
   including the recipient of a share that is later revoked or expires — keeps
   access to that file's thumbnails without login. This is accepted because,
   while they had access, they could already have downloaded the file itself.
   Every entry shows either its thumbnail or an icon by data type: listings
   expose the content type and whether a thumbnail exists, and the SPA and
   the HTML/Kodi index render the thumbnail when present, otherwise a bundled
   static icon for the type category (image, video, audio, PDF, text/code,
   archive, office document, 3D model, generic). The worker produces
   thumbnails for the content types its `thumbnails` op announces it renders
   (raster images, audio cover art, STL meshes; SVG — #155 —, video frames
   and PDF pages may follow) — core keeps no list of its own (*Implementation: thumbnails*
   item 5).
9. **Everything a task needs travels with the task; the worker has no
   access to the DB or to storages.** Examples beyond images: a video frame
   or PDF page, film metadata and poster, subtitles.
   - **Task parameters**: `task(hash, kind, params)`; dedup is per
     `(hash, kind, params key)` (generalises ADR 0020's per-model key), so
     e.g. subtitles in another language are a separate task. The assignment
     carries the params plus only the inputs the op needs — e.g. the file's
     base name for title/year parsing; never the full path, the storage or
     the hash.
   - **Content** is read through `GET /api/worker/tasks/{id}/content` with
     Range — a subtitle hash (first/last 64 KB + size) or one video frame
     never downloads the whole file.
   - **Where settings live**: deployment config and secrets (external API
     keys, model / llama.cpp URLs) in the worker's env — core never sees them;
     policy and preferences (subtitle languages, which storage is a film or
     series library, which ops are enabled) in core, sent per task; quotas of
     external APIs are state, so core rate-limits per kind and a worker
     report of a 429 reschedules the task.
   - **Results are stored by core only**: typed tables (e.g. `audio`,
     `video`), posters/frames in `THUMBNAIL_STORAGE` like thumbnails, and
     files that belong next to the content — subtitles as `Film.cs.srt` for
     Kodi — written into the user's storage by core through the single write
     path (ADR 0011).
   - **What triggers tasks**: rules in core by content type (video → frame),
     by library kind (films → metadata) and user actions (fetch subtitles in
     a language).
   - **Why no DB access**: a DB credential on the worker host would expose
     users, credential hashes, shares and permissions; it would bypass the
     single write path, dedup, GC, result validation and the face decisions
     (ADR 0020); and it would tie every schema migration to a lockstep worker
     deploy. This holds even when the worker runs on the DB host — the
     boundary is the `/api/worker/…` contract, not the location.

## To validate in the prototype before accepting

- Streaming a large original from core to the worker keeps Omnia memory
  flat (local storage; for an S3-backed object, ADR 0021, `content` may later
  redirect to a presigned URL).
- An idle worker connection (a ping every 30 s, a queue check every 5 s)
  keeps the router's CPU and DB load negligible; an expired lease is
  re-claimed exactly once.
- Peak worker memory per image ≈ one decode.

## Implementation: worker protocol (#118)

1. **Control over a WebSocket** `GET /api/worker/ws` (WSS when core is
   behind TLS; the worker takes `http(s)://` or `ws(s)://` core URLs and
   uses rustls). The upgrade carries `Authorization: Bearer <worker
   token>`; anything else is 401 and counts toward the ADR 0013 per-IP
   bucket. Messages are versioned JSON, `{"v": 3, "type": …}`
   (`api::PROTOCOL_VERSION`, `worker/src/api.rs`, compiled by both sides;
   core and workers are upgraded together, a worker of another protocol
   version cannot connect): worker → core `hello {ops, capacity,
   worker_version, models?, waits?, content_types?}` (`content_types`: per
   op, the content types it renders — `{"thumbnails": ["image/jpeg", …,
   "audio/*"]}`), `heartbeat {task_id}`, `waiting
   {task_id}`, `fail {task_id, error, retryable}`; core → worker `welcome
   {heartbeat_secs}`, `assign {task_id, kind, params, content_type, size,
   name?}` (decision 9: never path, storage or hash), `cancel {task_id}`.
   Keepalive is WebSocket ping/pong; a connection silent for 90 s is dead.
   TLS trusts the public webpki roots only: a core behind TLS must present
   a publicly trusted certificate (no custom CA option yet); on a trusted
   LAN or tunnel plain `ws://`/`http://` works.
2. **Core pushes, bounded by capacity.** Per connection, core claims due
   tasks of the kinds both the worker announced and core hands to workers
   (`queue::WORKER_KINDS`: `metadata`, `thumbnails`, `faces`, `analyze`,
   `audio_meta`) with the same `SKIP LOCKED` + lease claim as its runner,
   recording the holder in `task.worker_id`, never more than the worker's
   free capacity (`capacity` minus the tasks it holds — unexpired leases
   only, so a task the worker dropped frees its slot once its lease lapses).
   It refills on every queue wake (a `watch` channel, so the runner and every
   connection see each wake), when one of the worker's tasks finishes and on
   a steady 5 s poll (an interval, not reset by traffic). A `faces` task is
   claimed only for a model the worker announced, a `thumbnails` task only
   for content of a type it announced (or of a type no worker announces any
   more, to drop it — *Implementation: thumbnails* item 5). Tasks that need
   no worker after all (wrong type, content gone) are settled by core during
   assignment.
3. **Data over separate HTTP requests** with the same token, so a large
   original never blocks the control channel: `GET
   /api/worker/tasks/{id}/content` (the shared read API and response
   builder, Range) and `POST /api/worker/tasks/{id}/result`. Both answer 404
   unless the task is leased (unexpired) to the calling worker; the worker
   then drops the task without reporting a failure (its lease is gone).
   Content garbage-collected after the assignment completes the task in core
   (404); content changed outside ByteBurrow (re-hash pending) or vanishing
   while being read is a 409 the worker retries — the same outcomes as core's
   own run. A result is validated (coordinates, date within years 1–9999,
   `custom` shape and size), stored in the typed tables and the task
   completed in one transaction, fenced on the worker still holding the task
   (row locked) rather than on one exact `lease_until`: heartbeats travel
   separately and may renew the lease while the result is in flight.
4. **Liveness = the connection + `last_seen_at`.** A connected worker
   refreshes `worker.last_seen_at` every 30 s and at disconnect; its hello's
   kinds are stored in `worker.ops`, the content types its `thumbnails` op
   announced in `worker.thumbnail_types`. The worker likewise treats 90 s without
   a frame from core as a dead connection and reconnects. When the
   connection ends — closed, broken, silent, replaced by a newer connection
   of the same worker, or revoked — core returns all its leases to the queue
   at once (due immediately; the claim's attempt stays counted, so a task
   that keeps killing workers is failed after the attempts cap instead of
   looping — once the cause is fixed, the hash endpoint's `?mode=force`
   re-arms its `metadata` task); a panicking session releases them too. A
   revoke from another process (CLI) is noticed at the next 30 s refresh.
   Of two connections racing to replace a live one, the newest wins; a
   replacement of a live session is logged as a warning with the new peer's
   address (two hosts sharing one token would keep replacing each other —
   one token per host). A re-arm while a worker holds the task (attempts
   reset to 0 on the leased row; a claim always leaves ≥ 1) survives the
   worker's result or failure: the task is `pending` again. The worker's
   `capacity` bounds the ops running in its process: an op that outlives its
   task (cancelled, connection dropped) keeps its slot until it returns, and
   new assignments wait for a slot (heartbeated meanwhile); a re-assign of a
   task it is still running (its lease lapsed and core claimed it again) is
   ignored, and the next heartbeat renews the new lease. Core gives each
   frame it sends 10 s; a worker that stops reading is a dead connection.
   The worker's reconnect backoff starts over after every session that got
   past the welcome, however it ended.
5. **EXIF on the worker, core fallback.** One task kind, `metadata`, one
   storage path (`job::metadata::store`). Core's runner claims `metadata`
   only while no worker *announcing it* (`worker.ops`) was seen within
   `BYTEBURROW__WORKER_GRACE_SECS` (default 120; `0` never defers; any
   other value below 60 — twice the refresh interval — is refused at
   startup), so a worker running other kinds only does not stall it; `hash`,
   `face_rematch` and `geocode` always stay in core. The worker reads a large
   image by its 256 KiB head and whole only up to 256 MiB; an image over that
   with no EXIF in its head (large TIFF/RAW) fails permanently
   (`task.last_error`) where core's fallback would read it whole — the one
   divergence from core's results. The shared extractor drops out-of-range
   coordinates and dates and truncates long ASCII fields, so whatever it
   yields passes the result validation of item 3 on either path. Storing
   metadata with coordinates queues a core `geocode` task (the API key stays
   in core) — for core's own runs too.
6. **Worker tokens** (decision 7): table `worker(id, name unique, token_hash
   unique, created_at, last_seen_at, created_by, ops, thumbnail_types)`
   (migration `m20261228_000002_worker`, which also adds `task.worker_id`;
   `thumbnail_types` from `m20261231_000012_worker_thumbnail_types`), `bbwrk_` +
   32 random bytes stored as the ADR 0009 keyed hash like app passwords
   (ADR 0014). The `Auth` extractor rejects a worker token everywhere;
   `/api/worker/…` accepts nothing else. Managed by admins (session only) at
   `/api/admin/workers` — the token shown once, the list with `last_seen_at`
   and `connected` — and with `byteburrow worker add|list|revoke`. A revoke
   locks the worker row before releasing its leases and deleting it, so a
   concurrent claim either is released or fails on the deleted row.
7. **Packaging**: workspace member `worker/` (package and binary
   `byteburrow-worker`, no dependency on core). Its light `api` feature —
   the contract DTOs and the shared EXIF and media extraction — is what core
   depends on (`default-features = false`), so the router build gains no
   WebSocket client, HTTP client, TLS or image dependency from the worker.
   The default `client` feature builds the binary. Releases ship an x86_64
   musl `byteburrow-worker` tarball.

Validated by: `worker/src/api.rs` tests (envelope shape, round trips, no
path/hash in an assignment, unknown types refused), `worker/src/ops.rs` (a
large JPEG read by its 256 KiB head only, a huge image without EXIF in its
head failed permanently, non-images not fetched), `worker/src/exif/tests.rs`
(in-memory container, result validation incl. the date range),
`worker/src/http.rs` (404 = lease lost, 409 retryable),
`src/web/worker/data.rs` (a vanished file is a 409), `src/web/worker/hub.rs`
(a new session closes and waits for the old one; of two racing replacements
the newest wins), `src/auth/worker.rs` tests (token shape, revoke, failures
limited but a valid token still passes), `src/job/metadata.rs`
(`a_worker_result_is_fenced_on_ownership_not_on_one_lease`: stored despite
a renewed lease, refused for another worker or a finished task),
`src/job/queue/tests.rs`
(`core_defers_only_the_worker_kinds_a_live_worker_serves`), `src/config`
tests (a grace below 60 s refused),
`tests/integration/worker_api_integration.rs` (worker tokens rejected on
other APIs and other credentials on `/api/worker`, admin CRUD with the token
shown once, content/result only for the leasing worker, Range, validation,
the result completes the task and queues geocoding, stale content 409),
`tests/integration/worker_ws_integration.rs` (the real worker client
processes a task end to end; capacity respected, heartbeat for a foreign
task cancelled, `fail` frees the slot, disconnect and revoke release the
lease at once, `last_seen_at` liveness, an expired lease frees its slot),
and `tests/integration/worker_grace_integration.rs` (core leaves `metadata`
to a live worker serving it, runs it when the live worker serves none and
when the worker serving it was last seen outside the grace window).

## Implementation: thumbnails (#119)

Decision 8 with the decision-4 rule (worker offline → wait, icons meanwhile).

1. **Task kind `thumbnails`**, worker-only: in `queue::WORKER_KINDS`, never
   in `CORE_KINDS`, so core's runner never claims it — not even with no
   worker (no grace-window fallback). It is queued with `metadata` by
   `queue::enqueue_content` (the write path, copy, the re-hash of a
   scan/inotify change) for content whose **detected content type** —
   `storage::detect(name, header, size)`, stored in `entry.content_type` at
   write time (ADR 0011) — the workers announced (item 5); deduplicated per
   hash like every content kind. Magic bytes decide the format family and
   the extension only refines
   within it (a JPEG named `.txt` is a JPEG; a TIFF header named
   `.nef`/`.dng`/… is that camera RAW, else a TIFF; ISO-BMFF goes by its
   `ftyp` brand, so a HEIC named `.mp4` is HEIC, an unknown brand takes an
   ISO-BMFF extension or an audio/video/image one without a signature of its
   own). Two text-borne formats are told by their content (`content_type/
   sniff.rs`, header of 4 KiB): **SVG** when, after an optional BOM,
   whitespace, XML declaration, processing instructions, comments and
   DOCTYPE, the first element is `<svg`, or a prefixed `<p:svg` whose start
   tag binds `xmlns:p` to the SVG namespace — whatever the name; a prolog
   the whole file ends in or another first element is no SVG, whatever the
   name; a prolog (or the prefixed root's start tag) running past the
   header of a longer file leaves the root unseen — SVG only under a `.svg`
   name and when the file starts as XML (`<?xml`, `<!--` or `<!DOCTYPE
   svg`), else unclaimed; **STL**
   (`model/stl`) as an ASCII solid (`solid` followed within the header by
   `facet normal` or `endsolid` — whatever the name —, or `solid` alone
   under a `.stl` name) or, under a `.stl` name, a binary mesh, which has no
   signature: exactly `84 + 50 n` bytes for the triangle count `n` (u32 LE at
   offset 80). The name-only display hint readers show for a file never
   read (ADR 0011, `display_type`) is never stored and never queues a task;
   only bytes recognising nothing leave the type to the extension, and only
   to one without a signature of its own (text, JSON, source, …) — a text
   named `.jpg`, an empty `.nef`, a `.svg` without SVG markup or a `.stl`
   that is neither kind of mesh is `application/octet-stream`. Content of a
   type no worker announced (HEIC, RAW, video, PDF, SVG today) gets no
   thumbnail task — an icon. A rename that changes the extension re-detects
   the type from the file's bytes and queues by the new one. Assignment
   re-runs `detect` on the bytes and name of the entries holding the hash,
   preferring one whose type the worker announced (one hash may be `x.tif`
   and `x.nef`), and drops the task (item 5) only when none is. The name never
   contradicts the bytes.
2. **Rendering** (`worker/src/ops/thumbnails.rs`): the `image` crate (six
   decoders only: JPEG, PNG, WebP, GIF — first frame —, TIFF, BMP), the
   embedded cover art of audio, and lossy WebP through libwebp (`webp` crate, built
   from bundled C sources and linked statically — no system library, the
   musl release builds it). Sizes `mini` 128, `small` 384, `large` 1280 px
   on the long edge (`api::THUMBNAIL_SIZES`), aspect kept, EXIF orientation
   applied, never upscaled — a small image yields its own size, so every
   size always exists; quality `THUMBNAIL_QUALITY` (default 80). Images
   over `THUMBNAIL_MAX_PIXELS` (default 100 MP) or the decoder's
   allocation limit fail permanently before their pixels are allocated.
   **Content over any renderer limit fails permanently by design** (owner
   decision, #119/#124) — not "no thumbnails": `task.last_error` says
   which limit, so the reason a real image has none stays visible, while
   clients show the type icon as for content without thumbnails. The
   thumbnail backfill (item 5) leaves such a task failed — it runs at
   every `serve` start and would otherwise retry it there each time; a new
   reference to the content re-arms it, like any failed task. Content that does not
   decode at all — an image signature over corrupt or truncated data — is
   the safety net's case: the worker posts the JSON result
   `{"v":…,"kind":"thumbnails","none":true}` (`TaskResult::Thumbnails`),
   core completes the task (fenced like any result) and records no
   `thumbnail` row — done, not failed. The worker logs the decoder's error
   (info, in the task's span), so a corrupt real image can be told from a
   non-image. Core never decodes or encodes an image — nor parses a mesh.
   **STL meshes** (`model/stl`, #124; `ops/thumbnails/stl.rs`) are drawn by
   the worker's own small software rasteriser (pure Rust, no dependency,
   musl/armv7-friendly): ASCII (`outer loop … endloop` of exactly three
   `vertex x y z`, other words skipped, the `solid <name>` line too) or
   binary (told as core's detection does: `84 + 50n` bytes plus at most
   4 KiB padding; a `solid` header does not make it ASCII), a fixed
   isometric view from the front-right-top corner (Z up), the model fitted
   and centred with a 1/32 margin on a transparent canvas of the largest
   size's long edge (the other side by the model's projected aspect), flat
   Lambert shading (one directional light + ambient, two-sided — STL
   normals and windings are unreliable, the stored normal is ignored) and
   a depth buffer; the other sizes are scaled from it like an image. Every
   cost is bounded before or while it is spent, linear in the input (the
   lesson of the dropped SVG renderer, item 6): content over 64 MiB fails
   before it is fetched; a binary header's triangle count is first checked
   against the file size — a count the size does not back is no mesh,
   nothing allocated — then against the 1 M-triangle cap; an ASCII mesh
   counts while it parses and stops at the cap; the rasteriser spends at
   most 2²⁸ pixel tests (per triangle one per row it spans plus the row's
   pixels between its edges, clipped to the canvas — a long sliver costs
   what it covers, not its bounding box), checked before each row's pixels
   (a bound on work, not on time: several times slower on armv7 than x86); memory is the
   triangles (36 B each), one canvas and one depth buffer at 1280 px
   (`stl::STL_LIMITS`). Over a limit → failed permanently with
   `last_error`, as above. Content that is no drawable mesh — neither
   layout, a truncated or malformed facet, an ASCII solid without its
   closing `endsolid` (cut between facets), a NaN or infinite coordinate, no
   triangles, a degenerate shape (one point, collinear triangles, a
   projection without area) — is the "no thumbnails" result. Coordinates
   are projected in `f64`, so giant or tiny finite ones fit like any other.
3. **Result = one `multipart/form-data` POST** to the result endpoint, one
   `image/webp` part per size, named by the size (`api::thumbnail_multipart`;
   the other kinds post JSON). Core (`src/web/worker/thumbnails.rs`)
   requires exactly the three known size names, each part `image/webp`, at
   most 2 MiB (`api::MAX_THUMBNAIL_BYTES`, enforced while the part streams;
   the route's body limit is the sum plus framing) and starting with
   `RIFF….WEBP` — else 400/413 and nothing is written. Then, in one
   transaction (`storage::thumbnail::store`): the hash lock, the fence on the
   worker still holding the task (a result for a lost lease writes nothing,
   404), the files — `{THUMBNAIL_STORAGE}/{h[0..4]}/{h[4..6]}/{h[6..]}_{size}.webp`,
   each through a temp file and a rename — and a `thumbnail(hash)` presence
   row (migration `m20261228_000003_thumbnail`), only while an entry still
   references the content. GC deletes the row in its transaction and the
   files after its commit.
4. **Public route and listings**: `GET /thumbnail/{hash}/{size}` as decision
   8 describes (`src/web/thumbnail.rs`; not in the OpenAPI spec, which
   documents `/api` only). Directory listings (owner, recipient, share
   token) carry `content_type` (the stored `entry.content_type` from
   `storage::detect`; for a file whose bytes were never read, a
   display-only hint by its name — `display_type`, never stored, never
   queueing) and `has_thumbnail`, photos `has_thumbnail` — joined from
   `thumbnail` with one query per listing, no filesystem probe. Icons are
   Lucide SVGs (ISC) in `frontend/public/icons/`, embedded on their own and
   served at `/icons/{category}.svg`; the HTML/Kodi index shows the mini
   thumbnail or the icon per row (`web::icons::category`; the SPA has the
   twin mapping; `model/*` is the 3D-model category, Lucide `box`; an SVG,
   which no worker renders (#155), shows the image icon).
5. **Which content gets thumbnails — announced by the workers.** Core keeps
   no thumbnailable list shared with the worker: the `thumbnails` op
   announces the content types it renders in its hello (`content_types`,
   per op; exact `type/subtype` or a whole `type/*`, lower case, at most 64
   — `api::is_type_pattern`; a malformed one refuses the hello; a worker
   offering `thumbnails` without announcing a type is not offered the kind —
   it would never be assigned a task, yet hold the effective set empty of
   the default). The worker
   today announces `image/jpeg`, `image/png`, `image/webp`, `image/gif`,
   `image/tiff`, `image/bmp`, `audio/*` (cover art) and `model/stl` (item
   2; `ops::thumbnails::RENDERED_TYPES`) — not SVG: rendering untrusted SVG
   in-process could not be bounded reliably, it is postponed to #155. Core stores each worker's
   announcement in `worker.thumbnail_types` at every hello, so the rule
   holds while no worker is connected (`job::thumbnail_types`):
   - The **effective set** is the union of `thumbnail_types` over the
     workers seen within the last 7 days (`worker.last_seen_at`,
     `thumbnail_types::ANNOUNCEMENT_DAYS`; a connected worker refreshes it
     every keepalive, so an upgrade or an outage shorter than that keeps
     its types queued). Revoking a worker deletes its row, and its types
     stop counting at once; a decommissioned (never revoked) worker's types
     lapse after the window, so their tasks stop waiting for it — a worker
     then drops them (below) — and the types are new again if it returns. While no such worker has announced any type the set is the
     fallback `thumbnail_types::DEFAULT_TYPES` — the six raster types and
     `audio/*`, what a worker rendered before types were announced.
   - Core queues `thumbnails` (`queue::enqueue_thumbnails`) for content whose
     detected type the effective set covers — a playlist never (text, no
     media; `api::is_playlist`).
   - A connection claims a `thumbnails` task only when an entry holding the
     content has a type the worker itself announced, so a worker that does
     not render SVG never takes an SVG's task — or when no type of the
     effective set covers the content any more (a rename re-typed it, its
     renderer was revoked or lapsed): the assignment then **drops** the
     task (`queue::discard`, fenced like a completion; a task re-armed while
     claimed is completed instead, so it runs again) rather than leaving it
     queued for nobody — without a row the content is simply not
     processed, and the backfill finds it once a type covers it. It drops
     it only when no stored `entry.content_type` of the hash is covered
     either (`thumbnail_types::stored_type_covered`): the backfill matches
     the stored types, so content whose re-detection differs from its
     stored type (an older markup-less `.svg` stored as `image/svg+xml`)
     would be re-queued by every pass and dropped again — such a task is
     completed (done, no thumbnail) instead. The effective set is read for
     a claim only when its kinds include `thumbnails`.
   - The **backfill** — the core task `thumbnails_backfill`
     (`thumbnail_types::backfill`) — queues `thumbnails` for every
     referenced content of a type the effective set covers that has no
     such task (playlists excepted; `job::backfill::enqueue_missing`). It
     is idempotent and runs (a) when a hello announces a pattern no worker
     seen within the window announced (an exact type no such pattern
     matched, a `type/*` not announced as such — never compared to the
     default, so after a narrow-only period that lapsed a worker
     announcing `image/jpeg` still triggers it): params key `""`, due now,
     queued with the announcement in one commit; (b) once more
     `AGAIN_SECS` (10 min) later: params key `again`, queued with a future
     `next_attempt_at` — the queue is the timer; and (c) at every `serve`
     start (`job::backfill::enqueue_at_start`, key `""` re-armed even when
     done). A run visits at most `BACKFILL_PAGES` (10) pages of 500 hashes
     and, with more left, re-queues its own pass due now — behind the core
     tasks already due, so with `TASK_CONCURRENCY` 1 a start-up pass over a
     large library never holds up the others for long; the next run starts
     over and finds only what is still missing. Done and failed
     `thumbnails` tasks are left alone: done
     without a `thumbnail` row is a normal outcome (audio without cover
     art, undecodable content), failed one over a renderer limit
     (item 2); only content with no task is queued.
   - **No write waits for a hello, and there is no exact race closure.**
     A write reads the effective set in the statement that takes its hash
     lock (`queue::enqueue_content` — no extra round trip; a rename's
     re-detection reads it with one query). A write that read the set just
     before an announcement committed, still open while the first pass
     scans, or a task dropped just after that pass, is missed by it — and
     caught by the delayed pass or the next `serve` start. A miss costs
     only a later thumbnail; the owner chose this over an advisory-lock
     handshake between writers and the backfill (#124).
   The protocol is v3 for the announcement; `faces` and `analyze` keep
   their own fixed set, the raster types the worker decodes
   (`api::RASTER_TYPES`).
6. **SVG is detected but not rendered** (#155): an in-process `resvg`
   renderer was built and dropped — four review rounds kept finding CPU
   and memory denials of service in untrusted markup (a Rust thread cannot
   be killed mid-render); when revisited, a child process with rlimits and
   a kill on timeout. SVG content is typed `image/svg+xml` (item 1), gets
   no `thumbnails` task while no worker announces the type, and shows its
   type icon.
   Content stored before #124 keeps the type detected then (a markup-less
   `.svg` stays `image/svg+xml` by name, a `.stl` whatever `mime_guess`
   said) until it is rewritten or rescanned; nothing re-detects it, which
   is acceptable before the first release since the database is recreated
   (#93) — such an `.svg` re-detected as another type has its task
   completed unrendered, not dropped (item 5), and the `model/stl`
   backfill misses an older `.stl` typed otherwise.

Validated by: `worker/src/ops/thumbnails/tests.rs` (fit maths, every
size WebP at its long edge, no upscale, EXIF orientation, every format,
alpha, pixel limit fails permanently, garbage and truncated images yield
no thumbnails; the op announces its types, STL yes, SVG not; an STL drawn
at the largest size with a transparent background and scaled, no mesh
none, over the size limit failed before the fetch),
`worker/src/ops/thumbnails/stl/tests.rs` (ASCII and binary cubes — also
under a `solid` header — give the same fitted, centred picture in three
shades; giant and tiny coordinates fitted alike; malformed or truncated
facets, NaN and infinite coordinates, degenerate shapes and an empty mesh
no thumbnail; a header count the size does not back no mesh; padding up to
4 KiB only; over the byte, triangle — binary by the header, ASCII while
parsing — or pixel-test limit failed permanently; a real header of a
million and one triangles refused before parsing, a flood of huge
triangles stopped by the pixel budget),
`worker/src/api/tests.rs` (type patterns, the hello's `content_types`),
`worker/src/client/tests.rs` (the hello announces the thumbnail types,
STL yes, SVG not), `src/job/audio_meta/tests.rs` (cover-art patterns: `audio/*` or
exact audio types only, playlists never),
`src/job/thumbnail_types/tests.rs` (coverage incl. `type/*` and
playlists, the default and when it applies, `LIKE` escaping, what counts
as newly announced — never hidden by the default),
`src/web/worker/ws/tests.rs` (types only with the `thumbnails` op, sorted
and deduplicated; malformed or too many refuse the hello; `thumbnails`
without types not offered),
`src/storage/content_type/sniff/tests.rs` (SVG by markup over any name, a
long licence comment within the header, a prefixed root bound to the SVG
namespace — not one bound elsewhere, under another prefix or unbound; no
SVG without its root seen in a whole file; a prolog past the header SVG
only under a `.svg` name and an XML start; UTF-16 markup through its
byte-order mark; ASCII STL by its keywords or the name, binary STL by
name and the size its triangle count says plus at most 4 KiB padding —
an empty mesh exactly 84 bytes, junk or huge padding not —, magic bytes still
winning), `tests/integration/thumbnail_types_integration.rs` (the
announcement stored; a new type queues the pass due now and the one ten
minutes later, the content stored before backfilled, then queued on
write, STL not; the worker assigned only its types, a direct claim with
another worker's types never returns the task; an announcement seen
again re-arms no pass; an offline worker's types still queue; a revoked
worker's types stop counting; a task dropped while its type was
unannounced is queued again when the type returns, and one dropped just
after the first pass by the delayed pass; a write still open across an
announcement and its first pass is caught by the delayed pass; every
`serve` start queues the backfill, which covers content written while
only a narrow worker was announced; a worker last seen beyond the window
no longer counts, the default returns, its return is new again, and a
type is new after a lapsed narrow-only period; a task whose stored type
is still covered while its bytes re-detect otherwise is completed, not
dropped, and no later pass re-queues it; a large pass continues in
bounded runs that re-queue themselves),
`src/storage/content_type/tests.rs` (`detect`: specific
signatures over any name, weak signatures, TIFF → RAW by bytes then name,
ISO-BMFF brands over the name, an unknown brand taking only a
signatureless media extension, ZIP/OLE/RIFF/EBML/ID3 families, BigTIFF and
RIFX/RF64, a name-only fallback that never claims a signed or sniffed
format, empty file; `display_type`: the stored type first, else the name
hint),
`worker/src/api.rs` and `worker/src/http.rs` (the multipart framing),
`src/web/worker/thumbnails.rs` (missing/duplicate/unknown size, non-WebP
part, oversized part 413, a body that fails to stream is a retryable 500),
`src/storage/thumbnail.rs` (path layout, hash/size validation, staged
writes; a rename failing midway leaves no file and no row of a first set
and keeps the row and placed files of a re-store), `src/storage/gc.rs`
(a late GC keeps files a `thumbnail` row claims again), `src/web/icons.rs`
(category mapping, every icon embedded), `src/job/queue/tests.rs`
(thumbnails never claimable by core), `src/web/worker/data.rs` (the "no
thumbnails" result), `src/web/index.rs`
(`rows_show_the_mini_thumbnail_or_the_type_icon`) and
`tests/integration/thumbnail_integration.rs` (only the default types queued
while no worker announced any, and core's runner never runs them; a task
re-typed to an unannounced type dropped by the worker; the public route without login, immutable
headers, 400 before any filesystem access incl. traversal, 404 when
missing; icons; invalid or foreign results write nothing; GC removes row
and files; a real worker renders, `has_thumbnail` flips, the index shows
the mini thumbnail), `tests/integration/security_hardening_integration.rs`
(no authenticated thumbnail route),
`tests/integration/thumbnail_requeue_integration.rs` (a rename queues
thumbnails only when the bytes allow an image — text renamed `.bmp` never,
a TIFF leaving the RAW family yes; force re-hash re-arms a failed
thumbnails task), `tests/integration/content_type_integration.rs` (a JPEG
uploaded as `.txt` is stored, listed, served and PROPFIND-ed as
`image/jpeg` and queued; a `.nef` TIFF is RAW with no task, an
extension-less TIFF a queued TIFF, a HEIC named `.mp4` HEIC, text named
`.png` and an empty `.jpg` `application/octet-stream` with no task; an
unindexed `foto.jpg` of text is listed and PROPFIND-ed with the hint
`image/jpeg` but stored as `application/octet-stream` with no task once
hashed; rename and copy retype and requeue; a re-hash types a file changed
outside; a "no thumbnails" result completes the task with no row; SVG and
STL told by their content on write), `tests/integration/thumbnail_integration.rs`
(`a_worker_renders_the_thumbnails_of_an_uploaded_stl`: once the real worker
announced `model/stl`, uploaded binary and ASCII meshes get WebP
thumbnails, an empty solid is done without a row).

## Implementation: faces (#120)

The `faces` op follows the thumbnails pattern: a worker-only kind (in
`WORKER_KINDS`, never in `CORE_KINDS`), queued by `queue::enqueue_thumbnails`
for the raster image types the worker decodes (`api::RASTER_TYPES`),
deduplicated per `(hash, kind, params key)` with
the embedding model identity as the key (ADR 0020 decision 3). The hello's
`models` field announces the face models a worker serves (`{"faces":
["sface/2021dec", …]}`); core claims a `faces` task for a connection only
when its model is among them, so a worker without the optional model never
sees its tasks. The assignment's `params` carry the model and — when the
image already has faces — those faces, so the op runs no detection (decision
9: still no path, storage or hash). The result is one JSON `TaskResult::Faces`
stored by `face::store` in one transaction fenced like every result. Model
files are fetched by the worker itself from pinned, SHA-256-checked URLs into
its cache on a background thread while the worker already serves its other
ops; once they load it reconnects and announces `faces` in a new hello, and
a worker whose models fail to load never announces it. Details and tests:
ADR 0020 "Implementation (#120)".

## Implementation: colours and keywords — `analyze` (#121)

1. **One worker-only kind, `analyze`**, returning colours *and* keywords
   (`api::KIND_ANALYZE`): in `WORKER_KINDS`, never in `CORE_KINDS`, queued
   by `queue::enqueue_thumbnails` (so also by the per-file `force` re-run)
   for the raster image types the worker decodes — JPEG, PNG, WebP, GIF,
   TIFF, BMP (`api::RASTER_TYPES`) — and assigned for those
   (`is_raster_image`). Every worker build announces it.
2. **Colours** (`worker/src/ops/analyze/colors.rs`): the image (EXIF
   orientation applied, the `THUMBNAIL_MAX_PIXELS` limit) reduced to 64 px
   on its long edge, every opaque pixel named by its nearest colour of a
   fixed 29-name palette (`api::PALETTE`, CIELAB ΔE76), the three most
   frequent names with their pixel shares (floored to 0.001, so they never
   sum over 1).
3. **Keywords** (`worker/src/llm.rs`): llama.cpp's OpenAI-compatible
   `POST {LLM_URL}/chat/completions` — the image downscaled to 512 px on
   its long side as a JPEG data URL in an `image_url` part, a prompt asking
   for a JSON array of short lowercase English keywords. **Precision over
   recall** (owner decision): no keyword is better than a wrong one, so the
   prompt asks only for keywords the model is confident are clearly visible,
   presents about 5 as a soft suggestion — not a target — and allows 0–20,
   tells it to answer `[]` when unsure and never to guess or invent context
   it cannot see (places, names, dates, events). A valid empty array is *no
   keywords*: stored as such (replacing older ones), the task done;
   `temperature` 0.2, `max_tokens` 300, `chat_template_kwargs:
   {enable_thinking: false}`. The first JSON array of strings in the
   answer counts (code fences and prose around it are skipped); keywords
   are lowercased, stripped of every character but letters, digits and
   `` -'&./`` (symbols, emoji, zero-width and bidi format characters),
   whitespace-collapsed, trimmed of anything but letters and digits at both
   ends (none left: dropped), at most 40 characters (longer ones dropped),
   deduplicated, at most 20 (`api::normalize_keywords`); a `?keyword=`
   longer than 40 characters is refused with 400.
   Configuration: `BYTEBURROW_WORKER__LLM_URL` (unset = no LLM),
   `__LLM_MODEL` (the request's `model`, omitted when unset),
   `__LLM_API_KEY` (a `SecretString`, sent as Bearer, never logged, no
   `_FILE` variant), `__LLM_TIMEOUT_SECS` (whole request, default 60).
4. **LLM failure semantics**: no LLM configured, a timeout, a transport or
   HTTP error, an unreadable response or an answer without a usable list
   (no JSON array, or a non-empty one with no usable keyword) all mean
   *no keywords* — the result carries the colours with `keywords`
   absent and the task ends `done` (no retry for keywords; a forced re-run
   fills them in later). A worker without an LLM still announces `analyze`
   and returns colours only. Content that does not decode completes with an
   empty result (the thumbnails rule); an image over the pixel limit fails
   permanently.
5. **The LLM call never holds a CPU slot**: `Op::run_staged` returns the
   call as a `Staged::Wait`, which the client runs after the op's
   `capacity` permit is released, on a blocking thread under its own bound
   (one LLM request at a time per worker), then posts the result; the task
   stays in the running set and is heartbeated throughout. A worker whose
   ops wait (an LLM configured) declares `waits: 1` in its hello and sends
   `waiting {task_id}` when a task enters its wait. Up to `waits` such
   tasks no longer count against `capacity`, on both sides: the client's
   `admit` and core's `fill` (`web/worker/ws/room.rs`, over the worker's
   leases and the session's waiting set, pruned to them) both subtract
   them, so thumbnails, metadata and faces keep flowing while the LLM is
   slow. To keep `analyze` tasks from queueing for the LLM inside the
   capacity, core gives such a worker at most `waits` `analyze` tasks at
   once (claimed apart from the other kinds). A worker without an LLM
   declares no `waits` and runs `analyze` as a plain CPU op.
6. **Result and storage**: one JSON `TaskResult::Analyze` (`colors`
   `[{name, share}]`, optional `keywords`), validated by core
   (`AnalyzeResult::validate`: at most three distinct palette names,
   shares finite in 0..1 summing to at most 1, at most 20 distinct
   normalised keywords — else 400, nothing stored) and stored by
   `job::analyze::store` in one transaction fenced like every result: the
   colours replace `meta.custom.colors`, keywords — when present — replace
   `meta.keywords`; tags, EXIF and the face contact array are untouched,
   and an empty part keeps what was stored. There is no `photo.keywords`
   column (migration `m20261229_000006_drop_photo_keywords`); the photo API
   reads keywords and colours from `meta` and filters its listings by
   `?keyword=` (English full-text search, item 7; the query is first
   normalised like the keywords — `normalize_keyword`; nothing left is no
   filter) and `?color=` (a palette name, 400 otherwise), scoped by
   `ContentAccess` — per date bucket (`/api/photo`, `/api/photo/list/…`) or,
   the Photos page's search, across the whole library: `GET
   /api/photo/search` (every date and the undated photos, newest first,
   undated last, paginated like the other lists — the `Page` fields,
   `?page=&per_page=`, at most 200; a page may come back short of its SQL
   `total` when a share-only hit does not resolve inside its share, like the
   face lists — plus `filtered`: `false` when no filter applied, e.g. a
   keyword of stopwords only, so the SPA keeps its date view).
7. **Backfill and indexes**: images stored before `analyze` existed get it
   from the core task `analyze_backfill` (`job::analyze::backfill`), queued
   once at `serve` start like the face backfill (a done one stays done): it
   queues `analyze` for every referenced image hash that has no `analyze`
   task. The `?color=` filter is served by the GIN index `idx_meta_custom`
   (`jsonb_path_ops`, migration `m20261229_000007_meta_custom_index`). The
   `?keyword=` filter is full-text search with the `pg_catalog.english`
   configuration, every query word a *prefix* of a stemmed keyword word
   (`sun` finds `sunset`, `bea` and `beaches` find `beach`) and every word
   required (AND, across the photo's keywords). The query's lexemes are
   computed first in a small query (`to_tsvector('pg_catalog.english',
   $1)`); none (stopwords or symbols only) means no keyword condition at
   all, otherwise they are quoted into `'lex':* & …` (quotes and
   backslashes doubled — data, never operators), bound and cast, and the
   listing carries only `"photo"."hash" IN (SELECT … WHERE
   meta_keywords_tsv(m.keywords) @@ $1::tsquery)`, a semi-join served by
   the GIN expression index `idx_meta_keywords_tsv` (migration
   `m20261229_000008_meta_keywords_fts`). `meta_keywords_tsv(text[])` is an
   IMMUTABLE SQL wrapper over `pg_catalog.to_tsvector('pg_catalog.english',
   pg_catalog.array_to_string(…))`, schema-qualified so no `search_path`
   changes it, created with `OR REPLACE` because `Migrator::fresh` drops
   tables and types but not functions — an expression index, not a stored
   column, so it can never go stale.

Validated by: `worker/src/api/analyze/tests.rs` (palette, result
validation, keyword normalisation), `worker/src/ops/analyze/tests.rs`
(palette self-consistency, ranked shares of opaque pixels, colours only
without an LLM, a 512 px JPEG to the LLM and its keywords in the result, a
failing LLM keeps the colours, undecodable and oversized content),
`worker/src/llm/tests.rs` (request shape against a mock server, HTTP
error, timeout and unusable answers are errors, an empty array is no
keywords, the precision prompt, robust parsing, the key never shown),
`worker/src/config.rs` (LLM settings, no `_FILE` variant, redacted
`Debug`), `src/job/queue/tests.rs` (`analyze` never claimable by core),
`src/web/photo/filter.rs` (colour reading, filter validation; the SPA's
palette equals `api::PALETTE`), `tests/integration/analyze_integration.rs`
(queued for images only and never run by core; invalid or foreign results
store nothing; a stored result keeps tags and other custom keys; a result
without keywords keeps the stored ones; an empty result completes with
nothing stored; the photo listings carry and filter by keywords and
colours, alone and combined, scoped; the colour filter's index exists; an
`analyze` result with an empty keyword list stores no keywords and
completes), `tests/integration/photo_search_integration.rs` (the
library-wide search spans years and undated photos in order, stems, matches
word prefixes, needs every word, treats tsquery syntax as data, ignores
stopwords/symbols-only queries with `filtered: false`, filters by colour,
paginates, follows keyword updates, is scoped — a share recipient sees
only the share, and a page short of its SQL total when the share root is
gone; `EXPLAIN` of the statement built from `PhotoFilter::condition`, with
`enable_seqscan = off`, uses `idx_meta_keywords_tsv`),
`tests/integration/schema_baseline_integration.rs` (`Migrator::fresh`
runs twice; `down` leaves no function),
`tests/integration/analyze_worker_integration.rs` (the real worker client
with a mock LLM: a failing LLM still stores the colours and completes the
task; a forced re-run fills the keywords in; with capacity 1 and an LLM
that does not answer, other images' metadata and thumbnails still run,
the waiting `analyze` keeps its lease, no second one is assigned, and both
end done; the backfill queues `analyze` for an image without one, once),
and `worker/src/client/tests.rs` and `src/web/worker/ws/room.rs` (waiting
tasks leave the capacity up to the wait budget, at most `waits` `analyze`
leases; a task cancelled or orphaned by its session's end skips its wait
and leaves the permit, and `finish` neither waits nor posts for a gone
task — `worker/src/client/spawn.rs`: an LLM call already in flight cannot
be aborted, blocking `ureq`, and runs out under its timeout without
posting; every spawn has a run number, so a late event of a cancelled run
never touches the same task assigned again).

## Implementation: audio tags and video probe — `audio_meta` (#99)

For the UPnP/DLNA Music and Movies libraries (ADR 0022).

1. **One kind, `audio_meta`** (`api::KIND_AUDIO_META`), in `WORKER_KINDS`
   **and** in `CORE_KINDS`: like `metadata` (*Worker protocol* item 5),
   core's runner runs it itself only while no worker announcing it was seen
   within `WORKER_GRACE_SECS` (`queue::claimable_core_kinds`), independently
   of `metadata`. It is queued by `queue::enqueue_thumbnails` (so also on a
   rename that re-detects the type and by the per-file `force` re-run) for
   audio and video content (`api::is_media`: `audio/*`, `video/*` as
   `storage::detect` stores them, playlists excepted — `api::PLAYLIST_TYPES`,
   `.m3u`/`.pls`/… typed by extension, are text, no media; also out of the
   backfill and from `thumbnails`), and assigned for those types
   only (`web/worker/assign.rs`).
2. **Shared extraction** (`byteburrow_worker::media`, in the light `api`
   feature like `exif`, so core's fallback and the worker produce the same
   result): audio tags and properties with `lofty` 0.26 (pure Rust, no
   default features — no ID3v2 compression, no `flate2`): title, artist,
   album, album artist, track and disc number, genre, year (the tag's date,
   else a leading four-digit `Year`), duration, and whether any picture is
   embedded; text has control characters removed, is trimmed and cut to 256
   characters (`api::clean_text`), numbers out of range are dropped. Video:
   our own light probe — MP4/QuickTime walks the top-level boxes by their
   headers and reads only `moov` (≤ 32 MiB): `mvhd` for duration and
   creation time, the `tkhd` of the first track whose `hdlr` is `vide` for
   the resolution; Matroska/WebM reads the EBML header's DocType and walks
   the segment up to the first cluster: `Info` (TimestampScale, Duration,
   DateUTC) and `Tracks` (the first video track's PixelWidth/Height). Any
   other format (AVI, MPEG-TS, …) and any parse failure are *no data*: the
   task completes with an empty result.
3. **Reads** go through `Read + Seek`: the worker's `media::RangeReader`
   over ranged content requests (256 KiB blocks, four cached, at most
   128 MiB fetched per task — a crafted file cannot make it read a whole
   video); a failed request fails the task (retryable, or dropped on a lost
   lease) whatever the parser made of it. Core's fallback reads a local
   file (positioned reads) and an S3 object (`Storage::read_range`)
   through the same `RangeReader` and its 128 MiB budget (`block_on` from
   the probe's blocking thread; the runner's thread drives the runtime
   meanwhile).
4. **Result and storage** — **dedicated tables** (owner decision), not
   `meta.custom`: `TaskResult::AudioMeta` `{audio?, video?}`, validated by
   core (`AudioMetaResult::validate`: clean text, track/disc 1–9999, year
   1–9999, duration ≤ 100 days, sides 1–65535, a known container,
   `recorded_at` within 1900–2200 — else 400, nothing stored) and stored by
   `job::audio_meta::store` in one transaction fenced like every result
   (under the hash lock, only while an entry references the content, the
   task completed in the same transaction): upserts (`ActiveModel` +
   `ON CONFLICT (hash)`) of `audio` (`hash` PK, `title`, `artist`,
   `album`, `album_artist`, `track`, `disc`, `genre`, `year`,
   `duration_ms`, `has_cover`; indexes `(COALESCE(album_artist, artist),
   album)`, `album`, `genre`) and `video` (`hash` PK, `container`,
   `duration_ms`, `width`, `height`, `recorded_at`; index `recorded_at`) —
   migration `m20261230_000011_dlna_media`. Both are garbage-collected with
   the content (`storage::gc`).
5. **Cover art as the audio's thumbnails**: the worker announces `audio/*`
   among its thumbnail types (*Implementation: thumbnails* item 5), so an
   audio file also gets a `thumbnails` task (worker-only). For audio
   content the `thumbnails` op
   renders the embedded picture (the front cover, else the first) through
   the same decoder and WebP renditions as an image, stored as the
   thumbnails of the audio hash (`thumbnail` row, public route); no picture
   is `none: true`. Core never decodes the picture, so the fallback only
   records `has_cover`. Only a worker announcing audio types takes such a
   task, so one that would decode audio as an image (and report `none:
   true`) never sees it. The tags read keeps the pictures in memory for `has_cover` (lofty 0.26
   cannot tell a picture is there without reading it —
   `read_cover_art(false)` drops the frames, and its global allocation limit
   would fail the whole parse); it is transient, one task at a time on the
   Omnia's core fallback (`TASK_CONCURRENCY` 1).
6. **Backfill**: `audio_meta_backfill`, a one-off core task queued at
   `serve` start (`queue::enqueue_backfill`, like `analyze_backfill`; both
   share `job::backfill::enqueue_missing`), queues `audio_meta` for every
   referenced audio or video hash that has none, and `thumbnails` (the
   embedded cover art) for every audio hash of a type the effective
   thumbnail set covers that has none.

Validated by: `worker/src/api/audio_meta.rs` (text cleaning, validation,
media types), `worker/src/media/tests.rs` and `worker/src/media/reader.rs`
(an ID3v2.4 MP3 with every tag and its cover, a FLAC's Vorbis comments and
STREAMINFO duration, an MP4 probed past its media data, WebM/Matroska up to
the first cluster, unknown and broken content without data, a large MP4
probed through two ranged blocks, out-of-range values dropped, block
caching and fetch errors), `worker/src/ops/audio_meta.rs` (the op's result;
a lost lease fails the task), `src/job/queue/tests.rs` (`audio_meta`
deferred to a live worker serving it, independently of `metadata`),
`tests/integration/audio_meta_integration.rs` (queued with cover-art
thumbnails for audio, never `analyze`; core's run on a local file and on an
S3 object; the video row; GC of both rows; a worker result validated, a
foreign kind refused, stored once and fenced; the backfill re-queues
both `audio_meta` and the cover-art `thumbnails`; core runs it only while
no worker serving it is alive) and
`tests/integration/schema_baseline_integration.rs` (the new tables follow
the naming conventions).

## Consequences

- The Omnia build has no `image`, `libloading`, plugin API or ML
  dependency; peak memory is bounded by streaming I/O, not image size.
- The worker is trivially replaceable/scalable and testable in isolation
  (against a fake core). Several workers can share the queue; core never
  needs to know where they run.
- Core has an inbound worker API to secure (decision 7); in exchange the
  worker needs no listening port reachable from core.
- Retries, backoff and ordering live in core (simple, single loop).
- Processing is eventually consistent; a powered-off PC means no new
  thumbnails, faces or colours/keywords until it returns (EXIF and audio
  tags fall back to core).
- A new thumbnail renderer needs no core release: the worker announces the
  type, core queues and backfills it. Core cannot tell a worker that
  announces a type it renders badly; the type list is the worker's word.
- Content written around an announcement may wait for its thumbnail until
  the delayed backfill pass (10 min) or the next `serve` start; every
  start scans the referenced content of the announced types for a missing
  task, in bounded runs that let other core tasks through.
- A backlog of `thumbnails` tasks only an offline worker may take (its
  types still count for 7 days) stays `pending` and due, so every claim
  of a connected worker skips over it: the claim's `EXISTS` over `entry`
  per candidate grows with the backlog. Acceptable for a home library;
  if it ever shows, park such tasks (a later `next_attempt_at`) instead of
  filtering them on every claim.
- Adding an op means a worker module + rebuild; runtime `.so` loading is
  given up deliberately. If third-party binary plugins are ever needed,
  that is a new ADR with a C-stable ABI.
- Re-processing after a model change = re-enqueue tasks of that `kind`.
