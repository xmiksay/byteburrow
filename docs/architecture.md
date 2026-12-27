# ByteBurrow — Architecture Reference

Deep reference for ByteBurrow's module layout, request flow, and key patterns. See [`../CLAUDE.md`](../CLAUDE.md) for the project brief, build commands, and engineering rules. Decisions behind *why* things are shaped this way live in [`adr/`](adr/).

## Backend Structure

- **`src/web/`**: Axum HTTP layer
  - `mod.rs` — `routes()` assembles every route (API under `/api`, DAV, Swagger, SPA fallback); `run()` adds the CSRF/CORS/security-header layers and serves it. Integration tests that need the real nesting use `routes()`
  - Route modules: `user.rs`, `app_password.rs`, `group.rs`, `storage.rs`, `tag.rs`, `photo.rs`, `face.rs`
  - `app_password.rs` — the caller's own app passwords (tag `user`, merged into the `/api/user` router): `GET`/`POST /api/user/me/app-passwords`, `DELETE /api/user/me/app-passwords/{id}` (404 for another user's id, admins included; 403 when called with an app password, as are share create/update/delete). The plaintext token is only in the create response (ADR 0014). Its OpenAPI fragment (`AppPasswordApi`) is nested into `ApiDoc` under `/api/user/me`.
  - `face.rs` — the contacts/faces management API (tag `face`, mounted at `/api/face`): contact CRUD, paginated listing of detected faces (`GET /refs`, filtered by `contact_id`/`confirmed`/`unassigned`), the human assignment (`PUT /refs/{id}/assignment`) and confirm step (`POST`/`DELETE /refs/{id}/confirm`), and the queued backfill (`POST /rematch` → 202, a `face_rematch` task). Reads follow the thumbnail/meta hash-access rule (a face is visible iff the caller can access a storage holding an entry with that hash); every mutation is admin-only, like tag management. See "Face recognition confirmation flow" below.
  - WebSocket support in `ws/`
  - **DAV gateway** (`dav/`): WebDAV (RFC 4918), CalDAV (RFC 4791), and
    CardDAV (RFC 6352) served under `/dav/storage/<storage_id>/<path>`. All
    three protocols operate on existing storages — calendars are directories
    of `.ics` files, address books are directories of `.vcf` files — and go
    through the same `Auth` extractor (Basic auth works for native clients)
    and `require_storage_path_access` / `require_storage_path_write_access`
    authorization as the REST API. `webdav.rs` implements the core HTTP
    method surface (OPTIONS, PROPFIND, GET/HEAD/PUT, MKCOL, DELETE, COPY,
    MOVE, LOCK/UNLOCK, PROPPATCH); `caldav.rs` adds `MKCALENDAR` +
    `calendar-query`/`calendar-multiget` REPORT; `carddav.rs` adds
    `addressbook-query`/`addressbook-multiget` REPORT (the REPORT body
    parsing both share lives in `report.rs`); `util.rs` holds the
    XML (de)serialization, `207 Multi-Status` rendering, and the in-memory
    lock manager; `destination.rs` parses the COPY/MOVE `Destination` header
    (percent-decoded, validated, same storage only — cross-storage COPY/MOVE
    is a 400). MOVE needs write access on source and destination, COPY read
    on the source and write on the destination.
  - `safe_path.rs` — request-boundary path validation (ADR 0005): a
    `from_fn` layer on the storage and DAV routers rejects, after
    percent-decoding, any path (and DAV `Destination`) with a `.`/`..`
    segment, NUL or control character with 400 — before `Auth` or any handler
    runs. The path authz helpers call `safe_path::validate` again so
    body-borne paths (e.g. `rename`'s `new_path`) are covered too.
  - `request_id.rs` — `x-request-id` (UUID via tower-http `SetRequestIdLayer`,
    echoed by `PropagateRequestIdLayer`) plus the `TraceLayer` span that
    records it, so a logged 500 can be matched to the response.
  - `rate_limit.rs` — process-local fixed-window limiters: login attempts and
    share lookups per IP, and failed password verifications per IP and per
    username (`auth_failure_limiter`, ADR 0013).
  - OpenAPI documentation via `utoipa` + `utoipa-swagger-ui` (available at `/api/docs/`)

- **`src/auth/mod.rs`**: Authentication system
  - `Auth` extractor for Axum handlers (supports Bearer tokens, Basic auth, and the `session_token` cookie; `?token=` query auth was removed as a leakage vector, issue #36)
  - Token-based authentication with expiration and activity tracking
  - Password hashing using Argon2id with a per-user random salt (`Auth::hash_password` / `basic::verify_password`); only Argon2id PHC hashes verify (the legacy SHA-256 path was removed, ADR 0009). Session and share tokens are hashed at rest with `Auth::hash_token` — HMAC-SHA256 keyed by the token subkey derived from `BYTEBURROW__SECRET_KEY`.
  - User session management
  - `src/auth/app_password.rs` — app passwords (ADR 0014): `bbapp_` + 32 random bytes base64url, stored as `Auth::hash_token`; accepted as the Basic password (owner's username required, checked before and instead of Argon2 for `bbapp_` values) and as a Bearer token; no cache, so revocation is immediate; failures feed `auth_failure_limiter`; `last_used_at` written at most once a minute
  - `src/auth/basic.rs` — password verification for Basic auth and `POST /api/user/login` (ADR 0013): Argon2 in `spawn_blocking`; a 5-min, 1024-entry cache of successful verifications keyed by the HMAC of `username\0password` (a hit is re-checked against the user's current password hash and `enabled`); a dummy Argon2 verification for unknown usernames; failed attempts rate-limited per client IP and per username (429 + `Retry-After`)

- **`src/storage/`**: Core storage abstraction — local filesystem only (the Nextcloud backend of ADR 0008 was removed in #87; ADR 0015)
  - `Storage` wrapper (`mod.rs`): reads — `list_directory_fs`, `list_directory`, `stat_entry -> EntryStat`, `entry_exists`, `read_file`, `read_file_prefix`; every user-driven path goes through `resolve_safe_path*` (canonicalized, traversal rejected)
  - **Single write path** (ADR 0011, #89) — `write.rs` (`put` streaming upload, `put_bytes`, `mkdir`, `rename`, `remove`) and `copy.rs` (`copy`): each changes the filesystem **and** the `entry` rows in one DB transaction (every DB statement first, the FS operation last, right before commit — a failing statement leaves the disk untouched, a failing FS operation rolls the rows back; the transactional part runs on a spawned task, so a client disconnect cannot cancel it between the FS operation and the commit), garbage-collects content no entry references any more and enqueues processing. `put` streams the body to a `.byteburrow-upload-*` temp file in the target directory while hashing (SHA-256), up to `BYTEBURROW__MAX_UPLOAD_BYTES` (413 beyond), fsyncs, renames it into place and stores the hash in the same transaction — no body is buffered. `rename.rs` (`rename`, locking source and destination in path order and deleting any stale rows at the destination) keeps row ids (shares, owners, notify flags survive) and rewrites a subtree in one `UPDATE … path = new || substr(path, …)` (an untracked source is indexed at the destination, a directory by a scan after commit, and stale rows under it are dropped); `remove` removes a dangling symlink itself and forgets the rows of a path already gone from disk; `copy` copies the tree (symlinks and special files skipped, never followed) to a temp sibling *before* the transaction and only swaps it into place inside it, carrying the source hash when the source row is current and the file unchanged since copying. `rename`/`copy` re-check the destination under its path lock and replace an existing one (the link itself counts, even a dangling symlink) only with `overwrite` (WebDAV `Overwrite: T`; REST and share renames get 409) and refuse a destination inside the source or containing it (it would delete the source). Every door uses them: REST (incl. share-scoped), WebDAV/CalDAV/CardDAV, inotify and scan; handlers never write `entry`
  - `rows.rs` — row primitives used inside those transactions: `INSERT … ON CONFLICT (storage_id, path)` upserts, ancestors ensured top-down with `FOR KEY SHARE` before the target rows are locked, a subtree delete locking parent-first (`ORDER BY path FOR UPDATE`) — one consistent row lock order — subtree delete/move with an escaped `LIKE` (a delete also drops the deleted entries' `hash` tasks), an upsert with an unknown hash keeping the existing one while kind/size/mtime match, and `lock_path_row` (row lock, or an advisory path lock when the row does not exist yet, so racing creators see each other's replaced content)
  - `gc.rs` — `gc_hashes` (ADR 0011 decision 6: `meta`, `photo`, `face_reference` and tasks of an unreferenced hash go in the same transaction, thumbnails after commit) and `purge_storage` (storage deletion with its rows, collecting their content)
  - `temp.rs` — `.byteburrow-upload-*` temps: `is_temp_name` (any path component; reconcilers skip them), `TempGuard` (removes the temp on failure or when the request future is dropped), and the scan's sweep of temps older than a day (crash leftovers)
  - `reconcile.rs` — reconciling changes made **outside** ByteBurrow (inotify, `POST /scan`): `reconcile_path` detects change by size + mtime (an unchanged path costs a `SELECT` and a `stat`, the file is never read) and queues a `hash` task for new/changed files; `reconcile_rename` moves rows of an external rename; `scan` walks a subtree and drops rows of vanished paths (`forget` re-checks the disk under the path's row lock, so a racing write keeps its row); `ensure_entry`, `set_notify`
  - `hash.rs` — `rehash_entry`, the `hash` task: re-hash a file changed outside ByteBurrow (retried if it changes while being hashed; a no-op when the write path recorded newer content meanwhile), GC the old content, queue the new content's processing
  - `DirectoryEntry` type for representing files/folders; helper modules `content_type.rs`, `thumbnail.rs`

- **`src/entity/`**: SeaORM database models
  - Core entities: `user`, `group`, `storage`, `entry`, `tag`, `token`, `photo`, `shared`, `meta`
  - `app_password`: named per-device credentials (`user_id` FK cascade, unique `token_hash`, `last_used_at`); no `Serialize`, redacting `Debug` (ADR 0014)
  - `group_user`: many-to-many relationship between groups and users
  - `entry`: one row per path, unique `(storage_id, path)`, indexed `parent_id` and `hash` (content identity, ADR 0011); written only by the `Storage` write path / reconcilers
  - `task`: the durable processing queue (ADR 0010 decisions 2/9) — `(hash, kind, params, params_key, status, lease_until, attempts, next_attempt_at, last_error)`, unique `(hash, kind, params_key)`; written only through `job::queue`
  - `contact`, `face_reference` (unique `(hash, face_index)`): face-recognition data (see "Face recognition confirmation flow" below). Since #88 core has no producer of new faces — detection/embedding returns with the processing worker (ADR 0010, ADR 0020) — but existing rows, labeling and re-matching keep working. Each `face_reference` stores the embedding **plus its model identity** (`model_id`, `model_version`, `dim`); recognition refuses to compare embeddings across different model identities so a model swap can't silently corrupt matches (see `src/face_match.rs`).

- **`src/face_match.rs`**: The single host-side "is this a known person?" routine. The re-match pass (`src/job/face.rs`, also behind `POST /api/face/rematch`) and the CLI `face-match` tool route through `match_embedding`, so the threshold and ambiguity rules live in one place instead of two disconnected matchers with disagreeing hardcoded thresholds. It scores each contact by its nearest confirmed exemplar and applies two configurable guards: a **similarity threshold** (`BYTEBURROW__FACE_MATCH_THRESHOLD`, default 0.8) and a **margin** (`BYTEBURROW__FACE_MATCH_MARGIN`, default 0.05) rejecting matches where a different contact is almost equally close. Cross-model exemplars are refused (not scored 0); cosine similarity returns `None` on a dimension mismatch rather than a silent 0.

- **`src/geo.rs`**: The photo-location provider seam (#2). After the `metadata` task persists a photo's EXIF coordinates, `resolve_photo_place` reverse-geocodes them into a human-readable place stored on `photo.place` (surfaced as `PhotoResponse.place`). The provider is a **URL template** (`BYTEBURROW__REVERSE_GEOCODE_URL`) with `{lat}`/`{lng}`/`{key}` substitution — the default is the Google Maps Geocoding API format (needs `BYTEBURROW__REVERSE_GEOCODE_API_KEY`); a self-hosted Nominatim template works unchanged because both response shapes are parsed. Results are cached per coordinate (rounded to ~11 m), failures are memoized and never fail the task, and empty URL disables the feature. Existing libraries backfill via `byteburrow_cli photo-geocode [--limit N]`.

- **`src/job/`**: Durable task queue + core's task runner (ADR 0010 decisions 2, 6, 9; ADR 0011 decision 5)
  - `queue.rs` — the `task` table API: `enqueue` (`OnExisting::RearmFailed` for per-content work via `enqueue_content` — a `done` task is the completion record, so processed content is never redone and an unchanged re-scan is free, while a `failed` one is re-armed by the next new reference to the content; `OnExisting::Keep` leaves any existing task as is; `OnExisting::Rearm` for work that must run again — a running (`leased`) task stays leased but is marked for a re-run (attempts reset to 0), which `complete` turns back into `pending`; `OnExisting::RearmIfChanged` for `hash` tasks, whose params carry the file's size + mtime — a re-scan of the same unhashed file keeps a pending/leased/failed task, so the attempts cap holds), `lock_hashes` (a transaction's content-hash advisory locks, sorted, taken at once), `claim` (`FOR UPDATE SKIP LOCKED` + a lease; an expired lease returns the task to the queue, and one that used up `MAX_ATTEMPTS` is failed), `renew` (the runner extends a running task's lease every `LEASE_SECS / 3`, so a long task is not reclaimed), `complete` / `fail` (both no-ops once the lease was lost; a retryable failure is rescheduled with exponential backoff 30 s → 1 h, otherwise or at the attempts cap the task stays `failed`), `wake`. The future worker (#94) claims the same way
  - Task kinds core executes: `hash` (`params.entry_id` + the file's size/mtime, empty hash — re-hash a file changed outside ByteBurrow, `Storage::rehash_entry`), `metadata` (per content hash — `metadata.rs` sniffs the MIME type from a bounded header read of an entry holding the hash whose file still matches its row's size/mtime (a file changed outside ByteBurrow keeps its old hash until its re-hash; with no matching entry the task fails transiently and retries) and, for images, runs EXIF extraction (`exif.rs`: GPS, capture date, camera info into `photo` and `meta.custom["exif"]`, upserted `ON CONFLICT` under the hash lock and only while an entry still references the hash, so a concurrent GC leaves nothing behind) and reverse geocoding (`src/geo.rs`)), `face_rematch` (params: optional embedding-model scope, `face.rs`)
  - `TaskRunner` claims due tasks (`BYTEBURROW__TASK_CONCURRENCY`, default 1, at a time), runs them and records the outcome; it waits on `queue::wake()` or polls every 5 s. Errors are classified by `is_transient` (DB errors and I/O errors other than not-found are retryable). `run_batch` / `run_until_idle` drive the same loop in tests
  - No ML classification and no thumbnail generation in core (removed in #88 together with the FFI plugin system, ADR 0006/0007): they return with the stateless processing worker (ADR 0010, phase 3)
  - Runs on a **dedicated OS thread** that owns its own multi-threaded Tokio runtime, with every worker thread set to `nice 10` so the OS scheduler always prefers the web server (main runtime) over background work
  - Only the inotify watcher and the web server are the two arms of the main runtime's `tokio::select!`; the task runner is **not** an arm of that select — it loops on its own thread and low-priority runtime. Nothing is lost on restart: an interrupted task's lease expires and it is claimed again

- **`src/inotify/`**: reconciler for changes made outside ByteBurrow on `notify = true` directories. `events.rs` (pure, unit-tested) pairs rename halves by tracker (inotify cookie) into one rename, falls back to remove / change after a 500 ms pair window, debounces write bursts (create, modify, close-write) into one change after 1.5 s of quiet, and delays the tracker-less `MOVE_SELF` of a watched subdirectory so the paired rename moves the rows first. `mod.rs` maps actions to `Storage::reconcile_rename` (rows keep ids — shares and flags survive, directory subtrees included), `reconcile_remove` and `scan`; ignored names and in-flight uploads are skipped. Echoes of ByteBurrow's own writes find the rows up to date

- **`src/migration/`**: Database schema migrations
  - SeaORM migration system
  - Migration files follow pattern: `m{timestamp}_{description}.rs`

- **`services/face-embed/`**: standalone face-embedding HTTP service (ONNX via tract), **excluded from the workspace** with its own `Cargo.lock`. Nothing in core calls it; the future processing worker will (ADR 0010)

- **`src/config/`**: Configuration management
  - Global singleton config loaded from environment variables (`Config::from_env()` returns an error instead of panicking; `Config::from_vars` builds one from explicit variables for tests)
  - Access via `Config::get()` throughout the application
  - Secrets are `secrecy::SecretString` (`database_url`, `reverse_geocode_api_key`) or `crypto::Keys` (`secret_key`); `Config` derives a redacting `Debug` and is not `Serialize`
- **`src/crypto.rs`**: Keys derived from `BYTEBURROW__SECRET_KEY` (ADR 0009) — HKDF-SHA256 expands the 32-byte master key into a token-HMAC subkey (`Keys::hash_token`) and a ChaCha20-Poly1305 subkey (`Keys::encrypt`/`decrypt`, stored as `v1:` + base64(nonce ‖ ciphertext)). `Keys` has a redacted `Debug`
- **`src/xml.rs`**: Shared `quick-xml` text helper. quick-xml reports entity/char references (`&amp;`, `&#233;`) as separate `GeneralRef` events, so every parser (DAV request bodies) accumulates text across `Text` + `GeneralRef` via `push_general_ref` and trims the whole value — never per fragment
- **`src/password_input.rs`**: CLI password input (hidden TTY prompt via `rpassword`, or one stdin line) — passwords are never CLI arguments

## Frontend Structure

- **Vue 3.5 + TypeScript 5.9** with Vite 8; Vitest 5 + jsdom for tests; ESLint 10 (flat config) + typescript-eslint. Node version pinned in `frontend/.nvmrc` (26); CI reads the same file
- **Routing**: Vue Router 5 for SPA navigation
- **Key libraries**:
  - `highlight.js`: syntax highlighting for code files
  - `marked`: Markdown parsing and rendering
  - `@lucide/vue` (1.x, successor of the deprecated `lucide-vue-next`): icon system — use the canonical 1.x icon names (`Trash`, `Pen`, `LoaderCircle`, …), not the legacy aliases
- **Components**: located in `frontend/src/components/`
  - Reusable UI components like FileExplorer, FileViewer, UserSelect
  - Management pages mirror each other (header + list + modal + confirm pattern): UserManagement, GroupManagement, TagManagement, StorageManagement, ShareManagement, FaceManagement (contacts + face review queue, `/faces` — the UI half of the #26 confirmation flow)
- **Generated API client** (`frontend/src/api/`): request/response types come from
  the server's OpenAPI spec, not hand-written duplicates — see below. `frontend/src/types`
  and `frontend/src/services` re-export / consume these generated types so the
  frontend can never silently drift from the backend contract.

## Application Flow

1. **Startup**: `src/bin/byteburrow.rs` initializes tracing, loads config, connects to database, runs pending migrations
2. **Concurrent execution**: the task runner is spawned on its own OS thread with a dedicated low-priority (`nice 10`) multi-threaded Tokio runtime (`src/job/mod.rs`); the main Tokio runtime then runs the inotify watcher and web server concurrently via `tokio::select!`
3. **Request handling**: Axum router → Auth extractor → Handler → Database/Filesystem → Response
4. **State management**: `AppState` contains DB connection, config, Jinja templates and the inotify reload signal
5. **Background work**: the write path and a few handlers enqueue durable tasks (`job::queue`); the task runner executes them

## OpenAPI / Swagger

All API endpoints are annotated with `#[utoipa::path(...)]` and grouped by tags. The central `ApiDoc` derive lives in `src/web/mod.rs`.

**Tag grouping:**

| Tag | Description | Module |
|-----|-------------|--------|
| `user` | User management (login, CRUD, password, own app passwords) | `src/web/user.rs`, `src/web/app_password.rs` |
| `group` | Group management (CRUD) | `src/web/group.rs` |
| `tag` | Tag management (CRUD) | `src/web/tag.rs` |
| `storage` | Storage CRUD (list, get, create, update, delete) | `src/web/storage.rs` |
| `file` | File content operations (show, download, update) | `src/web/storage.rs` |
| `entry` | Entry management (create, rename, remove, list directory) | `src/web/storage.rs` |
| `share` | Sharing operations (create, list, update, delete, share-based access) | `src/web/storage.rs` |
| `thumbnail` | Thumbnail serving (stored thumbnails only — none are generated in core since #88) and hash/processing trigger | `src/web/storage.rs` |
| `meta` | File meta lookup + service `health`/`version` | `src/web/storage.rs`, `src/web/mod.rs` |
| `photo` | Photo listing by date | `src/web/photo.rs` |

**When adding a new endpoint:**
1. Add `#[utoipa::path(..., tag = "...", ...)]` annotation to the handler
2. Register the handler in `ApiDoc`'s `paths(...)` in `src/web/mod.rs`
3. Register any new request/response schemas in `components(schemas(...))`
4. If introducing a new tag, add it to the `tags(...)` list
5. Make the handler `pub(crate)` so the macro can reference it
6. Run `make openapi-generate` to refresh `frontend/openapi.json` and the generated
   TypeScript types, then commit both — `make lint` runs `openapi-check`, which fails
   the build if the committed spec has drifted from the Rust code

**Swagger UI** is available at `/api/docs/`, OpenAPI JSON at `/api/docs/openapi.json`.

### Generated TypeScript client

The frontend does not hand-write API types. The spec is the single source of truth:

- `pub fn openapi_json()` in `src/web/mod.rs` serializes `ApiDoc::openapi()`; the
  `byteburrow_cli openapi` subcommand prints it (no DB / server needed).
- `make openapi-spec` dumps it to `frontend/openapi.json` (committed).
- `frontend/src/api/schema.d.ts` is generated from that file by `openapi-typescript`
  (`npm run generate`, also run automatically by `npm run build`).
- `frontend/src/api/index.ts` maps the raw schema to friendly aliases (`User`,
  `Storage`, `Shared`, request bodies, …) that the rest of the app imports.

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

`GET /api/ws` and `GET /api/storage/thumbnail/{hash}/{size}` both require
`Auth` — the thumbnail route additionally calls the same `require_hash_access`
gate as `GET /api/storage/meta/{hash}` (below). It serves a thumbnail only if
one exists under `BYTEBURROW__THUMBNAIL_STORAGE` (hash-sharded layout,
`storage::thumbnail::get_thumbnail_path`) and 404s otherwise; core no longer
generates thumbnails (#88), and the frontend shows a placeholder icon on 404.
The final design — a public, content-hash-addressed `/thumbnail/{hash}/{size}`
fed by the worker — is recorded in ADR 0010.

Admin-only routes additionally call `require_admin(&auth)` (which also
rejects app-password callers, ADR 0014).

Handlers that touch a specific storage or entry must additionally enforce
ownership to avoid IDOR — the `Auth` extractor only proves *who* the caller
is, not that they may act on the requested resource:
- `require_storage_access(&auth, &storage, &db)` — storage *metadata* only
  (`GET /api/storage`, `GET /api/storage/{id}`). Grants access to admins, the
  storage's default owner/group, and anyone holding a share on any entry in
  that storage. Does not gate content — never use it to authorize a handler
  that reads or mutates a specific path.
- `require_storage_path_access(&auth, &storage, path, &db)` /
  `require_storage_path_write_access(&auth, &storage, path, &db)` — the
  storage file/directory content endpoints (`list`/`show`/`raw`/`create`/
  `rename`/`remove`/`update`). Admins and the storage's default owner/group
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
- `require_hash_access(&auth, &hash, &db)` — content-addressed endpoints
  (`GET /api/storage/meta/{hash}`, `GET /api/storage/thumbnail/{hash}/{size}`).
  These aren't owned directly, so access is granted when the caller can reach
  at least one storage entry with that content hash via
  `require_storage_path_access`; admins always pass.

### Sharing
**Access scope:** a share grants access to the shared entry's **subtree only**
— the shared entry and everything below its path, never the rest of the
storage. This is the model enforced by the three authorization helpers above
(content via `require_storage_path_access`, direct browsing via
`get_share_context`, and metadata-only visibility via `require_storage_access`)
and is recorded in [ADR 0005](adr/0005-share-access-scope.md).

Public-link share tokens (`shared.token`) are hashed at rest with
`Auth::hash_token` (HMAC-SHA256 under the derived token key) rather than stored as plaintext
(issue #10) — the same scheme used for session tokens. Consequently the
plaintext is only ever known at the moment it's generated: `ShareResponse`
carries it in `token` right after creation or regeneration, but every
subsequent read (list/get) only exposes `has_public_link: bool`. Toggling
`public_link` back on for a share that already has one reuses the existing
hash (so previously distributed links keep working) rather than rotating it,
which means the plaintext can't be re-displayed for an existing link — only a
genuinely new link (via delete + recreate, or flipping `public_link` off then
on) yields a fresh plaintext to show the user.

Each share records its creator in an explicit `shared.owner_id` column (issue
#32), set to the authenticated user at creation. This is the authoritative
"who created this share" record: the "my shares" listing (`GET
/api/storage/share`) filters on `owner_id` rather than deriving ownership from
the backing entry, and `ShareResponse` surfaces it as `owner_id`. Share-*management*
authorization still goes through `require_entry_owner` (above), so the entry's
owner/group and admins retain control regardless of who created a given share.

### Database Access
- Use SeaORM entities from `crate::entity::{user, group, storage, entry, ...}`
- Database connection available via `State<Arc<AppState>>` in handlers
- Access as `state.db`

### Response Envelopes
The JSON surface follows a small set of shared shapes (see
[ADR 0004](adr/0004-api-response-conventions.md)); all live in `src/web/mod.rs`:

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

> **Naming:** content/entry routes use RPC-style verb segments
> (`/show/`, `/raw/`, `/create/`, `/rename/`, `/remove/`, `/hash/`) rather than
> REST nouns. This is intentional and load-bearing (shared with the Kodi
> directory index, WebDAV/CalDAV/CardDAV, and share links); a REST rename is
> deferred to the H1 generated-client cutover. See ADR 0004.

### File Operations
Use the `Storage` wrapper instead of direct filesystem access; **every mutation goes through its write methods** so the filesystem, the `entry` rows and the task queue stay consistent (ADR 0011):
```rust
let storage = Storage::find_by_id(&db, storage_id).await?;
let entries = storage.list_directory_fs(sub_path).await?;
let bytes = storage.read_file(sub_path).await?;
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
queue::enqueue_face_rematch(&db, Some((model_id, model_version))).await?; // None = all
queue::wake();
```
`POST /api/storage/{id}/hash/{path}?mode=` is the admin trigger: `auto` reconciles by size + mtime, `hash_only` re-hashes, `force` re-hashes and re-arms metadata extraction.

### Face recognition confirmation flow

Recognition is a three-state loop over `face_reference` rows, closed by the
`face` API (`src/web/face.rs`, issues #26/#27):

1. **Detection** (the processing worker, ADR 0010/0020 — no in-core producer
   since #88) stores every detected face's embedding as a row with `confirmed = false, pinned = false` — a
   *machine suggestion*. Suggestions are (re)computed by the matcher and
   mirrored into `meta.custom["face_embeddings"]` (the per-file contact array
   the UI reads; rebuilt by `job::sync_face_meta`).
2. **Human labeling** through the API: `PUT /api/face/refs/{id}/assignment`
   sets/replaces/clears a face's contact and **pins** it (`pinned = true`) so
   re-matching never overwrites a human decision. `POST /api/face/refs/{id}/confirm`
   additionally marks the row a **confirmed exemplar** — it joins the matching
   pool that `match_embedding` scores against. `DELETE .../confirm` withdraws
   exemplar status but keeps the pinned label.
3. **Backfill re-match** (`rematch_unconfirmed_faces`, issue #27): because
   the pool changed, suggestions are re-decided — but only the ones the change
   can affect: the confirm/unassign endpoints queue a `face_rematch` task
   scoped to the embedding model of the touched row (cross-model comparisons
   are refused anyway), and every pass skips `pinned` rows and faces whose
   model has no exemplars. Affected files' meta arrays are rewritten only when
   something actually changed. A full backfill is also available: queued by
   `POST /api/face/rematch` (202), synchronous in `byteburrow_cli face-rematch`.

Naming a person therefore retroactively tags their existing photos without
reclassifying anything — stored embeddings are re-scored, not re-extracted.
