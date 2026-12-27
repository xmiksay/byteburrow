# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project Overview

ByteBurrow is a modern personal cloud storage and file management system built with Rust (backend) and Vue 3 (frontend). It provides file management, user/group administration, WebDAV/CalDAV/CardDAV gateways onto its storages (authenticated with the account password or a named per-device app password — ADR 0014), and a file classification pipeline (host-native EXIF extraction in `src/job/exif.rs`, plus face detection/recognition, keyword extraction, and color classification plugins).

## Development Commands

All common commands are wrapped in the root `Makefile` — run `make help` for the full list. Highlights:

```bash
make run              # Build and run everything (plugins + frontend + server) in release mode
make dev              # Build plugins, run the server in debug mode (no frontend build)
make build            # Build everything for release
make build-plugins    # Build all plugins and symlink to target/plugins/
make frontend-dev     # Frontend dev server with hot reload
make lint             # cargo fmt --check + clippy -D warnings + openapi drift check + frontend typecheck
make test             # test-unit + test-integration
make verify           # lint + test — run before considering a change done
make openapi-generate # Refresh frontend/openapi.json + regenerate the TS API client types
make migrate-up       # Apply pending database migrations (also runs automatically on server startup)
```

The frontend API client (types) is **generated from the OpenAPI spec**, not hand-written — see the "Generated TypeScript client" section in [docs/architecture.md](docs/architecture.md). After changing an API type, run `make openapi-generate` and commit both `frontend/openapi.json` and `frontend/src/api/schema.d.ts`; `make lint` fails if the committed spec drifts from the Rust code.

Toolchain: Rust **1.101.0** pinned in `rust-toolchain.toml` (edition 2024, resolver 3; CI installs the same pin), Node **26** pinned in `frontend/.nvmrc`. Key backend crates: axum 0.8 (route captures are `{id}` / `{*path}`), SeaORM 2.0 (with `postgres-use-serial-pk` so the existing migrations keep emitting `serial`), utoipa 6. Frontend: Vue 3.5, Vite 8, vue-router 5, TypeScript 5.9 (typescript-eslint does not support 7.x yet).

Cross-compile for Turris Omnia (ARMv7, musl): `cross build --target armv7-unknown-linux-musleabihf --release`.

Frontend uses **nvm** — `make frontend-*` targets handle `nvm use` automatically; if running raw `npm` commands in `frontend/`, run `nvm use` first.

### Testing

- Tests run against the machine's **local Postgres** — never start Docker/Postgres containers for them. Set `TEST_DATABASE_URL` in `.env` (e.g. `postgres:///byteburrow_test?host=/run/postgresql`); `make test-unit` / `make test-integration` export it as `DATABASE_URL` via `scripts/test-db.sh` (CI sets `DATABASE_URL` directly).
- **`*_test` guard**, enforced twice: the script refuses to run unless the database name ends in `_test` (and refuses `dbname=` / percent-encoded query keys; self-checked by `make test-guard`), and the test setup itself (`src/test_db_guard.rs`, shared by `test_support` and `tests/common`) panics unless the database sqlx actually resolves from `DATABASE_URL` ends in `_test` — so even a bare `cargo test` never touches the dev database. Tests have no fallback URL — a missing `DATABASE_URL` panics with a pointer to `TEST_DATABASE_URL`.
- Every work cycle ends with cleanup: `cargo clean`, `rm -rf frontend/dist`, and no leftover logs or scratch files.

### Required Environment Variables

Config is read from the environment (a `.env` file in the project root is loaded automatically) with the `BYTEBURROW__` prefix — every variable below must be set as `BYTEBURROW__<NAME>` (e.g. `BYTEBURROW__DATABASE_URL=...`). See `.env.example`.
- `BYTEBURROW__DATABASE_URL` (required): PostgreSQL connection string
- `BYTEBURROW__SECRET_KEY` (required): master key — 32 random bytes, base64-encoded; generate with `openssl rand -base64 32`. Startup fails with a clear error if it is missing or not 32 bytes. HKDF-SHA256 derives two subkeys from it (`src/crypto.rs`): the HMAC-SHA256 key for hashing session/share tokens at rest and the ChaCha20-Poly1305 key encrypting Nextcloud app passwords in `storage.remote_password` (ADR 0009). Rotating it invalidates every session/share token and makes stored app passwords undecryptable — re-enter them
- `BYTEBURROW__SERVER_ADDR` (optional): Defaults to `0.0.0.0:3000`
- `BYTEBURROW__THUMBNAIL_STORAGE` (optional): Defaults to `/tmp/thumbnails`
- `BYTEBURROW__BASE_URL` (optional): Defaults to `http://localhost:3000`
- `BYTEBURROW__TOKEN_EXPIRATION_DAYS` (optional): Defaults to 30
- `BYTEBURROW__TOKEN_LENGTH` (optional): Defaults to 32
- `BYTEBURROW__PLUGIN_DIR` (optional): Defaults to `/etc/byteburrow/plugins` (`make` targets set this to `target/plugins`)
- `BYTEBURROW__IGNORE_PATTERNS` (optional): Comma-separated glob patterns to skip during indexing. Defaults to `.git,.cache,node_modules,.DS_Store,__pycache__,.Trash`
- `BYTEBURROW__CORS_ALLOWED_ORIGINS` (optional): Comma-separated list of origins allowed to make cross-origin requests. Defaults to empty (no cross-origin access) — same-origin requests (including the Vite dev proxy) are unaffected; only set this when the frontend is hosted on a different origin than the API
- `BYTEBURROW__TRUST_FORWARDED_HEADERS` (optional): Defaults to `false`. Only set to `true` when the server sits behind a reverse proxy that sets `X-Forwarded-For`/`X-Real-IP` itself — otherwise these are ignored and the real TCP peer address is used, since any client can spoof them
- `BYTEBURROW__FACE_MATCH_THRESHOLD` (optional): Defaults to `0.8`. Minimum cosine similarity for a face to be matched to a known contact — the single "is this a known person" threshold shared by the job pipeline and the CLI `face_match` tool (`src/face_match.rs`)
- `BYTEBURROW__FACE_MATCH_MARGIN` (optional): Defaults to `0.05`. Minimum gap between the best contact's similarity and the best *different* contact's; rejects ambiguous matches where two people are almost equally close. Set to `0` to disable the guard
- `BYTEBURROW__REVERSE_GEOCODE_URL` (optional): URL template for resolving photo locations from EXIF coordinates (`src/geo.rs`). `{lat}`, `{lng}`, `{key}` are substituted. Defaults to the Google Maps Geocoding API format; a self-hosted Nominatim (`.../reverse?lat={lat}&lon={lng}&format=json`) works too since both response shapes are parsed. Empty disables the feature
- `BYTEBURROW__REVERSE_GEOCODE_API_KEY` (optional): Key substituted into `{key}`. Google requires one; keyless templates ignore it. When the template contains `{key}` and this is empty, lookups are skipped
- `BYTEBURROW__REVERSE_GEOCODE_TIMEOUT` (optional): Defaults to `10` seconds per reverse-geocode request
- `BYTEBURROW__PLUGIN__<KEY>` (optional): Any variable with this prefix is collected into the plugin config map (`Config::plugin`, key = lowercased `<KEY>`) and passed into every classifier plugin's `init()`. Each plugin reads the keys it recognizes and ignores the rest; every key still falls back to a legacy `BYTEBURROW_<KEY>` process env var and then a built-in default. Recognized keys: `ollama_url` / `ollama_model` / `ollama_timeout` / `keyword_prompt` / `keyword_max_concurrent` (keyword-extractor), `face_max_dim` / `face_score_threshold` / `face_portrait_area_threshold` (face-detector), `face_embed_endpoint` / `face_embed_timeout` / `face_embed_backend` / `face_embed_model` (face-embedder). See `.env.example` for defaults, `docs/architecture.md` for details, and `docs/plugins-external-services.md` for the external-service plugin pattern

The frontend is **not** served from a runtime path: its build output (`frontend/dist`) is embedded into the server binary at compile time via `rust_embed`, so there is no `FRONTEND_DIST` variable — rebuild the binary to pick up frontend changes.

## Architecture

Axum HTTP layer (`src/web/`) → `Auth` extractor → handlers → `Storage` wrapper / SeaORM entities. A background job runner (`src/job/`) runs on its own OS thread with a dedicated low-priority (`nice 10`) multi-threaded Tokio runtime; it processes file classification through a multi-pass plugin pipeline (`src/plugin/` + `plugins/*` cdylib crates, loaded via `byteburrow-plugin-api`'s FFI contract). On the main runtime, only the inotify watcher and the web server are arms of the `tokio::select!`.

Storages are **not always local directories**: each `storage` row has a `backend` (`local` filesystem, or `nextcloud` over WebDAV — ADR 0008, **rejected**; removed in phase 2, after which storages are local FS and later S3 — ADR 0015). All content access goes through the `Storage` wrapper, which dispatches per backend; remote storages have no local path and no inotify (they are refreshed by the scan endpoint).

Full module map, request flow, OpenAPI tag grouping, and key patterns (auth, DB access, error responses, plugin system, background jobs): **[docs/architecture.md](docs/architecture.md)**.

## Binary Targets

- **`byteburrow`**: Main application server (runs both web server and job runner)
- **`byteburrow_migration`**: Database migration CLI tool (`up [--num N]` (default), `down [--num N]`, `status`, `fresh`, `refresh`, `reset`); connects with `BYTEBURROW__DATABASE_URL` directly
- **`byteburrow_cli`**: Administrative CLI (underscore, per the binary target in `src/bin/`). Subcommands:
  - `test-db` — check the database connection (never prints the URL)
  - `user add|list|delete|toggle` — user CRUD/enable-disable. `user add` never takes the password as an argument: hidden prompt (asked twice) on a TTY, otherwise one line from stdin
  - `fixtures` — reset schema and seed admin user + admin group
  - `openapi` — dump the OpenAPI spec JSON to stdout (source for `make openapi-generate`)
  - `face-list` — list all `face_reference` rows with model identity
  - `face-match <contact_id> [--threshold] [--margin]` — preview/assign which unconfirmed faces match a contact (shared host-side matcher)
  - `face-rematch [--threshold] [--margin]` — backfill re-match over all machine-suggested faces (CLI twin of `POST /api/face/rematch`)
  - `photo-geocode [--limit N]` — backfill `photo.place` for photos with EXIF coordinates via the reverse-geocoding provider

## Additional Notes

- The application uses `build.rs` to embed the current git commit hash into the binary (accessible via `env!("GIT_COMMIT")`)
- Frontend assets are embedded into the server binary at compile time via `rust_embed` (`#[folder = "frontend/dist"]` in `src/web/mod.rs`) and served by a fallback handler with SPA `index.html` routing — there is no runtime asset directory
- CORS is opt-in and driven by `BYTEBURROW__CORS_ALLOWED_ORIGINS` (`build_cors_layer` in `src/web/mod.rs`); it is empty by default, so cross-origin access is disabled unless explicitly configured
- Secrets (DB URL, `SECRET_KEY`, geocode API key, plugin config values, passwords in request DTOs, Nextcloud credentials) are `secrecy::SecretString` and exposed only at the point of use; `Config` and the `user`/`storage` entities have redacting `Debug` and no `Serialize`
- Request paths (REST storage/share routes, DAV incl. the `Destination` header) with a `.`/`..` segment or a control character are rejected with 400 at the router boundary (`src/web/safe_path.rs`, ADR 0005) — authz helpers never see them
- 500 responses carry only `"Internal server error"`; the detail is logged in the request span tagged with the `x-request-id` header every response carries (`src/web/request_id.rs`)
- Basic auth and login verify passwords via `src/auth/basic.rs` (ADR 0013): Argon2 in `spawn_blocking`, 5-min verified-credential cache, dummy hash for unknown users, failed attempts limited per IP and per username (429 + `Retry-After`)
- Structured logging via `tracing` with environment-based filtering (default: `byteburrow=debug,tower_http=debug,sea_orm=info,sqlx=warn`)

## Architecture Decision Records

Significant, hard-to-reverse engineering decisions (plugin FFI shape, module splits, test/CI strategy, etc.) are recorded in [`docs/adr/`](docs/adr/). Check there before re-litigating a decision; add a new ADR for the next one. ADRs go `Proposed` → `Validated` (code + tests that prove each invariant, named in a `Validated by:` line) → `Accepted`; the lens is good design for the Turris Omnia target *and* code that actually enforces it — see [`docs/adr/README.md`](docs/adr/README.md). The target architecture (access methods, storage backends, external worker) is ADR 0015; the phased plan — design → simplify → extend, no backward compatibility — is [`docs/roadmap.md`](docs/roadmap.md). Target hosts: core on the router; PostgreSQL with `pgvector` (ADR 0019) and the pull-based worker (ADR 0010) on the always-on home server.

## Maintaining This File

This CLAUDE.md and `docs/architecture.md` must be kept in sync with the codebase. After any design or architectural change (new modules, new API tags, changed patterns, new binary targets, etc.), update the relevant file before considering the task complete. Use `/arch check` to detect drift and `/arch update` to repair it.
