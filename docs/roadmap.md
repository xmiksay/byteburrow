# Roadmap

Strategy: **design first, then simplify the current code to that design, and
only then extend.** There are no deployments, so no backward compatibility or
data migration is kept. Target shape: [ADR 0015](adr/0015-target-architecture.md).
Every step is its own branch and PR against `master`, with `make lint` and
`make test` green; an ADR moves to `Validated` only when the step that
implements it lands with the tests it names.

## Done

- Secrets: master key, keyed token hashing, at-rest encryption (ADR 0009).
- Security fixes: path safety, DAV MOVE/COPY authz, generic 500 + request id (ADR 0005).
- Basic-auth hardening (ADR 0013) and app passwords (ADR 0014).
- ADR consolidation; toolchain pin and dependency upgrade (Rust 1.101, edition 2024, axum 0.8, SeaORM 2).

## Phase 1 — design (docs only)

- ADR 0008 rejected; ADRs 0015–0018 proposed; 0010/0011 aligned with 0015.
- This roadmap; GitHub issues for phase 2 and 3 items.

## Phase 2 — simplify (no new features)

1. **Remove the Nextcloud storage backend** and the per-backend dispatch;
   `Storage` is local-only (`storage.backend`/`remote_*` columns, `ureq`,
   `src/storage/nextcloud.rs`, its tests). ADR 0008.
2. **Remove FFI plugins and ML from core**: `src/plugin`, `plugins/*`,
   `byteburrow-plugin-api`, `libloading`, `BYTEBURROW__PLUGIN__*`, in-core
   classification. EXIF and geocoding stay. Thumbnails/classification return
   with the worker (phase 3). ADR 0010 decision 5.
3. **Single transactional write path + durable task queue** (ADR 0011,
   ADR 0010 decisions 1–2): unique `(storage_id, path)`, `Storage` write
   methods own `entry` rows, hash while writing, `task(hash, kind)`.
4. **Storage API + shares as an auth scope** (ADR 0016), including the
   download-button, unencoded-URL, public-link and token-in-logs bugs.
5. **Module split**: files over 400 lines (`web/storage.rs`, `web/mod.rs`, …).
6. **Omnia slimming**: one Tokio runtime, small DB pool (ADR 0012), release
   profile, static musl build checked in CI.
7. **Squash migrations** into one baseline (fresh deployment).

## Phase 3 — extend

1. **Worker** `byteburrow-worker` (ADR 0010): thumbnails, faces, colours,
   keywords via llama.cpp; core job loop calls it.
2. **Nextcloud-compatible photo-sync endpoint** (ADR 0017).
3. **FTP for scanners** (ADR 0018).
4. **S3 storage backend** (new ADR; credentials encrypted per ADR 0009).
5. **S3 API export** of a storage (new ADR).
6. **UPnP/DLNA** media access (new ADR).

## Minor follow-ups (any time)

- Validate a client-supplied `x-request-id` (length/charset).
- `Auth::hash_password` in `web/user.rs` runs Argon2 on async threads — move to `spawn_blocking`.
- Bearer app-password failures without a client IP are not counted.
- Plugins `eprintln!` endpoint URLs (goes away with phase 2 step 2).
- AEAD without associated data (bind ciphertext to row/column when S3 credentials arrive).
