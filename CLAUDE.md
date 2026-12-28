# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project Overview

ByteBurrow is a modern personal cloud storage and file management system built with Rust (backend) and Vue 3 (frontend). It provides file management, user/group administration, WebDAV/CalDAV/CardDAV gateways onto its storages (authenticated with the account password or a named per-device app password — ADR 0014), a photo library fed by EXIF extraction (`worker/src/exif.rs`, run by the processing worker or — while none is connected — by core) and reverse geocoding, and face contacts/labeling over stored face data. ML classification (faces, keywords, colours) and thumbnail generation are not in core: they return as ops of the stateless processing worker `byteburrow-worker` (`worker/`, ADR 0010, phase 3: #119–#121).

## Development Commands

All common commands are wrapped in the root `Makefile` — run `make help` for the full list. Highlights:

```bash
make run              # Build and run everything (frontend + server) in release mode
make dev              # Run the server in debug mode (no frontend build)
make build            # Build everything for release
make frontend-dev     # Frontend dev server with hot reload
make lint             # cargo fmt --check + clippy -D warnings + 400-line file cap + openapi drift check + frontend typecheck/lint
make test             # full gate: test-guard + test-unit + test-integration + test-frontend
make test-backend     # unit + integration only (also test-unit, test-integration, test-frontend)
make test-list        # list every Rust test without running it
make test-integration T=dav   # T=<filter> narrows any cargo test target by test name
make verify           # lint + test — run before considering a change done
make openapi-generate # Refresh frontend/openapi.json + regenerate the TS API client types
make migrate-up       # Apply pending database migrations (also runs automatically on server startup)
```

The frontend API client (types) is **generated from the OpenAPI spec**, not hand-written — see the "Generated TypeScript client" section in [docs/architecture.md](docs/architecture.md). After changing an API type, run `make openapi-generate` and commit both `frontend/openapi.json` and `frontend/src/api/schema.d.ts`; `make lint` fails if the committed spec drifts from the Rust code.

**400-line file cap** (#91): `make lint` runs `scripts/check-file-size.sh`, which fails on any file over 400 lines in `src/` or `frontend/src/`. Exempt by rule: generated `frontend/src/api/schema.d.ts`, `src/migration/`, unit-test files (`tests.rs`, `*_tests.rs`, `*.spec.ts`, `*.test.ts`) and `tests/`. Inline `#[cfg(test)] mod tests { … }` counts — move it to a sibling `x/tests.rs` (`#[cfg(test)] mod tests;`). Split an oversized file by responsibility; an allowlist entry in the script needs a one-line reason and should stay rare.

Toolchain: Rust **1.101.0** pinned in `rust-toolchain.toml` (edition 2024, resolver 3; CI installs the same pin), Node **26** pinned in `frontend/.nvmrc`. Key backend crates: axum 0.8 (route captures are `{id}` / `{*path}`), SeaORM 2.0, utoipa 6 (`uuid` feature). Frontend: Vue 3.5, Vite 8, vue-router 5, TypeScript 5.9 (typescript-eslint does not support 7.x yet).

Static release binaries (#92/#105): `make build-musl` (x86_64-unknown-linux-musl) and `make build-armv7` (armv7-unknown-linux-musleabihf, Turris Omnia) build the frontend and run `cross` (docker; `Cross.toml` passes `CARGO_BUILD_JOBS` and `GIT_COMMIT` into the container — `build.rs` falls back to `GIT_COMMIT`/`unknown` without git). Release profile: fat LTO, one codegen unit, stripped, unwinding panics. `.github/workflows/release.yml` builds both on a `v*` tag (must equal the Cargo version) and publishes tarballs + `SHA256SUMS` as a GitHub Release; `workflow_dispatch` only builds. CI is GitHub Actions only. Installing on the Omnia, the low-memory Postgres profile and RSS numbers: [docs/deployment-omnia.md](docs/deployment-omnia.md) (`scripts/measure-rss.sh`).

Frontend uses **nvm** — `make frontend-*` targets handle `nvm use` automatically; if running raw `npm` commands in `frontend/`, run `nvm use` first.

### Testing

- Tests run against the machine's **local Postgres** (with **`pgvector`** installed — ADR 0019; CI uses `pgvector/pgvector:pg18`) — never start Docker/Postgres containers for them. Set `TEST_DATABASE_URL` in `.env` (e.g. `postgres:///byteburrow_test?host=/run/postgresql`); `make test-unit` / `make test-integration` export it as `DATABASE_URL` via `scripts/test-db.sh` (CI sets `DATABASE_URL` directly). The test role needs `CREATEDB` (the baseline and worker WS suites create and drop `bb_scratch_*_test` scratch databases, `common::scratch`) and must be allowed to create the `vector` extension, which is not a trusted extension: a superuser role, or run `CREATE EXTENSION vector` once as a superuser in `template1` (scratch databases inherit it) and in `byteburrow_test`. CI's `POSTGRES_USER` is a superuser.
- **`*_test` guard**, enforced twice: the script refuses to run unless the database name ends in `_test` (and refuses `dbname=` / percent-encoded query keys; self-checked by `make test-guard`), and the test setup itself (`src/test_db_guard.rs`, shared by `test_support` and `tests/integration/common`) panics unless the database sqlx actually resolves from `DATABASE_URL` ends in `_test` — so even a bare `cargo test` never touches the dev database. Tests have no fallback URL — a missing `DATABASE_URL` panics with a pointer to `TEST_DATABASE_URL`.
- Every work cycle ends with cleanup: `cargo clean`, `rm -rf frontend/dist`, and no leftover logs or scratch files.

### Required Environment Variables

Config is read from the environment (a `.env` file in the project root is loaded automatically) with the `BYTEBURROW__` prefix — every variable below must be set as `BYTEBURROW__<NAME>` (e.g. `BYTEBURROW__DATABASE_URL=...`). See `.env.example`.
- `BYTEBURROW__DATABASE_URL` (required): PostgreSQL connection string; the database must have the `pgvector` extension available (the baseline migration runs `CREATE EXTENSION IF NOT EXISTS vector`, ADR 0019)
- `BYTEBURROW__SECRET_KEY` (required): master key — 32 random bytes, base64-encoded; generate with `openssl rand -base64 32`. Startup fails with a clear error if it is missing or not 32 bytes. HKDF-SHA256 derives two subkeys from it (`src/crypto.rs`): the HMAC-SHA256 key for hashing session tokens and app passwords at rest (share tokens are share identifiers, stored plain — ADR 0016) and the ChaCha20-Poly1305 key for encrypting secrets stored in the DB (no column uses it yet; kept for the planned S3 backend credentials — ADR 0009). Rotating it invalidates every session token and app password
- `BYTEBURROW__SERVER_ADDR` (optional): Defaults to `0.0.0.0:3000`
- `BYTEBURROW__THUMBNAIL_STORAGE` (optional): Defaults to `/tmp/thumbnails`. Directory thumbnails are served from (hash-sharded, `src/storage/thumbnail.rs`); core does not generate them — the worker will (ADR 0010)
- `BYTEBURROW__BASE_URL` (optional): Defaults to `http://localhost:3000`
- `BYTEBURROW__TOKEN_EXPIRATION_DAYS` (optional): Defaults to 30
- `BYTEBURROW__TOKEN_LENGTH` (optional): Defaults to 32
- `BYTEBURROW__IGNORE_PATTERNS` (optional): Comma-separated glob patterns to skip during indexing. Defaults to `.git,.cache,node_modules,.DS_Store,__pycache__,.Trash`
- `BYTEBURROW__CORS_ALLOWED_ORIGINS` (optional): Comma-separated list of origins allowed to make cross-origin requests. Defaults to empty (no cross-origin access) — same-origin requests (including the Vite dev proxy) are unaffected; only set this when the frontend is hosted on a different origin than the API
- `BYTEBURROW__TRUST_FORWARDED_HEADERS` (optional): Defaults to `false`. Only set to `true` when the server sits behind a reverse proxy that sets `X-Forwarded-For`/`X-Real-IP` itself — otherwise these are ignored and the real TCP peer address is used, since any client can spoof them
- `BYTEBURROW__FACE_MATCH_THRESHOLD` (optional): Defaults to `0.8`. Minimum cosine similarity for a face to be matched to a known contact — the single "is this a known person" threshold shared by the job pipeline and the CLI `face_match` tool (`src/face_match.rs`)
- `BYTEBURROW__FACE_MATCH_MARGIN` (optional): Defaults to `0.05`. Minimum gap between the best contact's similarity and the best *different* contact's; rejects ambiguous matches where two people are almost equally close. Set to `0` to disable the guard
- `BYTEBURROW__REVERSE_GEOCODE_URL` (optional): URL template for resolving photo locations from EXIF coordinates (`src/geo.rs`). `{lat}`, `{lng}`, `{key}` are substituted. Defaults to the Google Maps Geocoding API format; a self-hosted Nominatim (`.../reverse?lat={lat}&lon={lng}&format=json`) works too since both response shapes are parsed. Empty disables the feature
- `BYTEBURROW__REVERSE_GEOCODE_API_KEY` (optional): Key substituted into `{key}`. Google requires one; keyless templates ignore it. When the template contains `{key}` and this is empty, lookups are skipped
- `BYTEBURROW__REVERSE_GEOCODE_TIMEOUT` (optional): Defaults to `10` seconds per reverse-geocode request
- `BYTEBURROW__TASK_CONCURRENCY` (optional): Defaults to `1`. How many queued tasks (re-hashing, metadata extraction, geocoding, face re-match) core runs at once (concurrently on the runner's single thread)
- `BYTEBURROW__WORKER_GRACE_SECS` (optional): Defaults to `120`. Core's runner leaves `metadata` (EXIF) to the processing workers while one announcing it (`worker.ops`) was connected within this many seconds (`worker.last_seen_at`), and runs it itself otherwise; `0` never defers, any other value must be at least `60` (twice the worker keepalive) (ADR 0010 amendment)

The processing worker reads its own `BYTEBURROW_WORKER__*` variables (`CORE_URL`, `TOKEN` — a `SecretString`, `CAPACITY`, `RECONNECT_MIN_SECS`/`RECONNECT_MAX_SECS`) — see [worker/README.md](worker/README.md).
- `BYTEBURROW__DB_MAX_CONNECTIONS` (optional): Defaults to `4` (ADR 0012). The process's connection budget, split into two pools (`crate::connect`; idle connections close after 5 min): the task runner's own pool of `TASK_CONCURRENCY + 1`, opened on the runner's runtime, and the web runtime's pool with the rest — startup fails unless the web pool keeps at least 2. Admin CLI commands use a pool of 2, the test harnesses 10
- `BYTEBURROW__WORKER_THREADS` (optional): Worker threads of the web runtime; defaults to the number of CPUs. Must be at least 1
- `BYTEBURROW__MAX_UPLOAD_BYTES` (optional): Defaults to `4294967296` (4 GiB). Largest file body an upload (REST update, share update, WebDAV PUT) may stream; a larger one is refused with 413 and its temp file removed

The frontend is **not** served from a runtime path: its build output (`frontend/dist`) is embedded into the server binary at compile time via `rust_embed`, so there is no `FRONTEND_DIST` variable — rebuild the binary to pick up frontend changes.

## Architecture

Axum HTTP layer (`src/web/`) → `Auth` / `Scope` extractor → handlers → `Storage` wrapper / SeaORM entities. Storage API (ADR 0016): JSON routes take the path as `?path=` (`/api/storage/{id}/entries`, `…/entries/tags`, `…/shares`, `…/hash`); the path stays in the URL only for raw bytes (`GET`/`PUT /api/storage/{id}/raw/{*path}`, `?download=1` → attachment), the browsable index (`/api/storage/{id}/index/…`: app password or session cookie, GET-only), public links (`/s/{token}/…`: plain HTML index or file bytes, plain-text errors, rate-limited; the token identifies the share — a capability link, not a secret — and may appear in logs) and DAV. Shares are an auth scope (`src/web/scope.rs`): one handler per operation serves owners, recipients (who find their shares in `/api/shares/with-me` and use the storage routes) and token holders (`/api/share/…` with `X-Share-Token`, share-relative paths only). Every content read goes through the backend-independent read API (`Storage::stat` + `read_range`, `src/storage/read.rs`) and one response builder (`src/web/content.rs`: Range, ETag, Content-Disposition, `Cache-Control: private, no-cache`) — no handler touches a local path. Every storage mutation — REST (incl. token holders), WebDAV/CalDAV/CardDAV, inotify, scan — goes through the `Storage` write methods (`src/storage/write.rs`, `copy.rs`: `put`, `mkdir`, `rename`, `copy`, `remove`), which change the filesystem **and** the `entry` rows in one DB transaction (unique `(storage_id, path)`, `INSERT … ON CONFLICT`), garbage-collect unreferenced content and enqueue work; uploads stream to a temp file and are hashed while writing; handlers never write `entry` (ADR 0011). Work goes to the durable `task` queue (`src/job/queue.rs`: leases, `SKIP LOCKED`, backoff, attempts cap, completion per `(hash, kind, params key)` — ADR 0010). The task runner (`src/job/`) runs on its own OS thread with a dedicated low-priority (`nice 10`) **current-thread** Tokio runtime (tasks run concurrently on it; the web runtime is multi-thread, `WORKER_THREADS`, built in `cli::main`) and its **own DB pool** opened on that runtime (sqlx connections are bound to the runtime that opened them, so web queries never wait on the runner's thread); `serve` exits non-zero when the runner thread dies (an arm of its `select!`). It re-hashes files changed outside ByteBurrow, reverse-geocodes photo coordinates (`geocode` tasks), runs the face re-match backfill, and extracts EXIF (`metadata`) only while no processing worker serving it was seen within `WORKER_GRACE_SECS`. Processing workers (`worker/`, binary `byteburrow-worker`, no dependency on core; core uses only its light `api` feature — the contract DTOs and the shared EXIF extraction) connect to `GET /api/worker/ws` with a worker token (`bbwrk_…`, `worker` table, keyed hash; valid only on `/api/worker/…`, which accepts nothing else): core pushes leased tasks (`task.worker_id`) up to the declared capacity, heartbeats and failures travel as versioned JSON messages, and the data goes over separate HTTP requests valid only for the worker's own leases (`GET /api/worker/tasks/{id}/content` with Range, `POST …/result` stored and completed in one transaction fenced on the worker still holding the task); a disconnect or revoke releases the worker's leases at once (`src/web/worker/`, ADR 0010 amendment). Admins manage worker tokens at `/api/admin/workers` and with `byteburrow worker`. The FFI plugin system was removed in #88; `services/face-embed/` is a standalone (workspace-excluded) face-embedding service the worker will absorb (#120). On the main runtime, only the inotify watcher and the web server run (with the runner's exit signal, the arms of `serve`'s `tokio::select!`).

Storages are **local filesystem directories** (the Nextcloud backend of ADR 0008 was rejected and removed in #87; an S3 backend may follow — ADR 0015). All content access goes through the `Storage` wrapper. Changes made outside ByteBurrow are reconciled (`src/storage/reconcile.rs`) by inotify on `notify` directories — paired rename events move rows with their ids so shares survive — and by the scan endpoint (`POST /api/storage/{id}/scan`), which skips unchanged files by size + mtime.

Schema (#93): **one baseline migration**, `src/migration/m20261228_000001_baseline.rs` (SeaORM schema builder, one helper module per area), replaced the earlier incremental ones; there is no upgrade path from them, so an existing database is recreated (`byteburrow fixtures --yes`, or `migrate fresh --yes`). Schema changes from here on are new append-only migrations. Every surrogate key is a **UUIDv7 generated in Rust** (`entity::new_id`, set by each entity's `ActiveModelBehavior::before_save` on insert; `Entity::insert`/`insert_many`/raw SQL such as the entry and task upserts set it themselves) — no DB default, so a forgotten id fails the insert; UUIDv7 is time-ordered, so `ORDER BY id` is creation-time order (millisecond precision, monotonic per process — deterministic, not strict commit order). A database still carrying the old migration history is refused with a "pre-#93 schema" error by `serve`/`migrate` (`migration::ensure_not_pre_baseline`). FKs are `uuid`, id arrays (`shared.user_ids`/`group_ids`, `meta.tags`) `uuid[]`; hash-keyed tables keep their hash. Every id in the REST API, OpenAPI (`format: uuid`), DAV paths and the CLI is a UUID string. Timestamps are `timestamptz` (entities use `DateTimeUtc`); names follow `pk_/fk_/uq_/idx_/ck_<table>_…` and every FK column leads an index (`tests/integration/schema_baseline_integration.rs`). Name uniqueness (users, groups, storages, tags) is enforced by the handlers, not the schema.

Full module map, request flow, OpenAPI tag grouping, and key patterns (auth, DB access, error responses, background jobs): **[docs/architecture.md](docs/architecture.md)**.

## Binary Targets

Two binaries. **`byteburrow`** (`src/main.rs` → `byteburrow::cli`, command logic in `src/cli/`; #108) is the server and admin CLI; **`byteburrow-worker`** (`worker/src/main.rs`, workspace member `worker/`, `make worker-build|worker-run|worker-test`, release tarball for x86_64 musl only) is the processing worker. `byteburrow` subcommands:
- `serve` (also the default with no subcommand) — runs pending migrations, then the web server, the inotify reconciler and the task runner
- `migrate [up [--num N]]` (default `up`), `migrate status`, `migrate down [--num N]`, `migrate fresh|refresh|reset` — database migrations
- `user add|list|delete|toggle` — user CRUD/enable-disable. `user add` never takes the password as an argument: hidden prompt (asked twice) on a TTY, otherwise one line from stdin
- `face list`, `face match <contact_id> [--threshold] [--margin]` (preview/assign which unconfirmed faces match a contact, shared host-side matcher), `face rematch [--threshold] [--margin]` (backfill re-match over all machine-suggested faces, CLI twin of `POST /api/face/rematch`)
- `photo geocode [--limit N]` — backfill `photo.place` for photos with EXIF coordinates via the reverse-geocoding provider
- `worker add <name>` (prints the `bbwrk_` token once), `worker list`, `worker revoke <name|id>` — processing-worker credentials (CLI twin of `/api/admin/workers`)
- `db check` — check the database connection (never prints the URL)
- `openapi` — dump the OpenAPI spec JSON to stdout (source for `make openapi-generate`)
- `fixtures` — drop every table, reapply migrations and seed admin user + admin group

Destructive commands — `fixtures`, `migrate down|fresh|refresh|reset` (all drop tables or columns) and `worker revoke` — need `--yes`; without it they ask for a typed `yes` on a TTY and refuse (exit 1) otherwise. Config per command: `openapi` reads none, `migrate`/`db`/`user`/`fixtures` only `BYTEBURROW__DATABASE_URL`, `serve`/`face`/`photo`/`worker` the full config (incl. `SECRET_KEY`).

Tests: the lib unit tests (core and the worker crate) and **one** integration binary, `tests/integration/main.rs` (one module per suite, shared harness in `tests/integration/common/` — one runtime, one `Config`, one migrated DB, so suites must use unique fixture names and never reset global state; suites that would race the shared queue — a connected worker claims every due `metadata` task — or need an empty schema use a dropped-after `bb_scratch_*_test` database, `common::scratch`). The binary target has `test = false` and the lib `doctest = false`.

## Additional Notes

- The application uses `build.rs` to embed the current git commit hash into the binary (accessible via `env!("GIT_COMMIT")`)
- Frontend assets are embedded into the server binary at compile time via `rust_embed` (`#[folder = "frontend/dist"]` in `src/web/frontend.rs`) and served by a fallback handler with SPA `index.html` routing — there is no runtime asset directory
- CORS is opt-in and driven by `BYTEBURROW__CORS_ALLOWED_ORIGINS` (`build_cors_layer` in `src/web/security.rs`); it is empty by default, so cross-origin access is disabled unless explicitly configured
- Secrets (DB URL, `SECRET_KEY`, geocode API key, passwords in request DTOs) are `secrecy::SecretString` and exposed only at the point of use; `Config` and the `user` entity have redacting `Debug` and no `Serialize`
- Request paths (REST storage/share routes incl. the `?path=` query, `/s/` links, DAV incl. the `Destination` header) with a `.`/`..` segment or a control character are rejected with 400 at the router boundary (`src/web/safe_path.rs`, ADR 0005); body-borne paths are validated by `Scope` before authorization — authz helpers never see them
- The frontend's JSON calls go through `openapi-fetch` over the generated schema (`frontend/src/utils/api.ts`); URLs with a file path in them come only from `frontend/src/utils/url.ts` (per-segment `encodeURIComponent`). `frontend/public/base.css` is the base stylesheet (light + dark) shared by the SPA and the server-rendered index pages (`/base.css`)
- Unknown `/api/…` routes are a JSON 404, never the SPA's `index.html`
- Content addressed by hash (photos, faces, `meta`, thumbnails) is scoped by `web::access::ContentAccess` (#109, ADR 0005 amendment): a share recipient sees only what lies under their unexpired share roots (faces labeled only on a writable share); share tokens reach files only, never photos, faces or contacts
- 500 responses carry only `"Internal server error"`; the detail is logged in the request span tagged with the `x-request-id` header every response carries (`src/web/request_id.rs`)
- Basic auth and login verify passwords via `src/auth/basic.rs` (ADR 0013): Argon2 in `spawn_blocking`, 5-min verified-credential cache, dummy hash for unknown users, failed attempts limited per IP and per username (429 + `Retry-After`)
- Structured logging via `tracing` with environment-based filtering (default: `byteburrow=debug,tower_http=debug,sea_orm=info,sqlx=warn`)

## Architecture Decision Records

Significant, hard-to-reverse engineering decisions (processing-worker shape, module splits, test/CI strategy, etc.) are recorded in [`docs/adr/`](docs/adr/). Check there before re-litigating a decision; add a new ADR for the next one. ADRs go `Proposed` → `Validated` (code + tests that prove each invariant, named in a `Validated by:` line) → `Accepted`; the lens is good design for the Turris Omnia target *and* code that actually enforces it — see [`docs/adr/README.md`](docs/adr/README.md). The target architecture (access methods, storage backends, external worker) is ADR 0015; the phased plan — design → simplify → extend, no backward compatibility — is [`docs/roadmap.md`](docs/roadmap.md). The worker connects to core (WebSocket control, HTTP data — ADR 0010 amendment); the database must have `pgvector` and may run on another host (ADR 0019).

## Maintaining This File

This CLAUDE.md and `docs/architecture.md` must be kept in sync with the codebase. After any design or architectural change (new modules, new API tags, changed patterns, new binary targets, etc.), update the relevant file before considering the task complete. Use `/arch check` to detect drift and `/arch update` to repair it.
