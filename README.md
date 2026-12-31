# ByteBurrow

A modern, high-performance personal cloud storage and file management system built with Rust and Vue 3.

## 🚀 Features

### 📂 File Management
- **Interactive File Explorer**: Browse storage locations with a clean, responsive interface and breadcrumb navigation.
- **Full Entry Lifecycle**: Create, rename, move, and delete files and directories directly from the browser.
- **Smart Discovery**: Sophisticated synchronization between the physical filesystem and the database state.
- **Downloads**: Secure file downloading with proper mimetype detection.

### 📝 Advanced File Viewer & Editor
- **Multi-mode Interface**: Seamlessly switch between **Preview** and **Edit** modes.
- **Markdown Excellence**: Full Markdown rendering support including syntax-highlighted code blocks.
- **Universal Syntax Highlighting**: High-performance highlighting for 35+ formats (Rust, JS, TS, Python, C++, Go, etc.) powered by `highlight.js`.
- **Responsive Editor**: A premium text editing experience with auto-detecting language support and fullscreen mode.
- **Saved Indicators**: Visual "dirty" state tracking for unsaved changes.

### 📱 Access from devices
- **WebDAV / CalDAV / CardDAV** gateway at `/dav/storage/{id}/`, with per-device app passwords.
- **Scan-to-FTP** for office printers and scanners: per-device *FTP drops* — upload-only credentials chrooted to one folder (no download, no overwrite), managed in the settings or with `byteburrow ftp`; plain FTP for the LAN only, off by default — setup, printer and firewall guide in [docs/ftp-scan.md](docs/ftp-scan.md) (ADR 0018; awaiting a printer test).
- **UPnP/DLNA media server** for TVs and players (VLC, Kodi): the folder tree of the storages an admin flags `dlna`, plus Photos (by year and month), Music (by artist, album and genre, from the audio tags) and Movies (by name and date); streamed with Range, no transcoding; read-only, no login, LAN only, off by default — setup, firewall and test checklist in [docs/dlna.md](docs/dlna.md) (ADR 0022; awaiting a TV test).
- **Nextcloud Android app** photo/video auto-upload: Login Flow v2 issues an app password per phone, the storages appear as folders, large videos upload in chunks streamed to disk — setup and test guide in [docs/nextcloud-app.md](docs/nextcloud-app.md) (ADR 0017; awaiting a phone test).

### 🛡️ Security & Administration
- **Robust Auth**: Secure authentication system using Bearer tokens and JWT-like functionality.
- **Role-Based Access**: Granular permissions with separate logic for Admin and regular users.
- **User & Group Management**: Comprehensive tools for managing users and organizational groups.
- **Storage Administration**: Define and manage multiple storage locations with specific owner/group defaults — local directories or S3 buckets on a self-hosted MinIO/Garage (connection checked on create, secret stored encrypted; see [docs/s3-storage.md](docs/s3-storage.md)).

### 🧠 Photo Metadata
New and changed photos are processed in the background:
- **EXIF extraction**: GPS, capture date, camera info — on the processing worker (`byteburrow-worker`), or in core while no worker is connected.
- **Reverse geocoding**: EXIF coordinates resolved into a place name.
- **Face recognition**: the worker detects and embeds faces (YuNet + SFace); core suggests known people (pgvector), groups unknown faces into clusters to name at once ("Who is this?") and re-matches after every confirmation.

Thumbnails (WebP, rendered by the worker, served publicly by content hash; a type icon until one exists) and faces come from the stateless processing worker; keyword and colour classification return as further ops of it ([ADR 0010](docs/adr/0010-stateless-processing-worker.md), [`worker/README.md`](worker/README.md)).

## 🛠️ Tech Stack

### Backend (Rust)
- **Axum**: High-performance web framework for the API and static serving.
- **SeaORM**: Asynchronous ORM for PostgreSQL with robust migrations.
- **Tokio**: Industry-standard asynchronous runtime.
- **Tower HTTP**: Middleware for CORS, tracing, and high-performance file serving.
- **Tracing**: Structured logging and instrumentation for observability.

### Frontend (Vue 3)
- **Vite**: Ultra-fast build tool and development server.
- **TypeScript**: Type-safe application logic.
- **Lucide Vue Next**: Consistent, beautiful icon system.
- **Highlight.js**: Client-side syntax highlighting.
- **Marked**: High-speed Markdown parsing and rendering.
- **Vanilla CSS**: Premium, custom-designed UI with glassmorphism and modern animations.

## 🛠️ Development

Common commands are wrapped in the root `Makefile` (`make help` for the full list). Prefer these over raw `cargo`/`npm` invocations:

| Target | Description |
|--------|-------------|
| `make build` | Release build (frontend + server) |
| `make run` | Build and run everything in release mode |
| `make dev` | Run the server in debug mode (no frontend build) |
| `make frontend-dev` | Frontend dev server with hot reload |
| `make check` | Fast workspace typecheck |
| `make fmt` / `make fmt-check` | Apply / verify rustfmt formatting |
| `make clippy` | Lint the whole workspace (`-D warnings`) |
| `make frontend-typecheck` | Type-check the frontend (`vue-tsc --noEmit`) |
| `make frontend-lint` | Lint the frontend (ESLint flat config, Vue 3 + TS) |
| `make file-size-check` | Fail on a source file over 400 lines (`src/`, `worker/src/`, `frontend/src/`; exemptions in `scripts/check-file-size.sh`) |
| `make no-tmp-check` | Fail on Rust code using the system temp dir (`temp_dir()`, `tempfile`; tests use `scratch_dir` under `target/`, `scripts/check-no-tmp.sh`) |
| `make lint` | `fmt-check` + `clippy` + `file-size-check` + `no-tmp-check` + `openapi-check` + `frontend-typecheck` + `frontend-lint` |
| `make test-unit` | Lib unit tests (`--lib`; DB-backed ones use `TEST_DATABASE_URL`) |
| `make test-integration` | Integration tests — the one `tests/integration` binary, run against `TEST_DATABASE_URL` (migrations run automatically) |
| `make test-backend` | Unit + integration tests in one cargo run, no frontend |
| `make test-list` | List every Rust test (unit + integration) without running it |
| `make test-frontend` | Frontend unit tests (Vitest); `frontend-test` is an alias |
| `make test` | Full gate: `test-guard` + `test-unit` + `test-integration` + `test-frontend` |
| `make verify` | Pre-"done" gate: `lint` + `test` |
| `make coverage` | HTML code coverage report (`cargo-llvm-cov`) into `coverage/` |
| `make install-hooks` | Wire up `.githooks/` (adds a `pre-push` hook that runs `test-unit`) |
| `make migrate-up` / `make migrate-down` | Apply / roll back database migrations |
| `make build-musl` / `make build-armv7` / `make build-aarch64` | Static x86_64 / ARMv7 (Turris Omnia) / aarch64 (ARM64 NAS) musl release binary via `cross` (docker), frontend embedded |
| `make cross-build TARGET=<triple>` | The same for any target, using an already built `frontend/dist` |
| `make worker-build` / `make worker-run` / `make worker-test` | Build (release) / run (debug) / unit-test the processing worker `byteburrow-worker` (`worker/`) |
| `make s3-test` | Unit + contract tests of the S3 client crate `byteburrow-s3` (`s3/`) |
| `make build-worker-musl` / `make cross-build-worker TARGET=<triple>` | Static worker binary via `cross` (x86_64 musl by default) |
| `make clean` | Remove build artifacts |

Every cargo test target (`test-unit`, `test-integration`, `test-backend`, `test-list`) takes an optional `T=<filter>` passed to `cargo test` as the test-name filter, e.g. `make test-integration T=dav`, `make test-unit T=rate_limit`, `make test-backend T=share_`.

The `frontend-*` and `test-frontend` targets handle the frontend's `nvm use` step.

### Testing & CI

- **Unit tests** sit next to the code they cover: an inline `mod tests`, or a sibling `x/tests.rs` (`#[cfg(test)] mod tests;` — see `src/auth/tests.rs`, `worker/src/exif/tests.rs`) when the file would otherwise pass the 400-line cap on production files (`make file-size-check`); a few (`src/test_support.rs`) use the test database.
- **Integration tests** are one test binary, `tests/integration/main.rs`, with a module per suite (e.g. `tests/integration/auth_integration.rs`) and the shared harness in `tests/integration/common/`; they exercise real DB round trips against a local Postgres test database. Set `TEST_DATABASE_URL` in `.env` (e.g. `postgres:///byteburrow_test?host=/run/postgresql`); `make test-unit` / `make test-integration` export it as `DATABASE_URL` via `scripts/test-db.sh`, which refuses any database whose name does not end in `_test`. CI sets `DATABASE_URL` directly. The test role needs `CREATEDB` (the baseline and worker round-trip tests create and drop `bb_scratch_*_test` scratch databases) and must be allowed to create the `vector` extension, which is not a trusted extension: a superuser role, or run `CREATE EXTENSION vector` once as a superuser in `template1` (scratch databases inherit it) and in `byteburrow_test`. CI's `POSTGRES_USER` is a superuser.
- **Scratch files** of tests never go to `/tmp` (RAM on the dev machine, #151): fixture directories come from `scratch_dir(prefix)` (`src/test_scratch.rs` — `test_support::scratch_dir` in unit tests, `common::scratch_dir` in the integration harness), a fresh directory under `<test binary dir>/test-scratch/<pid>/`; each test removes its own, and the next run sweeps the roots of finished processes. `make no-tmp-check` (part of `make lint`) fails on `temp_dir()`/`tempfile` anywhere else.
- **Frontend tests** use [Vitest](https://vitest.dev/) + `@vue/test-utils` and live next to the code they cover as `*.test.ts` (e.g. `frontend/src/utils/file.test.ts`, `frontend/src/composables/useAuth.test.ts`). Run them with `make test-frontend`. Frontend linting uses ESLint (flat config, Vue 3 + TS) via `make frontend-lint`.
- Run `make install-hooks` once per clone to enable a `pre-push` git hook (`.githooks/pre-push`) that runs `make test-unit` before every push.
- GitHub Actions: `.github/workflows/ci.yml` runs `fmt-check` + `clippy` + `openapi-check` + `file-size-check` + `no-tmp-check` + `test-unit`/`test-integration` and the frontend lint/typecheck/Vitest on every push to `main` and every PR; `.github/workflows/release.yml` builds the static musl binaries (core for x86_64, ARMv7 and aarch64, the worker for x86_64, via `cross`) on a `v*` tag — the tag must equal the Cargo version — and publishes them as a GitHub Release with `SHA256SUMS` (a manual run only builds them). Coverage is local: `make coverage`.

## 📦 Installation & Setup

### Prerequisites
- Rust 1.101.0, edition 2024 — pinned in `rust-toolchain.toml` (rustup installs it automatically; CI uses the same pin)
- PostgreSQL with the [`pgvector`](https://github.com/pgvector/pgvector) extension available (required, ADR 0019 — the baseline migration runs `CREATE EXTENSION IF NOT EXISTS vector`; CI uses `pgvector/pgvector:pg18`)
- Node.js 26 & npm (pinned in `frontend/.nvmrc`; `make frontend-*` targets run `nvm use` for you)

### Backend Configuration
1. Create a `.env` file in the root directory (copy from [`.env.example`](.env.example)). Config is read with the `BYTEBURROW__` prefix, so every variable is named `BYTEBURROW__<NAME>`:
```env
BYTEBURROW__DATABASE_URL=postgres://user:password@localhost/byteburrow
BYTEBURROW__SERVER_ADDR=127.0.0.1:3000
BYTEBURROW__SECRET_KEY=<output of: openssl rand -base64 32>
BYTEBURROW__THUMBNAIL_STORAGE=/path/to/thumbnails
BYTEBURROW__BASE_URL=http://localhost:3000
BYTEBURROW__TOKEN_EXPIRATION_DAYS=30
BYTEBURROW__TOKEN_LENGTH=32
BYTEBURROW__CORS_ALLOWED_ORIGINS=
BYTEBURROW__TRUST_FORWARDED_HEADERS=false
```

> The frontend is embedded into the server binary at compile time via `rust_embed`, so there is no `FRONTEND_DIST` / asset-directory variable — rebuild the binary to pick up frontend changes.

| Variable | Required | Default | Description |
|----------|----------|---------|-------------|
| `BYTEBURROW__DATABASE_URL` | Yes | — | PostgreSQL connection string |
| `BYTEBURROW__SERVER_ADDR` | No | `0.0.0.0:3000` | Address and port the server binds to |
| `BYTEBURROW__SECRET_KEY` | Yes | — | Master key, 32 random bytes base64 (`openssl rand -base64 32`). Keys token hashing and at-rest secret encryption (ADR 0009) |
| `BYTEBURROW__THUMBNAIL_STORAGE` | No | `/tmp/thumbnails` | Where core stores the WebP thumbnails the worker renders, served at `/thumbnail/{hash}/{size}` (ADR 0010); must persist as long as the database — nothing re-renders wiped files |
| `BYTEBURROW__BASE_URL` | No | `http://localhost:3000` | Public base URL of the application |
| `BYTEBURROW__TOKEN_EXPIRATION_DAYS` | No | `30` | How long auth tokens remain valid |
| `BYTEBURROW__TOKEN_LENGTH` | No | `32` | Length of generated auth tokens |
| `BYTEBURROW__IGNORE_PATTERNS` | No | `.git,.cache,node_modules,.DS_Store,__pycache__,.Trash` | Comma-separated glob patterns skipped during indexing |
| `BYTEBURROW__CORS_ALLOWED_ORIGINS` | No | (empty) | Comma-separated list of origins allowed to make cross-origin requests. Same-origin requests are unaffected |
| `BYTEBURROW__TRUST_FORWARDED_HEADERS` | No | `false` | Trust `X-Forwarded-For`/`X-Real-IP` for client-IP logging; only enable behind a reverse proxy that sets them itself |
| `BYTEBURROW__TASK_CONCURRENCY` | No | `1` | How many queued tasks the low-priority task runner runs at once |
| `BYTEBURROW__DB_MAX_CONNECTIONS` | No | `4` | Size cap of the one DB pool (ADR 0012); must exceed `TASK_CONCURRENCY` |
| `BYTEBURROW__WORKER_THREADS` | No | CPU count | Worker threads of the web runtime |
| `BYTEBURROW__FTP_ADDR` | No | (unset: FTP off) | Listen address of the scan-to-FTP server, e.g. `0.0.0.0:2121` — LAN only, never forward it ([docs/ftp-scan.md](docs/ftp-scan.md)) |
| `BYTEBURROW__FTP_PASSIVE_PORTS` | No | `50000-50009` | Passive data ports to open in the LAN firewall |
| `BYTEBURROW__FTP_PASSIVE_HOST` | No | (connection address) | Address announced in `PASV` replies (IPv4 or DNS name) |
| `BYTEBURROW__DLNA_ADDR` | No | (unset: DLNA off) | HTTP listen address of the UPnP/DLNA media server — the host's LAN address, e.g. `192.168.1.1:8200` (`0.0.0.0:8200` listens on every interface and logs a warning); also binds UDP 1900 (SSDP) — LAN only, never forward it ([docs/dlna.md](docs/dlna.md)) |
| `BYTEBURROW__DLNA_NAME` | No | `ByteBurrow` | The server name TVs show |
| `BYTEBURROW__DLNA_ANNOUNCE_IP` | No | (the interface routing to 239.255.255.250) | IPv4 address announced in SSDP `LOCATION` and used for multicast; must be a LAN address (on a router: its LAN address) |
| `BYTEBURROW__WORKER_GRACE_SECS` | No | `120` | Core leaves EXIF extraction and audio/video metadata to processing workers while one serving it was connected within this many seconds; `0` never waits, otherwise at least `60` |
2. Run migrations (the server also applies pending ones on startup):
```bash
cargo run -- migrate up
```
   The schema is one baseline migration (#93) with UUIDv7 ids; a database created by the earlier migrations cannot be upgraded — recreate it with `cargo run -- fixtures --yes` (drops every table, re-migrates, seeds `admin`).
3. Start the server:
```bash
cargo run            # same as: cargo run -- serve
```

`byteburrow` is the server binary; `byteburrow --help` lists the subcommands
(`serve`, `migrate`, `user`, `face`, `photo`, `worker`, `ftp`, `storage`,
`db`, `openapi`, `fixtures`). Commands that drop data (`fixtures`, `migrate
down|fresh|refresh|reset`), `worker revoke` and `ftp revoke` need `--yes`, or
a typed `yes` when run on a terminal.

### Processing worker (optional)
`byteburrow-worker` (`worker/`) runs on another machine (or the same one),
connects to core over a WebSocket and does the content analysis — EXIF,
thumbnails and faces today, colours and keywords next (it downloads its face
models on first start). Create its token as an admin
(`byteburrow worker add <name>`, printed once), then run it with
`BYTEBURROW_WORKER__CORE_URL=https://core.example` and
`BYTEBURROW_WORKER__TOKEN=bbwrk_…` — see [`worker/README.md`](worker/README.md).
Without a worker, core extracts EXIF itself; thumbnails and faces wait for a
worker (the clients show type icons meanwhile).

### Frontend Setup
1. Navigate to the `frontend` directory:
```bash
cd frontend
npm install
```
2. Build for production or start dev server:
```bash
npm run build # For production
npm run dev   # For development
```

### Cross-Compilation (Turris Omnia)
To compile the project for Turris Omnia (ARMv7, musl):
1. Ensure `cross` is installed: `cargo install cross`
2. Run the compilation command:
```bash
cross build --target armv7-unknown-linux-musleabihf --release
```
The binary will be available at `target/armv7-unknown-linux-musleabihf/release/byteburrow`.

## 📖 API Documentation

ByteBurrow provides auto-generated OpenAPI documentation via **Swagger UI**.

- **Swagger UI**: Available at `/swagger-ui` when the server is running
- **OpenAPI JSON**: Available at `/api-doc/openapi.json`

All endpoints are grouped by resource tags:

| Tag | Description |
|-----|-------------|
| `user` | User management (login, CRUD, password change, per-device app passwords) |
| `group` | Group management (CRUD) |
| `tag` | Tag management (CRUD) |
| `storage` | Storage CRUD (local or S3) |
| `file` | File content operations (view, download, update) |
| `entry` | Entry management (create, rename, remove, list directory) |
| `share` | Sharing (create, list, update, delete, share-based file access) |
| `thumbnail` | Hash calculation and processing triggers (thumbnails are public at `/thumbnail/{hash}/{size}`) |
| `photo` | Photo listing by date |
| `worker` | Processing-worker credentials (admin: create, list, revoke) |

## 🏗️ Architecture

The system is designed with a clear separation of concerns:
- **`src/web/`**: Axum routers and handlers for users, groups, and storage.
- **`src/storage/`**: Core storage logic — the single write path and read API over local directories and S3 buckets (`src/storage/s3/`).
- **`src/entity/`**: Database models and shared types.
- **`src/job/`**: durable task queue and core's background runner — hashing, reverse geocoding, face re-match and clustering, and EXIF extraction while no worker is connected.
- **`src/face/`**: faces on pgvector — storing worker results, SQL matching, re-match, unknown-face clustering (ADR 0020).
- **`s3/`**: the S3 client crate (`byteburrow-s3`: SigV4, S3 XML, the `S3Client` trait with an HTTP client on hyper + rustls and an in-memory one, one contract suite against both); core's S3 storages use it (#131).
- **`worker/`**: the processing worker crate (`byteburrow-worker`: EXIF, thumbnails, faces with YuNet + SFace on tract); its `api` feature (worker contract + EXIF extraction) is shared with core.
- **`frontend/src/components/`**: Vue components (FileExplorer, FileViewer, UserSelect, etc.), with the pieces of larger views in `explorer/`, `viewer/`, `share/`, `photos/` and `layout/`; logic shared between views lives in `frontend/src/composables/`.

Full module map, request flow, and key patterns: [`docs/architecture.md`](docs/architecture.md). Engineering rules and dev commands: [`CLAUDE.md`](CLAUDE.md). Architecture decisions: [`docs/adr/`](docs/adr/).

---
*Created with ❤️ by Martin Miksanik*
