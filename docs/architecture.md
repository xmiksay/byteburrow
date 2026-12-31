# ByteBurrow — Architecture Reference

Deep reference for ByteBurrow's module layout, request flow, and key patterns. See [`../CLAUDE.md`](../CLAUDE.md) for the project brief, build commands, and engineering rules. Decisions behind *why* things are shaped this way live in [`adr/`](adr/).

## Backend Structure

- **`src/web/`**: Axum HTTP layer
  - `access.rs` — content reached by hash (#109): `ContentAccess` (admin → all; otherwise whole storages — owner, default group — plus the roots of the caller's unexpired shares elsewhere) builds the SQL filters `entry_filter` / `hash_filter` (`entry.storage_id = ANY(full)` or a path-prefix match on share roots bound as three arrays via `unnest`, `%`/`_` escaped — constant bind count) used by the photo listing, the face listing (paginated in SQL; a page may come back short, `total` by the SQL rule) and the cluster listing (`size`/`revision` by the SQL rule — a cluster reachable only through a symlink leaving a share is listed with its size but no sample faces), the contact face counts (SQL only — an upper bound with a symlink leaving a share, as their OpenAPI docs say), `require_hash_access` (meta — fast path: one query for an entry in a storage the caller reaches whole, share roots loaded only on a miss) and the face mutations (`write`); `first_reachable` additionally requires an entry reached only through a share to resolve inside its root, so a symlink in the share pointing elsewhere does not count; the photo listings use `reachable_preferring_write` (`access/resolve.rs`) — one pass that prefers an entry the caller may change, each (entry, share root) resolved once. `access/resolve.rs` (`RootCache`) keeps the storage wrappers and resolved share roots (`storage::ShareBound`) for the whole request — one storage query and one root resolution each, however many items; a root gone from disk, one the server may not resolve (EACCES — the same as below a root: hidden) or one leaving the storage reaches nothing (logged once). A root that failed with a real I/O error is cached as failed, so a later `Fail` check in the same request still answers 500 after a `Skip` one. A real I/O error (EIO, ESTALE, ELOOP, …) on a root or an entry follows `OnIoError` (#112): `Fail` — a 500 — in the single-item checks (`reaches_hash`/`require_hash`: meta, face mutations) and in cluster naming (`reachable_hashes` with `Fail`), `Skip` — logged, that root or entry reaches nothing, the rest is returned — in the listings (`reachable_hashes` with `Skip`: face and cluster lists; the photo listings). `received_shares` is the one query builder for "unexpired share where I am a user or group recipient", shared with `has_share_for_storage` and `share_roots_for_path`
  - `mod.rs` — `routes()` assembles every route (API under `/api` with a JSON 404 fallback, DAV, public links `/s/`, Swagger, SPA fallback); `run()` adds the CSRF/CORS/security-header layers and serves it. Integration tests that need the real nesting use `routes()`. The rest of the web core sits beside it, one concern per file and re-exported from `web` so handlers keep using `crate::web::…` / `super::…`:
    - `error.rs` — `ApiError` + its `IntoResponse`, `ErrorResponse`, `MessageResponse` / `message(..)`, the `bad_request(..)`, `forbidden(..)`, … constructors and `INTERNAL_BODY`
    - `pagination.rs` — `Pagination` (`?page=&per_page=`, clamped) and the `Page<T>` envelope
    - `authz.rs` — `require_admin`, `user_group_ids`, `require_storage_access`, `accessible_storages` (every storage the caller can access as one `Condition` — owned/default-group storages or a `SELECT DISTINCT entry.storage_id` subquery over the received shares —, which `GET /api/storage` filters, counts and pages by in SQL), `storage_path_access` (returns `storage::PathAccess`) / `require_storage_path[_write]_access`, `require_entry_owner`
    - `db.rs` — `*_name_taken` / `storage_path_taken`, `insert_or_err` / `save_or_err`, `apply_optional`, `require_{user,group,contact}_exists`
    - `security.rs` — the stateless CSRF guard (`Sec-Fetch-Site`, `Origin` fallback), `security_headers` (nosniff, frame-deny, no-referrer, CSP, HSTS on https) and `build_cors_layer`
    - `openapi.rs` — the `ApiDoc` derive and `openapi_json()`; `meta.rs` — `health` / `version`; `frontend.rs` — the `rust_embed` `frontend/dist` assets and the SPA fallback
  - Route modules: `user.rs` (admin CRUD; login/logout/me/password in `user/session.rs`), `app_password.rs`, `group.rs`, `storage.rs`, `entries.rs`, `shares.rs`, `share_by_id.rs`, `share_token.rs`, `share_public.rs`, `index.rs`, `tag.rs`, `photo.rs` (each `PhotoResponse` carries `can_write` — the caller may change its tags: admin, a whole storage, or a writable share root the entry resolves under; `storage_id`/`path` then name such an entry, #112 — + `photo/filter.rs`: the `?keyword=`/`?color=` filters — keyword = English prefix full-text search over `idx_meta_keywords_tsv`, lexemes computed first —, keywords and colours read from `meta`; `photo/search.rs`: `GET /api/photo/search`, the filters across the whole library, paginated, with `filtered`; #121), `face/`, `thumbnail.rs`
  - `thumbnail.rs` — public `GET /thumbnail/{hash}/{size}` (#119, ADR 0010 decision 8): no login, outside `/api` and the share rate limiter; one `{*rest}` catch-all (plus bare `/thumbnail` and `/thumbnail/`) so anything but a 64-lowercase-hex hash and a known size (`mini`/`small`/`large`) is a 400 before any filesystem access; missing → 404; the WebP streamed with `Cache-Control: public, max-age=31536000, immutable`. Not in the OpenAPI spec (it documents `/api`). Also mounts `icons.rs` — `GET /icons/{category}.svg`, the Lucide type icons (ISC) of `frontend/public/icons/` embedded on their own (`rust_embed`, so they exist without a frontend build), and `icons::category`, the content-type → category mapping of the HTML index (twin of the SPA's in `frontend/src/utils/file.ts`)
  - **Storage API (ADR 0016, #90)** — JSON routes take the path as a `?path=` query (no verb segments, no root twins); only raw bytes, the index, public links and DAV keep the path in the URL:
    - `storage.rs` — `/api/storage` router (handlers in `storage/crud.rs`: storage CRUD — `create` shared with the CLI —, the update in `storage/update.rs`, bodies in `storage/dto.rs` (`backend`, `s3` settings shown to admins only, `dlna` — the UPnP/DLNA opt-in, ADR 0022, `false` unless set on create or update), `storage/s3.rs`: S3 settings — validation (400), one writer per bucket prefix (409), bucket/prefix fixed once the storage has entries (409, checked again in the update's transaction with the storage row locked `FOR UPDATE` — writers hold `FOR KEY SHARE`, #133), the connection check (422), the secret write-only and encrypted to the row, kept on an edit without one; `storage/maintenance.rs`: `POST /{id}/scan`, `POST /{id}/hash?path=&mode=` (admin); `storage/lookup.rs`: `meta/{hash}`)
    - `scope.rs` — the `Scope` extractor (shares as an auth scope): a route with `{id}` → *(logged-in principal, storage)*; otherwise the `X-Share-Token` header → *(share root, storage, permission)*. Handlers pass client paths through `Scope::read` / `write` / `write_entry`, which `safe_path`-validate, map to a storage path and authorize (ADR 0005 helpers for principals — `storage_path_access` returns `PathAccess::Share(root)` when access comes only from a share and then also requires the path to resolve inside that root, the index lists within it; for tokens: joined under the share root and `Storage::resolves_within` it (a symlink in the share cannot widen it) + `can_write`; nobody whose access comes only from a share may remove/move that share's root — a token holder its empty path, a logged-in caller must also be able to write the parent). `client_path` / `client_entry` map back, so a token holder sees share-relative paths only and no storage, entry or owner ids. `safe_path::Wildcard` extracts a raw route's `{*path}` (empty when absent)
    - `entries.rs` — one handler per operation, mounted on both `/api/storage/{id}/…` and `/api/share/…`: `GET/POST/PATCH/DELETE entries[?path=]` (list — bounded like the index: no upload temp files or symlinks leaving the share/storage, and no ignored names for share-bounded callers; the directory check is the kind-only `Storage::kind`; `storage_id` and the entries' ids are `null` for a token holder —, create `{path, entry_type, notify}`, rename `{path}`, remove), `GET/PUT raw/{*path}`; `PUT entries/tags?path=` on the storage routes only (`?download=1` → `Content-Disposition: attachment`; uploads stream through `Storage::put`)
    - `shares.rs` — `GET/POST /api/storage/{id}/shares?path=` (entry owner), `GET /api/shares` (mine, by `owner_id`), `GET /api/shares/with-me` (storage id + root path + `entry_type`, the entry's `hash` and `has_thumbnail` — the only place a single-file share's thumbnail shows, as it has no listing — no token; recipients then browse with the storage routes; `hash` is on every `ShareResponse`, `has_thumbnail` looked up only here); `share_by_id.rs` — `GET/PUT/DELETE /api/shares/{id}` (entry owner; update/delete need a session). Owner reads over a session carry the public-link `token`, so the link can be copied at any time; an app password gets `token: null` (ADR 0014). `PUT` without `expires_in_days` keeps the current expiry (`0` clears it). An expired share grants its recipients nothing (`storage_path_access`, `access::ContentAccess`, `has_share_for_storage`)
    - `share_token.rs` — `/api/share` router for token holders (`GET /` info: name, type, write flag, expiry — never the storage path; entries, `raw[/{*path}]`; no tags route — they are global per-hash `meta`, so `/api/share/entries/tags` is 404/405; the tags handler's 403 for a token scope is defence in depth), `PUT /raw` updates a writable *file* share; the `Scope` extractor's token lookup is rate-limited like `/s/` (`rate_limit::share_token_lookup`); `ShareTokenPaths` derives its OpenAPI operations from the storage routes (`id` dropped, `X-Share-Token` header added)
    - `share_public.rs` — public links `GET /s/{token}`, `/s/{token}/`, `/s/{token}/{*path}`: a directory is the plain HTML index, a file its bytes, an error — the rate limiter's 429 included — a plain-text status line (`index::plain_error` in an outermost `map_response` layer, also on the storage index), `Cache-Control: no-cache` on every response; failed token lookups rate-limited per IP (`rate_limit::share_token_lookup`: an IP over its budget of unknown/expired tokens — 404/410 — gets 429 before the lookup, a miss is recorded before it returns, a valid link records and holds nothing, so valid-link requests never count toward the limit — though an IP over its budget, e.g. many clients behind one NAT, is refused on valid links too); the token is a share identifier and appears in the request span like any path
    - `index.rs` — the one HTML index renderer (`templates/directory_index.html`: relative links with per-segment encoding, no JavaScript, links `/base.css`; each row an `<img>` of its mini thumbnail when `has_thumbnail`, else of its type icon `/icons/{category}.svg` — the listing is merged with the DB rows via `Storage::with_rows`) used by `GET /api/storage/{id}/index[/{*path}]`, `/s/…` and DAV collection GETs; a directory without trailing slash is redirected to one. Index auth: Basic with an **app password** or the session cookie (account-password Basic and Bearer session tokens get 401); GET-only
    - `content.rs` — the one file-bytes response builder over the read API: single `Range` (206/416), `ETag` + `If-None-Match` (304), `If-Range`, `Last-Modified`, `Content-Type`, `Content-Length`, `Content-Disposition` (inline/attachment, ASCII fallback + RFC 5987 `filename*`), `Cache-Control: private, no-cache` (also on 304/416; `/s/` overrides it with `no-cache`), `Content-Security-Policy: sandbox` on everything but a passive allowlist (non-SVG images, audio, video, `text/plain`, PDF, octet-stream) (the security-headers middleware appends its CSP rather than replacing it); `read_err` maps ENOTDIR to 404, EISDIR and a file that shrank since its stat to 409; streams, never buffers; `HEAD` has no body. Raw, index, `/s/` and DAV GET all use it — no handler uses `ServeFile` or a local path
  - `app_password.rs` — the caller's own app passwords (tag `user`, merged into the `/api/user` router): `GET`/`POST /api/user/me/app-passwords`, `DELETE /api/user/me/app-passwords/{id}` (404 for another user's id, admins included; 403 when called with an app password, as are share create/update/delete). The plaintext token is only in the create response (ADR 0014). Its OpenAPI fragment (`AppPasswordApi`) is nested into `ApiDoc` under `/api/user/me`.
  - `ftp_drop.rs` — the caller's own FTP drops (#96, ADR 0018; tag `user`, merged into the `/api/user` router): `GET`/`POST /api/user/me/ftp-drops` (create: `{name, storage_id, folder}` → `credential::create`; 400 invalid name/folder or folder not a directory, 403 no write access, 404 storage, 409 name taken), `DELETE /api/user/me/ftp-drops/{id}` (404 for another user's id, admins included). Session-only like app passwords (`require_session`); the plaintext password is only in the create response (frontend: *FTP Drops* in the user menu). OpenAPI fragment `FtpDropApi`, nested under `/api/user/me`.
  - `face/` — the faces API (tag `face`, mounted at `/api/face`; #26, #120): `contacts.rs` (contact CRUD; the list is global, its `total_faces`/`confirmed_faces` are counted in SQL over the faces the caller sees by the SQL rule — also in a rename's answer; deleting a contact returns its faces to the machine's pool), `faces.rs` (paginated `GET /refs`, filtered by `contact_id`/`confirmed`/`unassigned`/`cluster_id`; the human assignment `PUT /refs/{id}/assignment`; `POST`/`DELETE /refs/{id}/confirm`; `POST /rematch` → 202), `clusters.rs` ("Who is this?": `GET /clusters` — clusters of unknown faces, largest first, with sample faces; each with a `revision` — a digest of the member ids the caller sees; `POST /clusters/{id}/name {contact_id, revision}` confirms every face of the cluster the caller may write, 409 when the revision no longer matches (the cluster changed since it was listed) — the check and the update are one transaction over the members locked `FOR UPDATE`; `DELETE /clusters/{id}/faces/{face_id}` pins a face as "nobody known"; `POST /clusters/refresh` admin). `FaceResponse.bbox` is normalised to the EXIF-oriented image, so clients crop `/thumbnail/{hash}/{size}` with it — core decodes no images. Reads follow the meta hash-access rule (`web::access`: a face is visible iff the caller reaches an entry with that hash — a whole storage, or under one of their unexpired shares; the filter runs in SQL, so lists stay paginated; cluster sizes count visible faces only). Every face mutation needs write on such an entry (admin, whole-storage access, or a writable share — #109; a face the caller does not see is 404 like a missing one, one seen read-only 403 — `writable_face` checks write first and the read check only on a denial; naming a cluster changes only the writable faces, 403 when there are none, 404 when none is seen); contact create/rename/delete, `POST /rematch` and `POST /clusters/refresh` stay admin-only. Every decision queues `face_cluster` (and `face_rematch` when the exemplar pool changed). Share tokens reach none of the face API. See "Face recognition" below.
  - WebSocket support in `ws/` (an authenticated echo endpoint, `/api/ws`)
  - `worker.rs` + `worker/` — the processing-worker API (#118, ADR 0010). `WorkerAuth` is the only extractor of `/api/worker/…`: a `bbwrk_` Bearer token resolved by `auth::worker` (any other credential — session, cookie, app password, Basic, share token — is 401, failures fill the ADR 0013 per-IP bucket). `ws.rs`: `GET /api/worker/ws` — after the worker's `hello {ops, capacity, models, waits}` (versioned JSON, `byteburrow_worker::api`) the session registers in the `WorkerHub` (`hub.rs`, held in `AppState.workers`: one live session per worker, a newer one closes the older and waits for it — of two racing replacements the newest wins, the other is refused; a replacement of a live session sets `Registration::superseded`, which `ws.rs` logs as a warning with the new peer's address (`PeerIp` — one token per host); `close` on revoke, `task_done` to refill; `connected()` for the admin list), releases leftover leases, records its kinds in `worker.ops` (`auth::worker::announce`), sends `welcome {heartbeat_secs}` and then claims tasks of `queue::WORKER_KINDS` ∩ its ops — `faces` only for a known model it announced in `models`, and only tasks of those models — up to its free capacity (`queue::claim_for_worker`; `ws/room.rs` computes it from `queue::leased_by`: a task the worker reported `waiting` — its `analyze` LLM call — is let off, up to the hello's `waits`, and such a worker gets at most `waits` `analyze` tasks at once, claimed apart from the other kinds) on every queue wake, refill and a 5 s poll; `assign.rs` turns each into `assign {task_id, kind, params, content_type, size, name}` via `job::metadata::locate` (never path/storage/hash) or settles it in core (a type the kind's op does not take — not an image for `metadata`, not one of `api::THUMBNAIL_TYPES` for `faces`/`analyze` or for `thumbnails` unless audio (its cover art), not audio/video for `audio_meta` — or content gone → done; stale → transient failure); a `faces` assignment's params carry the model and, when the image already has `face` rows, those faces (`FacesParams.faces`), so the worker only embeds. `heartbeat` renews (a foreign or lost task → `cancel`), `waiting` marks one of its leased tasks as waiting on the LLM (#121), `fail` records a failed attempt. Pings every 30 s refresh `worker.last_seen_at` (a revoked row ends the session), 90 s of silence ends it; on any end — a panic included (`catch_unwind`) — the worker's leases are released (`queue::release_worker`). `data.rs`: `GET /api/worker/tasks/{id}/content` (`content::file_response`, Range) and `POST …/result` (JSON `TaskResult` for `metadata` and `faces` — `FacesResult::validate` against the task's model, then `face::store::store`, 409 on a face-count mismatch —, and `thumbnails` `none: true` — undecodable content, completed with no row; `analyze` — `AnalyzeResult::validate`, then `job::analyze::store`; `multipart/form-data` for `thumbnails` — `thumbnails.rs` reads one `image/webp` part per size, each at most 2 MiB while it streams, WebP signature checked, the route's `DefaultBodyLimit` the sum plus framing, then `storage::thumbnail::store`; JSON validated and `job::metadata::store` with the task — stored and completed in one transaction by `queue::complete_for_worker`, fenced on the worker still holding the task, not on one `lease_until`, since heartbeats may renew it meanwhile), both 404 unless `queue::leased_to` the caller (the worker then drops the task silently); content gone since the assignment completes the task (404), stale content is 409 (the worker retries). `admin.rs` (tag `worker`, mounted at `/api/admin`): `GET`/`POST /api/admin/workers`, `DELETE /api/admin/workers/{id}` — `require_admin` (session only), the token only in the create response, `connected` from the hub; `revoke` (shared with the CLI) releases the leases and deletes the row in one transaction. Frontend: *Workers* in the sidebar (admin)
  - **DAV gateway** (`dav/`): WebDAV (RFC 4918), CalDAV (RFC 4791), and
    CardDAV (RFC 6352) served under `/dav/storage/<storage_id>/<path>`. All
    three protocols operate on existing storages — calendars are directories
    of `.ics` files, address books are directories of `.vcf` files — and go
    through the same `Auth` extractor (Basic auth works for native clients)
    and `require_storage_path_access` / `require_storage_path_write_access`
    authorization as the REST API. `webdav.rs` dispatches the core HTTP
    method surface and answers OPTIONS; `lock_methods.rs` answers LOCK/UNLOCK
    and holds the lock check every write method runs; `methods.rs` holds
    GET/HEAD/PUT, MKCOL, DELETE, COPY, MOVE and PROPPATCH (GET/HEAD of a file go through the shared
    read-API response builder `content.rs`, a collection GET renders the
    shared index page); `propfind.rs` lists within the caller's
    `PathAccess` (`Storage::list_visible`); `Depth: infinity` on a
    collection is refused for everyone (403 `propfind-finite-depth`, RFC 4918
    §9.1 — a whole subtree would be buffered in memory), on a file it is
    Depth 0, an absent `Depth` means 1; `caldav.rs` adds `MKCALENDAR` and
    routes `calendar-query`/`calendar-multiget` REPORT, `carddav.rs`
    `addressbook-query`/`addressbook-multiget` — both run the one
    implementation in `report.rs` (per `ObjectKind`: extension, content
    type, data property; a `*-query` lists the collection through
    `Storage::list_visible` bounded by the caller's `PathAccess`, like
    PROPFIND, and answers a collection it cannot list like a read —
    `content::read_err`, missing or a file 404; a multiget decodes each
    requested href back to a storage path, `DavMount::path_of_href` — raw
    characters a URI cannot hold, such as a space, encoded first —, and
    answers an href outside the mount with a 404 echoing it); `util.rs` holds the
    XML (de)serialization and `207 Multi-Status` rendering, and
    `DavResponse::at` — the one way a storage-backed multistatus (PROPFIND,
    PROPPATCH, REPORT) writes an href: the mount's percent-encoded href,
    a collection with a trailing `/`, the storage root `/dav/storage/{id}/`; `lock.rs` the
    in-memory lock manager (shadowed to `dav_lock`, rehydrated at startup); `destination.rs` parses the COPY/MOVE `Destination` header
    (percent-decoded, validated, same storage only — cross-storage COPY/MOVE
    is a 400). MOVE needs write access on source and destination, COPY read
    on the source and write on the destination.
    The handlers run on a `DavMount` (`mount.rs`): a storage, or a subtree
    of it, mounted at a URL path — `DavMount::gateway` is
    `/dav/storage/{id}`, `DavMount::nextcloud` a top-level folder of the
    Nextcloud virtual root; the mount renders hrefs and resolves
    `Destination` (`dispatch_mount` is the shared entry point). On the
    Nextcloud mount PROPFIND adds the `oc:`/`nc:` properties asked for by
    name (`nc_props.rs`: numeric `oc:fileid` from storage id + path,
    `oc:permissions`, …) and uploads return `OC-ETag`/`OC-FileId`; every
    explicitly requested property a resource lacks gets a `404` propstat.
    CalDAV/CardDAV stay gateway-only.
  - **Nextcloud-compatible surface** (`nextcloud/`, ADR 0017, #95) for the
    Nextcloud Android app's auto-upload, merged at the server root:
    `ocs.rs` (`GET /status.php`, `GET /ocs/{v1,v2}.php/cloud/{capabilities,user}`
    in JSON or OCS XML, `POST /index.php/core/wipe/check` → 404,
    `GET /index.php/204` → empty 204 (the app's connectivity check); any
    other `/ocs/…` an OCS 998/404, other `/remote.php/…` and `/index.php/…`
    a JSON 404, never the SPA);
    `login_flow.rs` + `login_page.rs` (Login Flow v2: `POST /index.php/login/v2`,
    the server-rendered page `GET`/`POST /login/v2/flow/{token}` (also under
    `/index.php`, `templates/login_flow.html`), `POST /index.php/login/v2/poll`;
    pending logins in memory — 20 min TTL, ≤ 256, ≤ 3 at the sign-in step
    per client network (IPv6 /64), the oldest such flow evicted when full,
    poll token hashed and
    compared in constant time, single use, per-step rotating nonce; the
    sign-in is a pluggable `LoginStep`, today the account password via
    `auth::basic`; the poll that sees the grant creates a new app password
    named after the device); `auth.rs` (`NcAuth`: Basic + app password
    only, account passwords refused and counted as failures, `{user}` must
    match); `vroot.rs` + `files.rs` (`/remote.php/dav/files/{user}/` and
    legacy `/remote.php/webdav/`: a read-only virtual root listing every
    reachable storage — or, for share-only storages, each outermost share
    root, always as `Storage (folder)` — as a path-safe, unique, stably
    ordered folder; writes at the top level are 403, `MKCOL` of an existing
    folder 405 (decision 4); below a folder the shared DAV handlers run on its mount);
    `chunked.rs` + `chunk_store.rs` + `chunk_dir.rs` + `chunk_s3.rs` + `chunk_list.rs` (chunked upload v2 at
    `/remote.php/dav/uploads/{user}/{id}/`: MKCOL with `Destination`, at most
    8 pending per user (507), chunk PUTs numbered 1..=10000 (at most 10000
    chunks, 507) streamed to
    `.byteburrow-upload-nc-{user}-{id}` in the target storage's root — for an
    S3 storage the same name as a hidden key prefix in its bucket, chunks staged
    like any upload, `.created` (rewritten after every chunk) dating it for the sweep (`chunk_store::ChunkDir`
    picks `chunk_dir` or `chunk_s3`, ADR 0021 decision 6; `MAX_UPLOAD_BYTES`
    caps a chunk and `OC-Total-Length` on any storage, refused up front
    (#131 lifted S3's 5 GiB cap); the lookups of a user's uploads ask only the storages it reaches,
    `chunk_store::user_storages` — filtered in SQL from `ContentAccess`, which each request loads once and passes to it and to `vroot::mounts`, #133) — (part
    files removed by a drop guard; temp names resolve `NotFound` in
    `Storage`, so no other door reads or removes them), `PROPFIND` lists the chunks for resuming,
    `MOVE .file` requires `OC-Total-Length`, checks it and
    `MAX_UPLOAD_BYTES` and streams the concatenated chunks — length-checked
    to the end — into `Storage::put`; stale upload directories swept after
    24 h, at `serve` startup and at most hourly on `MKCOL`). Setup and phone test: `docs/nextcloud-app.md`.
  - `safe_path.rs` — request-boundary path validation (ADR 0005): a
    `from_fn` layer on the storage, share-token, public-link, DAV and Nextcloud WebDAV routers
    rejects, after percent-decoding, any URL path, `?path=` query value (form
    decoded) and DAV `Destination` with a `.`/`..` segment, NUL or control
    character with 400 — before `Auth` or any handler runs. `Scope` and the
    path authz helpers call `safe_path::validate` again, so body-borne paths
    (create, rename destination) are covered too.
  - `request_id.rs` — `x-request-id` (UUID via tower-http `SetRequestIdLayer`,
    echoed by `PropagateRequestIdLayer`; a client-sent id is kept only when it
    is 1–64 characters of `[A-Za-z0-9._-]`, otherwise dropped and replaced by
    a generated one, never a 400) plus the `TraceLayer` span that
    records it, so a logged 500 can be matched to the response. The span's
    `uri` is the plain path — a public share token in `/s/{token}/…` is a
    share identifier, not a secret (ADR 0016).
  - `rate_limit.rs` — process-local fixed-window limiters: login attempts and
    failed share-token lookups per IP (`share_token_lookup` wraps only the
    lookup; nothing is held across a handler), and failed password verifications per IP and per
    username (`auth_failure_limiter`, ADR 0013).
  - OpenAPI documentation via `utoipa` + `utoipa-swagger-ui` (available at `/api/docs/`)

- **`src/auth/mod.rs`**: Authentication system
  - `Auth` extractor for Axum handlers (`extract.rs`, with `extract_token` and `resolve_ip_address`; supports Bearer tokens, Basic auth, and the `session_token` cookie; `?token=` query auth was removed as a leakage vector, issue #36)
  - Token-based authentication with expiration and activity tracking
  - Password hashing using Argon2id with a per-user random salt (`Auth::hash_password` / `basic::verify_password`, both in `spawn_blocking`); only Argon2id PHC hashes verify (the legacy SHA-256 path was removed, ADR 0009). Session tokens and app passwords are hashed at rest with `Auth::hash_token` — HMAC-SHA256 keyed by the token subkey derived from `BYTEBURROW__SECRET_KEY`; share tokens are stored plain (ADR 0016).
  - User session management
  - `src/auth/app_password.rs` — app passwords (ADR 0014): `bbapp_` + 32 random bytes base64url, stored as `Auth::hash_token`; accepted as the Basic password (owner's username required, checked before and instead of Argon2 for `bbapp_` values) and as a Bearer token; no cache, so revocation is immediate; failures feed `auth_failure_limiter`; `last_used_at` written at most once a minute
  - `src/auth/worker.rs` — worker tokens (#118): `bbwrk_` + 32 random bytes base64url (`app_password::generate_with_prefix`), stored as `Auth::hash_token` in `worker`; `authenticate_header` for `web::worker::WorkerAuth` (failures recorded via `app_password::reject`, the same buckets); `touch` refreshes `last_seen_at`, `announce` also records the hello's kinds in `ops`. The `Auth` extractor refuses a `bbwrk_` Bearer token outright (`app_password::authenticate_header`)
  - `src/auth/basic.rs` — password verification for Basic auth and `POST /api/user/login` (ADR 0013): Argon2 in `spawn_blocking`; a 5-min, 1024-entry cache of successful verifications keyed by the HMAC of `username\0password` (a hit is re-checked against the user's current password hash and `enabled`); a dummy Argon2 verification for unknown usernames; failed attempts rate-limited per client IP and per username (429 + `Retry-After`)

- **`src/storage/`**: Core storage abstraction — a local directory or an S3 bucket (ADR 0015, ADR 0021; the Nextcloud backend of ADR 0008 was removed in #87). `Storage::open(model, db)` (also `find_by_id`) carries an S3 storage's handle — the cached client and the pool its tree is read from; `Storage::new(model)` suffices for a local one. Every public method dispatches on `is_s3()`; the local filesystem helpers (`resolve_safe_path`, `resolve_safe_path_lexical`, `resolve_entry`) refuse an S3 storage (`Unsupported`)
  - `s3/` (#97, ADR 0021) — the S3 backend: `settings.rs` (`S3Settings`, validation, the secret decrypted with its row's associated data), `client.rs` (a `byteburrow_s3::HttpS3` per storage behind `Arc<dyn S3Client>` (#131), cached by a fingerprint of the row's settings; `key(rel)` — the exact object key under the prefix —, `dir_prefix(rel)` and the `ListObjectsV2 max-keys=1` connection check — directories have no object, #133; `Client::with` wraps any `S3Client` — the in-memory one in `upload/tests.rs`; `forget_client` on storage delete; `CheckError` → 422 reasons), `upload.rs` (`stage`: stream + SHA-256 into a multipart upload — parts of `max(5 MiB, MAX_UPLOAD_BYTES/10000)`, two in flight as their own Tokio tasks (progressing while a slow body arrives), a single-part body kept for one `PUT`; `Staged::finish` completes it inside the write transaction, optionally with `If-None-Match: *`, and stays ready after a `412` (only after an earlier completion of the upload was sent, a `NoSuchUpload` with an object of the upload's size at the key = completed by that attempt; a `NoSuchUpload` at the first completion — the upload aborted on the server — fails the write); `Staged::commit` is the write path's call — `put_new` conditional, a `412` (object no row claims) or `501` (condition not implemented) completed again unconditionally, logged; dropped = aborted; `copy` with the row's size — CopyObject, a multipart `UploadPartCopy` over 5 GiB —, `delete_all`; a body is capped at S3's 5 TiB per object, 413 above; parts up to ~524 MiB), `read.rs` (stat/listings from the `entry` rows, ranged `GET`s; share bounds lexical), `write.rs` (put/put_new — no-replace by the DB path lock, `put_new` completing with `If-None-Match: *` and replacing (logged) an object no row claims on a `412`; bodies capped by `MAX_UPLOAD_BYTES` only —, mkdir (rows only: no directory markers, a folder exists in the bucket only through its files' keys; markers other tools wrote are ignored), remove; `s3_cleanup` deletes the objects of removed/moved files after commit under the advisory locks of the paths and their ancestors, skipping paths with a row again), `moves.rs` (rename/copy: per-file-object server-side copy inside the transaction, old keys deleted after commit; `overwrite` deletes the destination's rows in the same transaction and sets its file objects aside first under `.byteburrow-upload-ow-{uuid}/` (`aside.rs`), restored on failure — after a crash by `recover.rs` at `serve` startup (objects whose path still has a row of their size — compared first — and hash, hashed before the transaction; others kept and logged; a failing object logged and skipped and retried at the next start; keys ending in `/` ignored, #133); the destination's advisory lock is always taken, so a pending cleanup below it never deletes a fresh copy; a failed copy deletes its copies while the locks are held and rolls back; copy reads its source `FOR SHARE`; paths with an empty segment (`a//b`) are refused — they would share a key with `a/b`; a put is checked against the rows before its body is staged). Two S3 storages may not overlap in one bucket (`web/storage/s3.rs::ensure_unique`, bucket + prefix, the endpoint ignored; checked again by `ensure_unique_locked` under the bucket's advisory lock in the transaction that writes the row). A stored secret that no longer decrypts (rotated `SECRET_KEY`) makes an edit keeping it a 422 asking for it again. Scan and notify refuse S3 (`S3_NO_SCAN`, `S3_NO_WATCH`)
  - `Storage` wrapper (`mod.rs`): reads — `list_directory_fs`, `list_directory`, `stat_entry -> EntryStat`, `entry_exists`, `read_file`, `read_file_prefix`; every user-driven path goes through `resolve_safe_path*` (`resolve.rs`: canonicalized, traversal rejected; `get_full_path` joins lexically)
  - `read.rs` — the **backend-independent read API** (ADR 0016, #90): `stat(path) -> ObjectStat` (kind, size, mtime, strong `etag` from size + mtime in µs (the DB's precision), content type `detect`ed from name + leading bytes; `stat_stored(db, path)` takes the one stored in `entry.content_type` instead while the row's size + mtime match the file, else detects it from the bytes — every byte response uses it, and PROPFIND's `getcontenttype` of the requested resource) and `read_range(path, range) -> ByteStream` (streamed, never buffered; `UnexpectedEof` when the opened file is shorter than the range, so a planned `Content-Length` is never cut short); `kind(path)` (kind only, no content sniffing); `list_visible(path, &PathAccess)` — the HTML index and the JSON listing (both merged with the DB rows and thumbnail presence, `Storage::with_rows`), DAV collection GET and PROPFIND: no upload temp files, ignored names hidden only when share-bounded (`PathAccess::Share` — token holders, share-only recipients, also of a share at the storage root; owners see `.git` for DAV sync), symlinks reported as their target (kind, size, times) and dropped when broken or outside `PathAccess::within`; children keep the requested path, also through a symlinked directory (`list_directory_fs`); `resolves_within(root, path)` — canonical containment, confines share tokens and recipients (`bound.rs`, with `share_bound(root) -> Option<ShareBound>` — the canonical storage root and share root, resolved once — and `resolves_under(&bound, path)` probing each path against it without re-canonicalizing the storage root; EACCES on the root or below it is unreachable, a root that is gone or leaves the storage reaches nothing, other I/O errors are returned). The file-byte responses (raw, index, `/s/`, DAV GET, worker content) go through `stat_stored` + `read_range` (`web/content.rs`); PROPFIND Depth 1 children come from `list_directory`/`with_rows` (the listing's `display_type`); `read_file` (CalDAV/CardDAV REPORT), `stat_entry` (PROPFIND), `kind` (the JSON listing's directory check) and `list_directory_fs` (REPORT, listings via `list_visible`) dispatch to the S3 backend like `stat` and `read_range`; the local backend keeps its rules here (regular files only — a FIFO/socket/device is `NotFound` and never opened — and symlinks leaving the storage root refused)
  - **Single write path** (ADR 0011, #89) — `write.rs` (`put` streaming upload, `put_new` — `put` that never replaces, refusing an existing path on disk or as a row before reading the body and again under the path lock, then moving the temp file into place with `renameat2(RENAME_NOREPLACE)` (`temp::rename_noreplace`) so a file created outside ByteBurrow meanwhile is never replaced (FTP drops) —, `put_bytes`, `mkdir`, `rename`, `remove`) and `copy.rs` (`copy`): each changes the filesystem **and** the `entry` rows in one DB transaction (every DB statement first, the FS operation last, right before commit — a failing statement leaves the disk untouched, a failing FS operation rolls the rows back; the transactional part runs on a spawned task, so a client disconnect cannot cancel it between the FS operation and the commit), garbage-collects content no entry references any more and enqueues processing. `put` streams the body to a `.byteburrow-upload-*` temp file in the target directory while hashing (SHA-256), up to `BYTEBURROW__MAX_UPLOAD_BYTES` (413 beyond), fsyncs, renames it into place and stores the hash in the same transaction — no body is buffered. `rename.rs` (`rename`, locking source and destination in path order and deleting any stale rows at the destination) keeps row ids (shares, owners, notify flags survive) and rewrites a subtree in one `UPDATE … path = new || substr(path, …)` (an untracked source is indexed at the destination, a directory by a scan after commit, and stale rows under it are dropped); `remove` removes a dangling symlink itself and forgets the rows of a path already gone from disk; `expected.rs` — `remove_expected`/`rename_expected` (#129, FTP `DELE`/`RNTO`): `remove`/`rename` (no overwrite) that act only while the path still holds an `Expected` row (id + hash, and on a local disk a plain file of the row's size), checked under `lock_path_row` inside the write transaction on both backends, otherwise `PermissionDenied`; `copy` copies the tree (symlinks and special files skipped, never followed) to a temp sibling *before* the transaction and only swaps it into place inside it, carrying the source hash when the source row is current and the file unchanged since copying. `rename`/`copy` re-check the destination under its path lock and replace an existing one (the link itself counts, even a dangling symlink) only with `overwrite` (WebDAV `Overwrite: T`; REST and share renames get 409; without it `rename`'s final move is `renameat2(RENAME_NOREPLACE)` too) and refuse a destination inside the source or containing it (it would delete the source). Every door uses them: REST (incl. share-scoped), WebDAV/CalDAV/CardDAV, inotify and scan; handlers never write `entry`
  - `lock.rs` — the storage-row lock (#133, ADR 0021): every write transaction (`put`, `put_new`, `mkdir`, `rename`, `copy`, `remove`, `reconcile_path`, `forget`, `reconcile_rename`, `rehash_entry`, the S3 set-aside recovery) starts with `Storage::begin_write` — `FOR KEY SHARE` on the storage row, taken before any path or `entry` lock; writers never wait for each other, the storage update's `FOR UPDATE` — taken by every update, one that keeps the location too — waits for them (and they for it); a handle opened before a location change (local `path`, S3 bucket + prefix) is refused with `StorageMoved` (an `io::Error` of kind `ResourceBusy` carrying it, matched by type with `is_storage_moved` — a genuine OS `EBUSY` stays a 500; 409 on REST/DAV/Nextcloud, FTP 450: retry; the waiting update holds a web-pool connection, no `lock_timeout`), a deleted storage is `NotFound`; deleting a storage (`gc::purge_storage`) locks the row `FOR UPDATE` before its `entry` rows, the same order
  - `rows.rs` — row primitives used inside those transactions: `INSERT … ON CONFLICT (storage_id, path)` upserts, ancestors ensured top-down with `FOR KEY SHARE` before the target rows are locked, a subtree delete locking parent-first (`ORDER BY path FOR UPDATE`) — one consistent row lock order — and returning the deleted rows parents first, subtree delete/move with an escaped `LIKE` (a delete also drops the deleted entries' `hash` tasks), an upsert with an unknown hash keeping the existing one while kind/size/mtime match, and `lock_path_row` (row lock, or an advisory path lock when the row does not exist yet, so racing creators see each other's replaced content)
  - `gc.rs` — `gc_hashes` (ADR 0011 decision 6: `meta`, `photo`, `audio`, `video`, `face` (its `face_embedding`s cascade), `thumbnail` and tasks of an unreferenced hash go in the same transaction, the thumbnail files after commit, only for the hashes whose `thumbnail` row it deleted (`DELETE … RETURNING`) — `remove_thumbnails` re-checks under the hash lock and keeps files a `thumbnail` row claims again), `requeue_content` (force mode of the per-file hash endpoint: re-arms `metadata` and, for a thumbnailable type detected from the current header (the stored one when it is unreadable), `thumbnails`, `analyze` and `faces`) and `purge_storage` (storage deletion with its rows, collecting their content)
  - `listing.rs` — `list_directory`/`with_rows`: the filesystem listing merged with the `entry` rows and thumbnail presence (one query per listing)
  - `temp.rs` — `.byteburrow-upload-*` temps: `is_temp_name` (any path component; reconcilers skip them), `TempGuard` (removes the temp on failure or when the request future is dropped), and the scan's sweep of temps older than a day (crash leftovers)
  - `reconcile.rs` — reconciling changes made **outside** ByteBurrow (inotify, `POST /scan`): `reconcile_path` detects change by size + mtime (an unchanged path costs a `SELECT` and a `stat`, the file is never read) and queues a `hash` task for new/changed files; `reconcile_rename` moves rows of an external rename; `scan` walks a subtree and drops rows of vanished paths (`forget` re-checks the disk under the path's row lock, so a racing write keeps its row); `ensure_entry`, `set_notify`
  - `hash.rs` — `rehash_entry`, the `hash` task: re-hash a file changed outside ByteBurrow (retried if it changes while being hashed; a no-op when the write path recorded newer content meanwhile), GC the old content, queue the new content's processing
  - `DirectoryEntry` type for representing files/folders — listings also carry `content_type` (the stored `entry.content_type` while the row's size + mtime match the disk, else a **display-only name hint** (`mime_guess` by extension: `foto.jpg` → `image/jpeg`, so the icon is right before a scan) for a file whose bytes were never read — not indexed yet, re-hash pending, a pre-column row — `content_type::display_type(stored, name, kind)`; readers only (JSON listing, HTML/Kodi index, PROPFIND Depth 1): the hint is never stored and never queues a task or picks a worker) and `has_thumbnail` (`Storage::with_rows` merges the DB rows and the `thumbnail` presence of the whole listing in one query; no filesystem probe); helper module `content_type.rs`: `detect(name, header)` — the one content-type detection, run at write time (put, copy, re-hash; rename when the extension changes) and stored in `entry.content_type`: magic bytes decide the family, the extension only refines it (TIFF → camera RAW, ISO-BMFF by `ftyp` brand (an unknown brand takes an audio/video/image extension without a signature of its own), ZIP/OLE office formats, ID3 → audio by name), unrecognised bytes → extension only for a type without a signature of its own (a text named `.jpg` is `application/octet-stream`), nothing → `application/octet-stream` (ADR 0011 note)
  - `thumbnail.rs` — stored thumbnails (#119): `{THUMBNAIL_STORAGE}/{h[0..4]}/{h[4..6]}/{h[6..]}_{size}.webp`, `is_hex_hash`/`parse_size` (the public route's validation), `present` (the listing join), `store` (a worker's renditions: hash lock, fenced on the worker still holding the task, every size staged to a temp file, then the `thumbnail` row and the renames, then commit — a failed rename of a first set removes what was placed (a failed commit keeps the files: it may have landed, and a row claiming missing files would never be re-rendered), so no partial set is left without a row, while a re-store over an existing row keeps what it renamed (equally valid renditions the kept row still claims); nothing written for a lost lease or unreferenced content). `queue::enqueue_thumbnails` queues the task by the detected content type (`detect`, the value stored in `entry.content_type`) — on a content write and when a rename re-detects it; the worker assignment (`web/worker/assign.rs`) re-runs `detect` on the current bytes and name; content the worker cannot decode completes with the JSON result `{"kind":"thumbnails","none":true}` and no `thumbnail` row

- **`src/entity/`**: SeaORM database models
  - Core entities: `user`, `group`, `storage`, `entry`, `tag`, `token`, `photo`, `shared`, `meta`
  - `thumbnail`: one row per content hash whose WebP thumbnails (every size) are stored (#119, migration `m20261228_000003_thumbnail`); written by `storage::thumbnail::store`, deleted by GC
  - `entry.content_type` (#119, migration `m20261228_000004_entry_content_type`, nullable `text`): a file's type as `storage::detect` found it at write time; `NULL` for a directory or a file whose bytes were never read (a copy stores a type without a hash). Only `detect` writes it; readers' name hint (`display_type`) never lands here. A hashed file without one (indexed before the column existed) counts as changed for reconciliation (`reconcile::unchanged`), so the next scan or inotify event re-hashes and types it
  - `app_password`: named per-device credentials (`user_id` FK cascade, unique `token_hash`, `last_used_at`); no `Serialize`, redacting `Debug` (ADR 0014)
  - `storage.backend` + `s3_*` (#97, migration `m20261230_000010_storage_s3`, ADR 0021): `local` | `s3` (check constraints `ck_storage_backend`, `ck_storage_s3`: an S3 row sets every `s3_*` column, `path` empty); `s3_secret_access_key` holds `v2:` ciphertext bound to the row (`crypto::column_aad`); the entity has a redacting `Debug` and `Default` (test fixtures)
  - `audio`, `video` and `storage.dlna` (#99, migration `m20261230_000011_dlna_media`, ADR 0022 + ADR 0010): `audio` (hash PK: `title`, `artist`, `album`, `album_artist`, `track`, `disc`, `genre`, `year`, `duration_ms`, `has_cover`; `idx_audio_album_artist_album` on `(COALESCE(album_artist, artist), album)`, `idx_audio_album`, `idx_audio_genre`) and `video` (hash PK: `container`, `duration_ms`, `width`, `height`, `recorded_at`; `idx_video_recorded_at`), written by `job::audio_meta::store`, deleted by GC; `storage.dlna` (boolean, default `false`) exposes a storage over UPnP/DLNA; the same migration adds `idx_photo_date` on `photo (date)` (the Photos year/month ranges) and the partial `entry` indexes the DLNA libraries read through — `idx_entry_{image,audio,video}_name` on `(lower(regexp_replace(path, '^.*/', '')), id)` and `idx_entry_video_modified_at`, each `WHERE entry_type = 'file' AND content_type LIKE '<family>/%'`, the libraries' constant family condition
  - `ftp_drop` (#96, migration `m20261229_000009_ftp_drop`, ADR 0018): FTP drops — `user_id` and `storage_id` FKs (cascade), `folder` (normalized storage path, `""` = root), unique lowercase `name` (= FTP username), unique `password_hash` (keyed hash), `created_at`, `last_used_at` (set at each FTP login); no `Serialize`, redacting `Debug`
  - `group_user`: many-to-many relationship between groups and users
  - `entry`: one row per path, unique `(storage_id, path)`, indexed `parent_id` and `hash` (content identity, ADR 0011); written only by the `Storage` write path / reconcilers
  - `task`: the durable processing queue (ADR 0010 decisions 2/9) — `(hash, kind, params, params_key, status, lease_until, attempts, next_attempt_at, last_error, worker_id)`, unique `(hash, kind, params_key)`; `worker_id` is the worker holding the lease (`NULL` for core's runner; for a `done` task the worker that did it); written only through `job::queue`
  - `worker`: processing-worker credentials (#118) — unique `name`, unique `token_hash` (keyed hash), `last_seen_at` (liveness), `created_by` (FK → user, SET NULL), `ops` (`text[]`, the worker kinds of its last hello); no `Serialize`, redacting `Debug`
  - `contact`, `face`, `face_embedding` (#120, migration `m20261228_000005_face`, ADR 0020): `face` (unique `(hash, face_index)`) is a detected face — normalised `bbox_*`, `landmarks real[10]`, `score`, `detector_id`/`_version` — and the user's decision about it (`contact_id` → contact ON DELETE SET NULL, `confirmed`, `pinned`, `cluster_id`), model-independent; `face_embedding` (PK `(face_id, model_id, model_version)`, `face_id` → face ON DELETE CASCADE, `dim`, `embedding halfvec` with `ck_face_embedding_dim`) holds one vector per face and embedding model. No SeaORM entity for `face_embedding`: embeddings are written as a text literal cast to `halfvec` and compared only in SQL. The partial HNSW index per model identity (`idx_face_embedding_hnsw_<sha256(identity)[..16]>`, `USING hnsw ((embedding::halfvec(N)) halfvec_cosine_ops) WHERE model_id = … AND model_version = …`) is created by core when it first stores that identity (`face::index::ensure`, advisory-locked; the identity comes from the known-model table, never from request text).

- **`src/face/`** (#120, ADR 0020): `store.rs` (a worker's `faces` result: hash lock, fenced on the worker holding the task, the faces inserted once per image — a second model's result must pair one-to-one with the stored faces — by position when it echoes their boxes, else by bbox IoU ≥ 0.5 — or it is a 409 and the retry gets the stored faces — the embeddings upserted, new faces of the active model matched at once and `face_cluster` queued for the unknown ones, `meta.custom["face_embeddings"]` synced), `matching.rs` (the SQL nearest-exemplar query: per machine-decided face, two kNN lookups through the model's partial HNSW index with `hnsw.iterative_scan = strict_order` — the nearest *confirmed* exemplar of the same model and the nearest one of a different contact; `rematch` walks the candidates in keyset pages of `face::BATCH`), `cluster.rs` (unknown faces linked to their 10 nearest unknown neighbours above the threshold via the HNSW index with `hnsw.iterative_scan`, union-find over face ids only (embeddings read in keyset batches; the ids of the linked unknown faces are held for the pass — O(unknown faces), about 10 MB at 200 k), components of ≥ 2 written as `cluster_id` = `cluster_key(oldest face id)` — an opaque id derived by SHA-256, so no face id leaks through it — in one transaction), `backfill.rs` (`face_backfill`: a newly queued model's `faces` tasks for every stored image but those another model's done task found no faces in), `index.rs`, `meta.rs` (`sync_face_meta`). GC (`storage/gc.rs`) deletes an orphaned image's faces and queues `face_rematch` when one was a confirmed exemplar and `face_cluster` when one was clustered. `FaceSettings` (`Config::face`): the active model (`BYTEBURROW__FACE_MODEL`, default `sface`), its threshold/margin (`default_params`: SFace 0.363/0.05 — OpenCV's cosine threshold —, FaceONNX 0.8/0.05; `FACE_MATCH_THRESHOLD`/`_MARGIN` override them) and the queued models (`FACE_MODELS`, extra ids for comparison).
- **`src/face_match.rs`**: the single "is this a known person?" rule: `decide` over contacts ranked by their best similarity — best ≥ threshold and ≥ margin ahead of the best *different* contact — used on the SQL results; `match_embedding` is the same rule over in-memory exemplars (other models skipped), the reference the SQL path is tested against (`tests/integration/face_matching_integration.rs`).

- **`src/geo.rs`**: The photo-location provider seam (#2). After the `metadata` task persists a photo's EXIF coordinates, `resolve_photo_place` reverse-geocodes them into a human-readable place stored on `photo.place` (surfaced as `PhotoResponse.place`). The provider is a **URL template** (`BYTEBURROW__REVERSE_GEOCODE_URL`) with `{lat}`/`{lng}`/`{key}` substitution — the default is the Google Maps Geocoding API format (needs `BYTEBURROW__REVERSE_GEOCODE_API_KEY`); a self-hosted Nominatim template works unchanged because both response shapes are parsed. Results are cached per coordinate (rounded to ~11 m), failures are memoized and never fail the task, and empty URL disables the feature. Existing libraries backfill via `byteburrow photo geocode [--limit N]`.

- **`src/job/`**: Durable task queue + core's task runner (ADR 0010 decisions 2, 4, 6, 9; ADR 0011 decision 5)
  - `queue/lease.rs` — `claim` (core's runner; `claim_as` records the holder in `task.worker_id`), `complete` (returns whether the lease still matched), `fail`, `renew`; `queue/worker.rs` — the worker side: `claim_for_worker`, `leased_to` (the unexpired lease of that worker, the authorization of every worker request), `renew_for_worker`, `complete_for_worker` (locks the row, completes while that worker holds it), `leased_by` (its unexpired leases with their kinds: the capacity in use), `release_worker` (disconnect/revoke: back to `pending` and due at once, the claim's attempt stays counted — at the cap the task is `failed`), `served_kinds(grace)` (the `ops` of workers whose `last_seen_at` is within the grace; zero never). `wake()` bumps a `watch` channel, so the runner and every worker session (`subscribe` + `wait_for_work`) see each wake
  - `queue.rs` — the `task` table API: `enqueue` (`OnExisting::RearmFailed` for per-content work via `enqueue_content` — a `done` task is the completion record, so processed content is never redone and an unchanged re-scan is free, while a `failed` one is re-armed by the next new reference to the content; `OnExisting::Keep` leaves any existing task as is; `OnExisting::Rearm` for work that must run again — a running (`leased`) task stays leased but is marked for a re-run (attempts reset to 0), which `complete` turns back into `pending`; `OnExisting::RearmIfChanged` for `hash` tasks, whose params carry the file's size + mtime — a re-scan of the same unhashed file keeps a pending/leased/failed task, so the attempts cap holds), `lock_hashes` (a transaction's content-hash advisory locks, sorted, taken at once), `claim` (`FOR UPDATE SKIP LOCKED` + a lease; an expired lease returns the task to the queue, and one that used up `MAX_ATTEMPTS` is failed), `renew` (the runner extends a running task's lease every `LEASE_SECS / 3`, so a long task is not reclaimed), `complete` / `fail` (both no-ops once the lease was lost; a retryable failure is rescheduled with exponential backoff 30 s → 1 h, otherwise or at the attempts cap the task stays `failed`; a re-armed task — attempts that differ from the claim's, or attempts = 0 on the leased row, since a claim always leaves ≥ 1 — goes back to `pending` either way, also on the worker path, which re-reads the row), `wake`. Processing workers claim the same way through `queue/worker.rs`
  - Task kinds core executes: `hash` (`params.entry_id` + the file's size/mtime, empty hash — re-hash a file changed outside ByteBurrow, `Storage::rehash_entry`), `metadata` (per content hash; a worker kind — core runs it only while no worker serving it was seen within `BYTEBURROW__WORKER_GRACE_SECS`, `queue::claimable_core_kinds`; `metadata.rs`: `locate` finds an entry holding the hash whose file still matches its row's size/mtime and sniffs the MIME type from a bounded header read (a file changed outside ByteBurrow keeps its old hash until its re-hash; with no matching entry the task fails transiently and retries) — shared with the worker assignment; for images core runs the shared EXIF extraction (`byteburrow_worker::exif`: GPS, capture date, camera info) and `store` writes `photo` and `meta.custom["exif"]` — core's own result and a worker's alike — upserted `ON CONFLICT` under the hash lock and only while an entry still references the hash, so a concurrent GC leaves nothing behind, queueing `geocode` when there are coordinates and, for a worker's result, completing its task in the same transaction), `geocode` (per content hash, always core's: reverse geocoding via `src/geo.rs`, best effort), `face_rematch`, `face_cluster` (empty hash; `enqueue_face_cluster(delay)`: a stored result makes it due in `CLUSTER_DEBOUNCE_SECS`, a user decision now; a pending run is only ever brought forward, and a re-arm while it runs keeps its delay — `complete` re-pends at `GREATEST(next_attempt_at, now())`), `face_backfill` (per model, params key = model identity, runs once while the model stays queued: `serve` start deletes the backfill rows of models no longer in `FACE_MODELS`/`FACE_MODEL` — `forget_face_backfills` —, so a model that comes back is backfilled again) — all three in `src/face/` —, `analyze_backfill` (#121, empty hash, queued once at `serve` start, `job/analyze.rs::backfill`: `analyze` for every referenced image hash without one — a library stored before the op existed), `audio_meta` (#99, per content hash of audio/video content; a worker kind with the same grace-window fallback as `metadata`; `job/audio_meta.rs`: core probes a local file directly and an S3 object through `media::RangeReader` over `Storage::read_range`, both with the shared `byteburrow_worker::media` extraction — `lofty` audio tags, our own MP4/Matroska probe — and `store` upserts `audio`/`video` under the hash lock, fenced like `metadata`) and `audio_meta_backfill` (#99, empty hash, queued once at `serve` start: `audio_meta` for every referenced audio/video hash without one, `thumbnails` for every audio hash without one — the cover art); both backfills share `job/backfill.rs::enqueue_missing` and `queue::enqueue_backfill`
  - `TaskRunner` (`runner.rs`: its thread, runtime and pool; the execution loop is in `mod.rs`) claims due tasks (`BYTEBURROW__TASK_CONCURRENCY`, default 1, at a time; `metadata` only while no worker is alive — `TaskRunner::worker_grace`, zero by default, set from the config by `serve`), runs them and records the outcome; it waits on `queue::wake()` or polls every 5 s. Errors are classified by `is_transient` (DB errors and I/O errors other than not-found are retryable). `run_tasks_until_settled` drives the same execution in tests, scoped to given task ids (`queue::claim` with an id filter — the same SQL the runner uses) so tests sharing one DB never claim each other's tasks
  - No ML classification and no thumbnail generation in core (removed in #88 together with the FFI plugin system, ADR 0006/0007): thumbnails, faces and colours/keywords are the worker-only kinds `thumbnails` (#119), `analyze` (#121: the three dominant palette colours + optional LLM keywords, stored by `job/analyze.rs` into `meta.custom.colors` / `meta.keywords` — keywords only when the result carries them, tags and other custom keys untouched) and `faces` (#120, one task per (image, embedding model), params key `model_id/model_version`, claimed only for a worker that announced the model) — never in `CORE_KINDS`, so core's runner never claims them; `queue::enqueue_thumbnails` queues them all, `faces` for every `face::queued_models()`, with `metadata` for content whose detected type (`storage::detect`) is one of the six common image types; for audio and video it queues `audio_meta` instead, and for audio also `thumbnails`, which the worker renders from the embedded cover art (#99)
  - Runs on a **dedicated OS thread** (`nice 10`) that owns its own **current-thread** Tokio runtime (#92): the claimed tasks (up to `TASK_CONCURRENCY`) run concurrently on that one thread, CPU-heavy steps (EXIF parsing) in `spawn_blocking` on its own low-priority blocking pool, so the OS scheduler always prefers the web server (main runtime) and a busy runner never occupies a web worker. It has its **own DB pool** (`TASK_CONCURRENCY + 1` connections, `Config::task_pool_size`), opened *on* its runtime (`src/job/runner.rs`): a sqlx connection stays registered with the I/O driver of the runtime that opened it, so a shared pool would let web queries wait on the `nice`d thread. Every runner code path takes that `db`; no global connection exists. Runner tasks still yield (`.await`) regularly so concurrent tasks and the lease heartbeat progress (the face re-match and clustering yield between batches), and a panicking task is caught and recorded as a permanent failure. The lease heartbeat runs beside the task (`join!`), so a renewal waiting for a pool connection never pauses the task. `spawn` returns a `RunnerHandle`: `exited()` resolves with the cause when the thread ends (error or panic outside the per-task guard) and is an arm of `serve`'s `select!`, so the process exits non-zero and its supervisor restarts it; dropping the handle (or `stop()`) stops the runner
  - Only the inotify watcher, the web server and — when configured — the FTP and DLNA servers are arms of the main runtime's `tokio::select!`; the task runner is **not** an arm of that select — it loops on its own thread and low-priority runtime. Nothing is lost on restart: an interrupted task's lease expires and it is claimed again

- **`src/ftp/`** (#96, ADR 0018; guide [`ftp-scan.md`](ftp-scan.md)): the scan-to-FTP server, our own minimal FTP server inside core (#142, ADR 0018 — no libunftp). `mod.rs` — `FtpSettings` (passive ports, passive host, `max_upload_bytes`, `idle_timeout_secs` — 5 min —, `accept_timeout_secs` — 30 s —, both shorter in tests), `parse_port_range`, `bind` (startup error naming `BYTEBURROW__FTP_ADDR`), `serve` (builds the `Shared` state — `DropBackend`, `DropAuth`, the passive `Ports`, the passive host, the idle timeout — and runs the accept loop; failed logins go to the limiter it is given — `auth_failure_limiter` in `serve`, a private one per test server) and the exported `MAX_CONNECTIONS`/`MAX_LINE`; `listen.rs` — the accept loop (#129): at most `MAX_CONNECTIONS` (8) control connections, logged in or not, each served by `control::serve` in its own task while it holds a semaphore permit, one more answered `421` (one non-blocking write) and closed, refusals logged at most once per minute with a count (`RefusalLog`); only an error of the listening socket itself ends the loop; `proto.rs` — the pure wire format: `parse` (verb case-insensitive, argument kept as sent, `X…` aliases, `USER`/`PASS` arguments as `SecretString`s, a non-verb line kept as `?`, unknown verbs `Unsupported` → `502` — logged by name only when on the fixed `KNOWN_VERBS` list, else as `?` (a short all-letter password on its own line) —, a missing argument → `501`), `Reply` (single and multi-line, CR/LF in a text replaced), `quote_path`, `pasv_reply`/`epsv_reply`, `epsv_request` (`EPSV`'s argument: bare, `ALL` or the control connection's protocol number, the other number `522 … use (1)`/`(2)`, no number `501`), `list_line` (`ls -l`), `listing_path` (skips `LIST -la` options), `MAX_LINE` (2048); `control.rs` — one control connection, generic over its stream (FTPS, #128, will hand in a TLS stream): greeting, a line at a time through `take(MAX_LINE)` (longer → `500` + close) within the idle timeout (`421` + close), replies written within it too, the pre-login command set (`USER PASS SYST FEAT OPTS NOOP QUIT`, the rest `530`), login through `DropAuth`, the current directory, `RNFR` → `RNTO` state, and the drop commands (`TYPE MODE STRU ALLO PWD CWD CDUP MKD DELE RNFR RNTO`; `MODE S`/`STRU F` `200` and `ALLO` `202` are no-ops, other modes/structures `504`); `transfer.rs` — `PASV`/`EPSV` (a listener per transfer, an earlier one closed; `EPSV ALL` `200`, then `PASV` `503`; a refused `EPSV` drops the listener), `STOR`, `LIST`, `NLST`: the listener is taken (also by a refused command — any `502`/`501`/unparsable line drops it too), the target checked, the data connection accepted (`passive::accept`), `150`, the transfer, `226` or the refusal; `passive.rs` — `Ports` (the range, round-robin, `AddrInUse` skips a port), `announce` (`PASSIVE_HOST` — IPv4 or a DNS name resolved per `PASV` within 3 s — or the control connection's local IPv4; none for IPv6: `EPSV`), `accept` (only from the control peer's address, IPv4-mapped equal; others closed, logged once; within the accept timeout → `425`); `credential.rs` — drop names (`[a-z0-9][a-z0-9._-]{0,31}`, lowercased, unique: the FTP username), folders (normalized), 24-char alphanumeric passwords (keyed hash), `create`, `authorize` (owner enabled + `storage_path_access(write)` on the folder + the folder is a directory — at create, login and before every command) and `login` (ADR 0013 `ip:` and `ftp:<name>` buckets — drop names never share an account's `user:` bucket —: consulted first — a full one refuses every login —, filled by unknown name / wrong password; an empty `PASS` is a failed login); `session.rs` — `DropAuth::login` (credential check, then the drop's session slot in `ActiveDrops`: `Login::Ok(DropSession)` → `230`, `Busy` → `421` + close — one logged-in session per drop, not a failed login —, `Refused` → `530`; logs the drop name only via `credential::loggable_name`, never the raw username) and `DropSession`, held by the connection: the paths that session stored with their row id and hash as a `storage::Expected` (the only ones `DELE`/`RNFR` may touch, and only while the row and a plain file of its size are unchanged) and the `Slot`, given back when the connection ends however it ends; `path.rs` — `resolve(cwd, arg)` below the folder (`..` pops within it; escaping, control chars, backslash, temp names refused), `join`, `file_name`; `backend.rs` — `DropBackend`, the drop's operations returning a `Reply` on refusal: every command re-loads the drop and re-authorizes and refuses any symlink component; `STOR` → `Storage::put_new` (64 KiB `ReaderStream` over `stall.rs`'s `Stalled` reader — waiting the idle timeout for a byte fails the upload, since no command (and so no idle timeout) is read while a transfer runs (#129) —, `550` on an existing name, `552` over `MAX_UPLOAD_BYTES`, `426` for a reset or stalled data connection, `450` for a moved storage), `MKD` → `mkdir` (`550` if it exists), `RNTO` → `rename_expected` (no overwrite; final move `renameat2(RENAME_NOREPLACE)`), `DELE` → `remove_expected` — both re-check the session's (row id, hash) under the path's row lock inside the write transaction (#129), `550` when it changed or is gone; `LIST`/`NLST` of a directory or one file, skipping symlinks, temp names and names with a control character (`path::has_control` — a CR/LF would forge listing lines). Every other command — `RETR`, `APPE`, `REST`, `RMD`, `SIZE`, `MDTM`, `MLSD`, `MLST`, `PORT`, `EPRT`, … — is `502` in `control.rs` and never reaches the backend
- **`src/inotify/`**: reconciler for changes made outside ByteBurrow on `notify = true` directories. `events.rs` (pure, unit-tested) pairs rename halves by tracker (inotify cookie) into one rename, falls back to remove / change after a 500 ms pair window, debounces write bursts (create, modify, close-write) into one change after 1.5 s of quiet, and delays the tracker-less `MOVE_SELF` of a watched subdirectory so the paired rename moves the rows first. `mod.rs` maps actions to `Storage::reconcile_rename` (rows keep ids — shares and flags survive, directory subtrees included), `reconcile_remove` and `scan`; ignored names and in-flight uploads are skipped. Echoes of ByteBurrow's own writes find the rows up to date

- **`src/migration/`**: Database schema migrations (SeaORM migration system, files `m{timestamp}_{description}.rs`)
  - One **baseline** (#93), `m20261228_000001_baseline.rs`, written with the SeaORM schema builder and split by area (`accounts.rs`: users, groups, memberships, session tokens, app passwords; `files.rs`: tags, storages, the `entry_type_enum` type, entries, shares, DAV locks; `content.rs`: hash-keyed `meta`/`photo`/`face_reference`, contacts, the task queue). Raw SQL only for `CREATE EXTENSION IF NOT EXISTS vector` (pgvector, ADR 0019 — required; `face_embedding` uses it since #120). `down` drops every table and the enum type but keeps the extension. No upgrade path from the pre-#93 migrations: recreate the database. Later schema changes are new append-only migrations: `m20261228_000002_worker.rs` (#118) — the `worker` table (incl. `ops`, the kinds announced in its last hello) and `task.worker_id`; `m20261228_000003_thumbnail.rs` (#119) — the `thumbnail` presence table; `m20261228_000004_entry_content_type.rs` (#119) — `entry.content_type`; `m20261228_000005_face.rs` (#120, raw SQL) — drops `face_reference`, creates `face` and `face_embedding`; `m20261229_000006_drop_photo_keywords.rs` (#121) — drops the never-written `photo.keywords` (keywords live in `meta.keywords`); `m20261229_000007_meta_custom_index.rs` (#121) — the GIN index `idx_meta_custom` (`jsonb_path_ops`) serving the `?color=` filter; `m20261229_000008_meta_keywords_fts.rs` (#121) — the IMMUTABLE, schema-qualified SQL function `meta_keywords_tsv(text[])` (`pg_catalog.to_tsvector('pg_catalog.english', …)`, `CREATE OR REPLACE` — `Migrator::fresh` drops tables and types, not functions) and the GIN expression index `idx_meta_keywords_tsv` on it, serving the full-text `?keyword=` filter (an expression index, so never stale)
  - Keys: every surrogate `id` is a **UUIDv7 generated in Rust** (`entity::new_id`; each entity's `ActiveModelBehavior::before_save` fills it on `ActiveModel::insert`, raw inserts — the entry and task upserts — bind it explicitly); no DB default. UUIDv7 is time-ordered, so ordering by `id` is creation-time order (millisecond precision, monotonic per process; ids are made before the INSERT, so concurrent writers may commit out of id order) — deterministic. FKs `uuid`, id arrays `uuid[]` (no FK: a deleted recipient or tag is simply never matched); `meta`, `photo` keep their hash key, `token` its keyed-hash nonce
  - Conventions: `timestamptz` everywhere, `text` strings, constraint/index names `pk_<table>`, `fk_<table>_<col>`, `uq_<table>_<cols>`, `idx_<table>_<cols>`, `ck_<table>_<col>`; every FK column leads an index. ON DELETE: a storage cascades to its entries and DAV locks, an entry to its children and shares, a user to its memberships, session tokens, app passwords and DAV locks, a face to its embeddings (a deleted contact only clears `face.contact_id`); deleting a user or group that still owns entries, a storage default or a share is refused (RESTRICT). Kept unique keys: `entry (storage_id, path)`, `face (hash, face_index)`, `face_embedding (face_id, model_id, model_version)`, `task (hash, kind, params_key)`, `shared.token`, `app_password.token_hash`, `dav_lock.token`, `worker.name`, `worker.token_hash` (the last two from the `m20261228_000002_worker` migration, which also adds `task.worker_id` → worker ON DELETE SET NULL and `worker.created_by` → user ON DELETE SET NULL); `ck_task_status` limits the queue states
  - Validated by `tests/integration/schema_baseline_integration.rs` (up on an empty database and full `down`, UUIDv7 ids across insert paths, naming/timestamptz/FK-index conventions)


- **`s3/`**: the S3 client crate (#131, workspace member, package `byteburrow-s3`, ADR 0021; core depends on it, #98's S3 API export will reuse `sigv4` and `xml`). `lib.rs` — the `S3Client` trait (PutObject ± `If-None-Match: *`, GetObject with Range, HeadObject, DeleteObject(s), CopyObject, multipart create/part/complete ± `If-None-Match`/abort, UploadPartCopy, ListObjectsV2, HeadBucket) and its types; `error.rs` (`Error::Service {status, code, message}` / `Transport`; 404 → `io::ErrorKind::NotFound`, 412 → `AlreadyExists`; 501 is not retried); `ops.rs` (`list_all`, `list_dirs`, `delete_many` in batches of 1000, `copy_sized`/`copy` — multipart copy of 1 GiB parts over 5 GiB, `copy` asking the size with a `HeadObject` first); `sigv4.rs` (pure SigV4 steps with S3's rules; vectors in `s3/testdata/sigv4/`, checked by `sigv4_tests.rs`); `xml.rs` (quick-xml + serde bodies; the `DeleteObjects` body written by hand, `\t`/`\n`/`\r` as character references, `xml_safe`); `http/` (`HttpS3`: hyper-util pooled client, hyper-rustls with `ring` and system + Mozilla roots (`tls.rs`), path-style, keys encoded once with `/` kept, 3 retries (also of an `<Error>` in a 200; a lost `CompleteMultipartUpload` answer is recognised by an object of the parts' total size) — `mod.rs`; one request before signing, its payload SHA-256 (`ring`, once per call, on the blocking pool from 1 MiB) and its head timeout (60 s + 1 s per 16 KiB sent + 1 s per 16 MiB copied server-side) — `call.rs`; the operations, listings asked with `encoding-type=url` and decoded, a key XML cannot carry deleted alone — `ops.rs`); `memory.rs` (`MemoryS3`, feature `memory`; rejects what S3 rejects, incl. `InvalidPartOrder`); `fake.rs` (feature `fake`: the in-process `s3s` + `s3s-fs` server of this crate's and core's HTTP tests, listings URL-encoded, an unknown upload `NoSuchUpload` and part number 0 refused, like AWS; `serve_with` + `Faults` lose completion answers on purpose and refuse reads of, or copies to, chosen keys); `contract_tests.rs` (one suite run against `MemoryS3` and against `HttpS3` on that server)
- **`worker/`**: the processing-worker crate (#118, workspace member, package and binary `byteburrow-worker`; no dependency on core; layout and protocol in [`../worker/README.md`](../worker/README.md)). Feature `api` (what core depends on, `default-features = false`): `api.rs` — the versioned contract (`Envelope {v, …}`, `WorkerMessage` hello/heartbeat/waiting/fail, `CoreMessage` welcome/assign/cancel, `Assignment`, `TaskResult`, `TOKEN_PREFIX`, the data paths) — and `exif.rs` — the EXIF extraction (moved from core; `extract_exif(path)` for core's fallback, `try_extract(reader)` for the worker, `ExifMetadata::validate` for results). Feature `client` (default): `config.rs` (`BYTEBURROW_WORKER__*`, token a `SecretString`), `client.rs` (reconnecting WebSocket loop with backoff, ops on blocking threads, heartbeats, `fail` on errors; `run_watched` takes the ops as a `watch` channel and reconnects with a new hello when they change — `main` loads the face models on a background thread and adds `faces` once they are ready, so a slow download never holds the other ops back), `http.rs` (ureq data requests), `ops.rs` (`Op` trait, `all()`, the `metadata` op: a 256 KiB ranged head first, the whole image only if EXIF is not in it), `ops/thumbnails.rs`, `ops/analyze.rs` + `ops/analyze/colors.rs` (#121: palette colours by CIELAB ΔE; the LLM call is the op's `Staged::Wait`, which `client.rs` runs after the CPU permit is released, one at a time, heartbeating the task; it reports the task `waiting`, and up to `waits` waiting tasks leave `capacity` in its `admit`), `llm.rs` (#121: llama.cpp chat completions, `LLM_*` settings, keyword-list parsing), `ops/faces.rs` + `ops/faces/` (#120: `models.rs` — pinned YuNet/SFace downloads (10-minute timeout) checked by SHA-256 into `MODEL_DIR`, temp + rename; `detect.rs` — YuNet on tract at 640×640, output decoding + NMS; `align.rs` — 5-point similarity transform onto the ArcFace reference + bilinear warp; `embed.rs` — SFace 112² RGB / FaceONNX 128² BGR-centred, L2-normalised; `Op::models` feeds the hello's `models`); `api/faces.rs` is the faces contract (`FACE_MODELS`, `FacesParams`, `FacesResult::validate`), `api/analyze.rs` the analyze contract (`PALETTE`, `AnalyzeResult::validate`, `normalize_keywords`). `cargo tree -p byteburrow` has no worker client dependency
- **`src/config/`**: Configuration management
  - Global singleton config loaded from environment variables (`Config::from_env()` returns an error instead of panicking; `Config::from_vars` builds one from explicit variables for tests)
  - Access via `Config::get()` throughout the application
  - Secrets are `secrecy::SecretString` (`database_url`, `reverse_geocode_api_key`) or `crypto::Keys` (`secret_key`); `Config` derives a redacting `Debug` and is not `Serialize`
- **`src/crypto.rs`**: Keys derived from `BYTEBURROW__SECRET_KEY` (ADR 0009) — HKDF-SHA256 expands the 32-byte master key into a token-HMAC subkey (`Keys::hash_token`) and a ChaCha20-Poly1305 subkey (`Keys::encrypt`/`decrypt` with associated data `column_aad(table, column, row id)`, stored as `v2:` + base64(nonce ‖ ciphertext); `v1:` without associated data is refused — ADR 0009, #97). `Keys` has a redacted `Debug`
- **`src/xml.rs`**: Shared `quick-xml` text helper. quick-xml reports entity/char references (`&amp;`, `&#233;`) as separate `GeneralRef` events, so every parser (DAV request bodies) accumulates text across `Text` + `GeneralRef` via `push_general_ref` and trims the whole value — never per fragment
- **`src/password_input.rs`**: CLI password input (hidden TTY prompt via `rpassword`, or one stdin line) — passwords are never CLI arguments
- **`src/dlna/`** (#99, ADR 0022; guide [`dlna.md`](dlna.md)): the UPnP/DLNA media server, our own minimal MediaServer:1, off unless `BYTEBURROW__DLNA_ADDR`. `mod.rs` — `DlnaSettings` (`DLNA_ADDR`, `DLNA_NAME`, `DLNA_ANNOUNCE_IP`), `bind` (the HTTP listener and the SSDP socket, startup errors naming the setting; the announce address defaults to the interface routing to 239.255.255.250), `serve` (HTTP + SSDP, `try_join!`), `DlnaServer` (state: device UUID derived from name + port, `SystemUpdateID` = start time); `ssdp.rs` — `NOTIFY` alive/byebye for the five targets, `M-SEARCH` answers and parsing; `ssdp_loop.rs` — the UDP socket (`socket2`: `SO_REUSEADDR`/`SO_REUSEPORT` on `0.0.0.0:1900`, group joined on the announce interface, TTL 2), byebye + alive at start, alive every 5 min (each burst twice), byebye again when the loop stops or is dropped (`serve`'s SIGTERM/SIGINT arm), answers — to LAN sources only (`is_lan`: private, link-local, loopback IPv4; `bind` also refuses a non-LAN announce address) — after a random delay ≤ `min(MX, 3 s)` (at most 32 pending); `description.rs` — the device description and the two SCPDs (only the implemented actions); `soap.rs` — envelope parsing (quick-xml) and responses/faults (401/402/501/701); `control.rs` — ContentDirectory (`Browse` with paging — `RequestedCount` 0 or more than 500 = 500 —, empty search/sort capabilities, `GetSystemUpdateID`) and ConnectionManager (`GetProtocolInfo`, `GetCurrentConnectionIDs`, `GetCurrentConnectionInfo` of connection 0); `objects.rs` — the object id grammar (`0`, `s:`/`d:`/`i:` + UUID, `photos/…`, `music/…`, `movies/…`, tag values percent-encoded, `-` = unknown; only canonical forms parse); `library/` — every query joined to `storage.dlna` (`sql.rs`: `Filter` — a library's media `Family` is a constant condition matching the partial `entry` indexes —, items with audio/video/photo/thumbnail columns, groups; content held by several exported entries listed once per library, by its oldest entry), `folders.rs` (root: Photos, Music, Movies, then the exported storages; folder tree via `parent_id`, directories first, media files only), `photos.rs` (year → month of `photo.date`, *Undated*), `music.rs` (artists → albums → tracks, albums keyed by album artist + name, genres, all tracks; artists and albums by the album artist, `COALESCE(album_artist, artist)`; `NULL` tags as *Unknown …*), `movies.rs` (by name, by year of `COALESCE(video.recorded_at, entry.modified_at)`); a keyed container that holds nothing is fault 701; `didl.rs` — DIDL-Lite (every value through `xml`: characters XML 1.0 forbids replaced by U+FFFD, then escaped; classes, music tags, `res` with size/duration/resolution and `protocolInfo` with the DLNA flags, `upnp:albumArtURI` when the content has thumbnails); `media.rs` — `GET`/`HEAD /media/{entry id}` of a media file of a flagged storage through `web::content::file_response` plus `contentFeatures.dlna.org` and `transferMode.dlna.org`; `http.rs` — the router (`/description.xml`, `/scpd/*.xml`, `/ctl/*`, `/evt/*` — `SUBSCRIBE` accepted, no events —, `/media/{id}`, `/thumbnail/{hash}/{size}` via `web::thumbnail::serve`); answer URLs use the request's `Host`
- **`src/cli/`**: the `byteburrow` command line (#108); `src/main.rs` only parses and calls `cli::main`, which builds the runtime (no `#[tokio::main]`): `serve` a multi-thread one with `BYTEBURROW__WORKER_THREADS` workers (default: one per CPU), every other command a current-thread one. `mod.rs` holds the clap tree (no subcommand = `serve`) and the per-command config loading (`openapi`: none; `migrate`/`db`/`user`/`fixtures`: `Config::database_url_from_env` only; `serve`/`face`/`photo`/`worker`/`ftp`/`storage`: full `Config`), `serve.rs` the server startup (binds the FTP port first when `BYTEBURROW__FTP_ADDR` is set, and the DLNA HTTP port and SSDP socket when `BYTEBURROW__DLNA_ADDR` is set; the FTP and DLNA servers are more arms of the `select!`, and SIGTERM/SIGINT the one clean-stop arm (`main` then shuts the runtime down within 5 s); queues the `analyze` and `audio_meta` backfills), `ftp.rs` (`ftp add|list|revoke`), `storage.rs` (`storage add|list|dlna`: `--dlna` on add, `storage dlna <storage> on|off`, the flag in `list`; a local `--path` or S3 `--endpoint/--bucket/--prefix/--region/--access-key-id`, the secret from a hidden prompt or one stdin line; creation through `web::storage::create`, the API's logic), `migrate.rs`, `user.rs`, `face.rs`, `photo.rs`, `worker.rs` (`worker add|list|revoke`), `db.rs` (`db check`, `fixtures`) one command group each, and `confirm.rs` the `--yes` gate of the destructive commands (`fixtures`, `migrate down|fresh|refresh|reset`, `worker revoke`, `ftp revoke`: refused without `--yes` unless confirmed with a typed `yes` on a TTY)
- **`tests/integration/`**: the one integration-test binary — `main.rs` declares a module per suite; `common/` is the shared harness (one process-lifetime runtime, one `Config` via `ensure_config`, one migrated `*_test` DB, fixtures with unique names). All suites share the process, so a suite must not reset global state (`Config`, rate limiters, caches) or the schema; `common::scratch` gives a suite its own dropped-after `bb_scratch_*_test` database (migration up/down, and the worker round trips — a connected worker claims every due `metadata` task, which would race other suites). `worker_ws_integration` serves the full router on a loopback port and drives it with the real `byteburrow-worker` client (a dev-dependency) and a raw WebSocket client

## Frontend Structure

- **Vue 3.5 + TypeScript 5.9** with Vite 8; Vitest 5 + jsdom for tests; ESLint 10 (flat config) + typescript-eslint. Node version pinned in `frontend/.nvmrc` (26); CI reads the same file
- **Routing**: Vue Router 5 for SPA navigation; `/shared/:shareId/:path` browses a share granted to the user through the storage routes (the public share view was removed in #90 — public links are the server-rendered `/s/{token}/`; a SPA view follows in #107)
- **Styling**: `frontend/public/base.css` (colours, typography, light + dark via `prefers-color-scheme`, pinned with `<html data-theme>`) is copied as-is by Vite and served at `/base.css`; the SPA links it from `index.html` (pinned dark) and the server-rendered index pages link it too. `src/index.css` holds only SPA layout
- **Key libraries**:
  - `highlight.js`: syntax highlighting for code files
  - `marked`: Markdown parsing and rendering
  - `@lucide/vue` (1.x, successor of the deprecated `lucide-vue-next`): icon system — use the canonical 1.x icon names (`Trash`, `Pen`, `LoaderCircle`, …), not the legacy aliases
- **Components**: located in `frontend/src/components/` (pages and shared widgets such as UserSelect, TagDialog), with the pieces of the larger views in subfolders:
  - `explorer/` — the directory listing both file views share (`EntryList`, `EntryFilterBar`, `PathBreadcrumbs`, name/delete dialogs, `ShareSelector`, `InlineRename`): FileExplorer (`/files`) and SharedWithMe (`/shared`) compose them
  - `viewer/` — `ViewerHeader` (shared by FileViewer and MediaViewer; its tag button shows when `canTag`: admins, and in MediaViewer also a writable-share recipient — SharedWithMe passes `canWrite`) and `TextContentPane` (preview / Markdown split editor)
  - `share/` — `ShareModal` + `ShareSettingsForm` (shared by ShareDialog and GlobalShareEditDialog), `EntryShareList`
  - `photos/` — PhotoLibrary's `PhotoDateNav`, `PhotoFilterBar` (keyword search + colour swatches, #121) and `PhotoLightbox` (shows the photo's keywords and `PhotoColorDots`; a tag button opens `TagDialog` at the photo's entry when `photoTagTarget` — `utils/photo.ts`, from the response's `can_write` — allows it, #112); the palette names and their CSS colours are `utils/photoColor.ts`, a copy of the worker's `PALETTE` (a core unit test in `photo/filter.rs` fails when they differ); `layout/` — App's `AppSidebar` and `UserMenu`
  - `Thumb` + `FileIcon` (#119) — every view that shows entries or photos (EntryList, PhotoLibrary, PhotoLightbox, MediaViewer) renders `Thumb`: the public thumbnail when the listing's `has_thumbnail` says one is stored (`thumbSrc` / `getThumbnailUrl` in `utils/file.ts` return null otherwise, so no request is known to 404), else — or when it fails to load — the bundled type icon of `fileCategory` (`utils/file.ts`, twin of `icons::category`), drawn by `FileIcon` as a CSS mask over `currentColor` so it follows the theme
  - Faces (#120): `WhoIsThis` (`/who`, "Who is this?") lists the unknown-face clusters from `/api/face/clusters` as `FaceClusterCard`s — name a cluster with an existing contact (or, admin, a new one) or take a face out of it — with its state and actions in the `useFaceClusters` composable; `FaceCrop` cuts a face out of its image's `large` thumbnail in CSS from the normalised bbox (`utils/faceCrop.ts`: a padded square kept inside the image), also used by FaceManagement's review rows
  - Management pages mirror each other (header + list + modal + confirm pattern): UserManagement, GroupManagement, TagManagement, StorageManagement, ShareManagement, FaceManagement (contacts + face review queue, `/faces` — the UI half of the #26 confirmation flow), WorkerManagement (`/workers`, admin: worker tokens from `/api/admin/workers` with connected / last-seen status, revoke); the user-menu pages AppPasswords (`/app-passwords`) and FtpDrops (`/ftp-drops`, #96: create with name, storage and folder, list with storage/folder/created/last used, revoke — state in `useFtpDrops`); StorageManagement's form has a *DLNA* checkbox (the `dlna` flag, ADR 0022; request bodies built in `utils/storageForm.ts`) and the list a *DLNA* column; users, groups, storages and workers share `src/styles/management.css` (imported with `<style scoped src>`), the `EditDialog` shell and the `useEditDialog` composable; `OneTimeToken` shows a just-created secret once with a copy button (App Passwords, FTP Drops, Workers)
- **Composables** (`frontend/src/composables/`): `useAuth` (session), `useRoutedDirectory` (a storage/share + path kept in the route), `useEntryFilter` (name/tag filter of a listing), `useTags` (tag names), `useEditDialog` (create/edit form state), `usePhotoDate` (photo date selection in the route params), `usePhotoFilter` (the photo listing's `?keyword=` / `?color=` filter in the route query, passed through to the API), `usePhotoListing` (what the Photos page shows: with a filter the server applied — `filtered` — the library-wide search, `/api/photo/search`, page by page with "Load more", deduplicated by hash; otherwise the selected date; a request generation drops stale responses), `useFaceClusters` ("Who is this?" clusters and decisions), `useFtpDrops` (the FTP drops page: drops, target storages, the create form with the server's name rule, the one-time password); view-independent logic lives in `frontend/src/utils/` (`share.ts`, `shareSettings.ts`, `photo.ts`, `highlight.ts`, `worker.ts`, `faceCrop.ts`, …), each with a `*.test.ts`
- **Generated API client** (`frontend/src/api/`): request/response types come from
  the server's OpenAPI spec, not hand-written duplicates — see below. `frontend/src/types`
  and `frontend/src/services` re-export / consume these generated types so the
  frontend can never silently drift from the backend contract.

## Application Flow

1. **Startup**: `byteburrow serve` (`src/cli/serve.rs`, the default command of `src/main.rs`) loads config (before building the runtime, which it sizes), initializes tracing, connects the web runtime's pool (`crate::connect` with `Config::web_pool_size`: `BYTEBURROW__DB_MAX_CONNECTIONS`, default 4 — ADR 0012 — minus the task runner's `TASK_CONCURRENCY + 1`, which it opens itself on its own runtime; the admin commands use 2), runs pending migrations
2. **Concurrent execution**: the task runner is spawned on its own OS thread with a dedicated low-priority (`nice 10`) current-thread Tokio runtime and its own DB pool (`src/job/runner.rs`); the main Tokio runtime (`BYTEBURROW__WORKER_THREADS` workers) then runs the inotify watcher and web server concurrently via `tokio::select!`, whose third arm is the runner's exit signal (a dead runner thread ends the process non-zero)
3. **Request handling**: Axum router → Auth extractor → Handler → Database/Filesystem → Response
4. **State management**: `AppState` contains DB connection, config, Jinja templates, the inotify reload signal and the live worker connections (`WorkerHub`)
5. **Background work**: the write path and a few handlers enqueue durable tasks (`job::queue`); the task runner executes them

## OpenAPI / Swagger

All API endpoints are annotated with `#[utoipa::path(...)]` and grouped by tags. The central `ApiDoc` derive lives in `src/web/openapi.rs`.

**Tag grouping:**

| Tag | Description | Module |
|-----|-------------|--------|
| `user` | User management (login, CRUD, password, own app passwords) | `src/web/user.rs`, `src/web/user/session.rs`, `src/web/app_password.rs` |
| `group` | Group management (CRUD) | `src/web/group.rs` |
| `tag` | Tag management (CRUD) | `src/web/tag.rs` |
| `storage` | Storage CRUD (list, get, create, update, delete; local or S3) + scan (local only) | `src/web/storage/crud.rs`, `src/web/storage/update.rs`, `src/web/storage/maintenance.rs` (scan) |
| `file` | File bytes (`GET`/`PUT raw/{path}`, `?download=1`) | `src/web/entries.rs` |
| `entry` | Entries by `?path=` (list, create, rename, remove, tags) | `src/web/entries.rs` |
| `share` | Share management (`/api/storage/{id}/shares`, `/api/shares…`) and the token API (`/api/share…`, `X-Share-Token`) | `src/web/shares.rs`, `src/web/share_by_id.rs`, `src/web/share_token.rs` |
| `thumbnail` | Hash/processing trigger (thumbnails themselves are served publicly at `/thumbnail/{hash}/{size}`, outside the spec) | `src/web/storage/maintenance.rs` |
| `meta` | File meta lookup + service `health`/`version` | `src/web/storage/lookup.rs`, `src/web/meta.rs` |
| `photo` | Photo listing by date, filtered by keyword and colour | `src/web/photo.rs` |
| `worker` | Processing-worker credentials (admin: create — token shown once, list with `connected`/`last_seen_at`, revoke) at `/api/admin/workers`; the worker's own `/api/worker/…` routes are an internal contract (`worker/src/api.rs`), not in the spec | `src/web/worker/admin.rs` |

**When adding a new endpoint:**
1. Add `#[utoipa::path(..., tag = "...", ...)]` annotation to the handler
2. Register the handler in `ApiDoc`'s `paths(...)` in `src/web/openapi.rs`
3. Register any new request/response schemas in `components(schemas(...))`
4. If introducing a new tag, add it to the `tags(...)` list
5. Make the handler reachable from `src/web/openapi.rs`: `pub(crate)` in a top-level route module, or `pub(super)` in a submodule its parent re-exports with `pub use`
6. Run `make openapi-generate` to refresh `frontend/openapi.json` and the generated
   TypeScript types, then commit both — `make lint` runs `openapi-check`, which fails
   the build if the committed spec has drifted from the Rust code

**Swagger UI** is available at `/api/docs/`, OpenAPI JSON at `/api/docs/openapi.json`.

### Generated TypeScript client

The frontend does not hand-write API types. The spec is the single source of truth:

- `pub fn openapi_json()` in `src/web/openapi.rs` serializes `ApiDoc::openapi()`; the
  `byteburrow openapi` subcommand prints it (no DB / server needed).
- `make openapi-spec` dumps it to `frontend/openapi.json` (committed).
- `frontend/src/api/schema.d.ts` is generated from that file by `openapi-typescript`
  (`npm run generate`, also run automatically by `npm run build`).
- `frontend/src/api/index.ts` maps the raw schema to friendly aliases (`User`,
  `Storage`, `Shared`, request bodies, …) that the rest of the app imports.
- `frontend/src/utils/api.ts` is the typed client: `openapi-fetch` over
  `paths`, so every JSON URL, parameter and body is checked against the spec
  (`unwrap` throws the API's error message; `getAllPages` walks paginated
  lists). Services in `frontend/src/services` are the only callers;
  components never build JSON URLs.
- `frontend/src/utils/url.ts` is the one builder of URLs that carry a file
  path in the URL itself — `rawUrl` (`?download=1` for downloads),
  `thumbnailUrl` (the public `/thumbnail/{hash}/{size}`), `iconUrl` (`/icons/{category}.svg`), `publicShareUrl` (`/s/{token}/`) — encoding
  every segment with `encodeURIComponent`, so `#`, `?`, `%` and spaces
  round-trip.

`make openapi-generate` runs the whole chain (spec → types); `make openapi-check`
(wired into `make lint`) fails if `frontend/openapi.json` is stale.

## Key Patterns

### Authentication
All protected routes use the `Auth` extractor. It automatically:
- Extracts credentials from Bearer token, Basic auth, or the `session_token`
  cookie (checked in that priority order)
- Validates token/credentials against database
- Returns authenticated user model
- Updates token activity timestamp

The accepted transports are exactly: `Authorization: Basic` (CLI and the
DAV/CalDAV/CardDAV gateways), `Authorization: Bearer` (API clients), and the
`session_token` HttpOnly cookie (the SPA — see below). `?token=` query
parameters were removed as a token-leakage vector (issue #36): URLs end up in
proxy/server access logs, `Referer` headers, browser history, and bookmarks,
so a query-borne session token leaks far beyond the request that carried it.
Requests authenticating *only* via `?token=` are rejected with 401.

**App passwords** (ADR 0014) are checked first: a Basic password or Bearer
token starting with `bbapp_` is resolved by its HMAC in `app_password`
(`auth::app_password`) — the owner must be enabled and, for Basic, carry the
given username; it never falls back to the account password. Revocation is
immediate (no cache). Only the `Authorization` header carries one (never the
cookie). Users manage them under `/api/user/me/app-passwords` (frontend: *App
Passwords* in the user menu). An app-password caller is marked
`Auth::via_app_password` and gets 403 from `web::app_password::require_session`
on credential management (app-password CRUD, password change), on share
create/update/delete (a share outlives its creator's token) and, via
`require_admin`, on every admin route — data access only.

Other Basic credentials (sent on every DAV request) are verified through
`auth::basic::authenticate` — see ADR 0013 for the verified-credential cache,
the unknown-user dummy hash and the failed-attempt limits (10 failures / 60 s
per client IP and per username → 429 with `Retry-After`; the login endpoint
also keeps its all-attempts limit of 10 / 60 s per IP).

**FTP drops** (ADR 0018, `src/ftp/credential.rs`) are a separate credential
kind in their own table: the `Auth` extractor never looks at `ftp_drop`, and
the FTP server looks at nothing else, so a drop is refused by Basic, Bearer,
DAV, Nextcloud and worker routes, and account and app passwords are refused
over FTP. Failed FTP logins fill the same `ip:` bucket and a per-drop
`ftp:<name>` bucket (not `user:`, so a drop named like an account never
locks that account's login).

Auth rejections render as the same JSON `ErrorResponse { error }` envelope as
`ApiError` (see Response Envelopes below); 401s additionally carry
`WWW-Authenticate: Basic realm="Cloud"` so credential-aware native clients
(DAV gateways, CLI) can prompt for Basic credentials.

`POST /api/user/login` sets the session token only as an `HttpOnly;
SameSite=Strict` cookie — it is never returned in the JSON response body, so
it stays unreachable from JavaScript (XSS-hardening, issue #10). The frontend
relies on the browser sending this cookie automatically; `POST
/api/user/logout` revokes the token server-side and clears the cookie.

Client IP addresses recorded on tokens (`token.ip_address`) only trust
`X-Forwarded-For`/`X-Real-IP` when `trust_forwarded_headers` is enabled in
config — otherwise the real TCP peer address (`ConnectInfo`) is used, since
these headers are trivially spoofable by any direct client.

`GET /api/ws` requires `Auth`. Thumbnails are public: `GET
/thumbnail/{hash}/{size}` needs no login — the SHA-256 content hash, learnt
only from a listing the caller could read, is the capability (ADR 0010
decision 8, #119); the authenticated `/api/storage/thumbnail/…` route is gone.

Admin-only routes additionally call `require_admin(&auth)` (which also
rejects app-password callers, ADR 0014).

Handlers that touch a specific storage or entry must additionally enforce
ownership to avoid IDOR — the `Auth` extractor only proves *who* the caller
is, not that they may act on the requested resource:
- `require_storage_access(&auth, &storage, &db)` — storage *metadata* only
  (`GET /api/storage/{id}`; `GET /api/storage` applies the same rule to
  every storage at once as the `accessible_storages` condition, filtered,
  counted and paged in SQL). Grants access to
  admins, the storage's default owner/group, and anyone holding an unexpired
  share (by user or by group) on any entry in that storage. Does not gate content — never use it to authorize a handler
  that reads or mutates a specific path.
- `require_storage_path_access(&auth, &storage, path, &db)` /
  `require_storage_path_write_access(&auth, &storage, path, &db)` — the
  storage file/directory content endpoints (entries, tags, raw, index, DAV),
  called through `Scope::read` / `Scope::write` for logged-in principals. Admins and the storage's default owner/group
  get full access; a share only grants access to *its own entry's subtree*
  (the requested path must equal or descend from the shared entry's path),
  and the write variant additionally requires the share's `can_write` flag.
  `rename` must check both the source and destination path. These helpers
  only ever see validated paths: `.`/`..` segments and control characters are
  rejected at the request boundary (`safe_path`), and again inside the helper.
- `require_entry_owner(&auth, &entry, &db)` — share-management endpoints
  (list/create/update/delete a share). Deliberately stricter than
  `require_storage_access`: only admins, the entry's owner (`entry.user_id`),
  and members of the entry's owning group (`entry.group_id`) may manage its
  shares — being a share *recipient* does not grant management rights.
- `access::require_hash_access(&auth, &hash, write, &db)` — content-addressed
  endpoints (`GET /api/storage/meta/{hash}`, face assignment/confirm with
  `write`). These aren't owned directly, so access is granted when the caller
  reaches at least one entry with that hash: in a storage they reach whole, or
  under one of their unexpired share roots (writable for `write`) and
  resolving inside it; admins always pass. The photo and face listings use the
  same `ContentAccess` filter (#109, ADR 0005).

### Sharing
**Access scope:** a share grants access to the shared entry's **subtree only**
— the shared entry and everything below its path, never the rest of the
storage. This is the model enforced by the authorization helpers above
(content via `require_storage_path_access`, content by hash — photos, faces,
meta — via `access::ContentAccess`, metadata-only visibility via
`require_storage_access`) and is recorded in
[ADR 0005](adr/0005-share-access-scope.md).

**Shares are an auth scope, not a route family** ([ADR 0016](adr/0016-storage-api-shares-as-auth-scope.md)):
logged-in recipients find their shares in `GET /api/shares/with-me` (storage
id + root path) and use the ordinary `/api/storage/{storage_id}/…` routes; a
public-link token holder uses `/api/share/…` with the `X-Share-Token` header
(the same handlers, through `Scope`, with share-relative paths) or the public
link `/s/{token}/…` (plain HTML index or file bytes). Token access — and only
token lookups — are rate-limited per IP (`rate_limit::share_token_lookup`,
around the lookup in `Scope` and `/s/`): only failed lookups (unknown/expired
token, 404/410) count, an IP over the budget gets 429 before the lookup, and a
valid link records and holds nothing, so valid-link requests never count
toward the limit however many are in flight (an IP already over its budget is
refused on valid links too — ADR 0016 known limitations). Concurrent misses may slip past the budget check
before the first is recorded; tokens have 122 random bits, so the limit is
about database load, not the odds of a guess.

Public-link share tokens (`shared.token`, unique) are **share identifiers,
not secrets** (ADR 0016): a capability link the owner hands out and can revoke
at any time. They are stored plain and looked up by equality, so the owner
reads the link back from every share listing and `GET /api/shares/{id}`
(`ShareResponse.token`); recipients (`with-me`) see only `has_public_link`.
A token may appear in request logs; its 122 random bits keep it unguessable
and failed lookups are rate-limited. Toggling `public_link` back on for a
share that already has one keeps the existing token, so distributed links
keep working.

Each share records its creator in an explicit `shared.owner_id` column (issue
#32), set to the authenticated user at creation. This is the authoritative
"who created this share" record: the "my shares" listing (`GET
/api/shares`) filters on `owner_id` rather than deriving ownership from
the backing entry, and `ShareResponse` surfaces it as `owner_id`. Share-*management*
authorization still goes through `require_entry_owner` (above), so the entry's
owner/group and admins retain control regardless of who created a given share.

### Database Access
- Use SeaORM entities from `crate::entity::{user, group, storage, entry, ...}`
- Database connection available via `State<Arc<AppState>>` in handlers
- Access as `state.db`

### Response Envelopes
The JSON surface follows a small set of shared shapes (see
[ADR 0004](adr/0004-api-response-conventions.md)); errors and acknowledgements live in `src/web/error.rs`, pagination in `src/web/pagination.rs`:

- **Errors** — `ErrorResponse { error }`, produced by the `ApiError` enum's
  `IntoResponse`. Handlers propagate with `?` / the `bad_request(..)`,
  `forbidden(..)`, … constructors rather than building tuples by hand. A 500
  (`ApiError::Internal` / `ApiError::Db`) always has the generic body
  `"Internal server error"` (`INTERNAL_BODY`); the detail is only logged,
  inside the request span carrying the `x-request-id` returned to the client.
- **Acknowledgements** — `MessageResponse { message }`, built with the
  `message(..)` helper, for endpoints whose only useful response is a
  confirmation (deletes, queued jobs, tag updates). Do **not** reintroduce
  ad-hoc `Json(json!({"message": ...}))`.
- **Everything else is a named `ToSchema` struct** (e.g. `MeResponse`,
  `HealthResponse`, `VersionResponse`, `DirectoryListingResponse`,
  `ShareInfoResponse`) — no untyped `json!` object literals in handlers.

### Pagination
List endpoints accept `?page` (1-based) and `?per_page` via the shared
`Pagination` extractor (default `per_page` 50, capped at
`Pagination::MAX_PER_PAGE` = 200) and return the `Page<T>` envelope
(`items`, `page`, `per_page`, `total`, `total_pages`):
```rust
let paginator = user::Entity::find().paginate(&state.db, pagination.per_page());
let total = paginator.num_items().await?;
let users = paginator.fetch_page(pagination.page_index()).await?;
Ok(Json(Page::new(items, total, &pagination)))
```
Adopted by the flat admin lists (`GET /api/user`, `/api/group`, `/api/tag`,
`/api/storage`). Photo lists and share/directory listings are not yet
paginated (deferred — see ADR 0004). The Vue services keep a plain `T[]` view
by walking pages through `api.getAll()`.

> **Naming:** JSON routes are nouns with the path as a `?path=` query
> (`entries`, `entries/tags`, `shares`, `hash`); the path stays in the URL only
> for raw bytes, the index, public links and DAV (ADR 0016, superseding ADR
> 0004 decision 5).

### File Operations
Use the `Storage` wrapper instead of direct filesystem access; **every mutation goes through its write methods** so the filesystem, the `entry` rows and the task queue stay consistent (ADR 0011):
```rust
let storage = Storage::find_by_id(&db, storage_id).await?;
let entries = storage.list_directory_fs(sub_path).await?;
let stat = storage.stat(sub_path).await?;                  // kind, size, ETag, content type
let bytes = storage.read_range(sub_path, 0..stat.size).await?; // streamed
// handlers serve files with web::content::file_response — never a local path
storage.put(&db, path, body.into_data_stream()).await?; // streamed, hashed while writing
storage.mkdir(&db, path).await?;
storage.rename(&db, from, to).await?;                     // rows keep ids → shares survive
storage.copy(&db, from, to).await?;
storage.remove(&db, path).await?;                         // GC of unreferenced content
```
`get_full_path` only joins lexically — use `resolve_safe_path*` for anything driven by request input.

### Background Tasks
Work is enqueued into the durable `task` table (inside the caller's transaction where there is one), then the runner is woken after commit:
```rust
queue::enqueue_content(&txn, &hash).await?;        // per-content processing, once per hash
queue::enqueue_rehash(&txn, entry_id, stat.size, stat.modified_at,
                      OnExisting::RearmIfChanged).await?; // re-hash after an external change
queue::enqueue_face_rematch(&db).await?;            // re-decide the active model's suggestions
queue::wake();
```
`POST /api/storage/{id}/hash?path=&mode=` is the admin trigger: `auto` reconciles by size + mtime, `hash_only` re-hashes, `force` re-hashes and re-arms metadata extraction.

### Face recognition

The worker extracts, core decides (ADR 0020, #120):

1. **Extraction** (worker op `faces`): YuNet detects faces (box, five
   landmarks, score), each is aligned to the ArcFace reference points and
   embedded by the task's model (SFace, or the optional FaceONNX).
   `face/store.rs` inserts the `face` rows once per image and an embedding
   per model; a second model's task carries the stored faces, so the worker
   only embeds them. New faces of the active model are matched at once.
2. **Matching** (`face/matching.rs`): Postgres returns, per machine-decided
   face (neither confirmed nor pinned), its nearest *confirmed* exemplar of
   the same model and the nearest one of another contact (two HNSW kNN
   lookups; pgvector ≥ 0.8 for `hnsw.iterative_scan`); `face_match::decide` applies the
   threshold and margin. A match is a **suggestion** (`contact_id` set,
   `confirmed = false`). Other models' embeddings are never compared.
3. **Human decisions**: `PUT …/assignment` pins a label; `POST …/confirm`
   makes the face an **exemplar**; `DELETE …/confirm` withdraws that (the
   pinned label stays); removing a face from a cluster pins it as nobody.
   Pinned faces are never re-suggested. Each change of the exemplar pool
   queues `face_rematch`, which re-decides every suggestion in keyset
   batches; `meta.custom["face_embeddings"]` follows.
4. **Clustering** (`face/cluster.rs`): unknown faces are grouped by their
   kNN neighbours (HNSW, similarity ≥ the threshold); naming a cluster
   confirms all its faces at once and re-matches — only while its
   membership still matches the `revision` the client listed.

Naming a person therefore retroactively tags their existing photos without
re-extracting anything — stored embeddings are re-scored, not recomputed.
