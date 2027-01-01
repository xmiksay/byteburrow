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
- Phase 2 step 1 (#87): Nextcloud storage backend removed.
- Phase 2 step 2 (#88): FFI plugins, ML and thumbnail generation removed from core.
- Phase 2 step 3 (#89): single transactional write path + durable task queue (ADR 0011 Validated).
- Phase 2 step 4 (#90): storage API with the path as a query, shares as an auth scope, backend-independent read API (ADR 0016 Validated).
- #103: storage option `follow_external_symlinks` — admin-only, off by default, local only; read and write through symlinks leaving the root, authorization on the storage path (ADR 0023 Validated).

## Phase 1 — design (docs only)

- ADR 0008 rejected; ADRs 0015–0020 proposed; 0010 switched to a pull-based worker; 0011 aligned with 0015; 0012 location superseded by 0019.
- This roadmap; GitHub issues #87–#100 for phase 2 and 3 items.

## Phase 2 — simplify (no new features)

1. ~~#87 **Remove the Nextcloud storage backend** and the per-backend dispatch;
   `Storage` is local-only (`storage.backend`/`remote_*` columns,
   `src/storage/nextcloud.rs`, its tests). ADR 0008.~~ Done — `ureq` stays
   (reverse geocoding uses it).
2. ~~#88 **Remove FFI plugins and ML from core**: `src/plugin`, `plugins/*`,
   `byteburrow-plugin-api`, `libloading`, `BYTEBURROW__PLUGIN__*`, in-core
   classification. EXIF and geocoding stay. Thumbnails/classification return
   with the worker (phase 3). ADR 0010 decision 5.~~ Done — thumbnail
   generation (and the `image` crate) left core too; stored thumbnails are
   still served. The face-embed service moved to `services/face-embed/`
   (merged into the worker and removed in #120).
   The `entry.skip_plugins` column was dropped in #89.
3. ~~#89 **Single transactional write path + durable task queue** (ADR 0011,
   ADR 0010 decisions 1–2): unique `(storage_id, path)`, `Storage` write
   methods own `entry` rows, hash while writing, `task(hash, kind)`.~~ Done —
   every door (REST incl. shares, DAV, inotify, scan) uses `Storage::put` /
   `mkdir` / `rename` / `copy` / `remove`; uploads stream and hash while
   writing; the in-memory job channel is replaced by the `task` table with
   leases, backoff and per-`(hash, kind, params key)` completion; inotify
   pairs renames; GC of unreferenced content. ADR 0011 is Validated.
4. ~~#90 **Storage API + shares as an auth scope** (ADR 0016), including the
   download-button, unencoded-URL, public-link and token-in-logs bugs.~~ Done —
   JSON routes take `?path=`, raw bytes keep the path (`?download=1`), share-by-id
   routes are gone, one `Scope` extractor serves owners, recipients and token
   holders (`/api/share/…`, `X-Share-Token`); every read goes through the
   backend-independent read API (`Storage::stat` + `read_range`) and one response
   builder; public links `/s/{token}/` are the plain HTML index sharing
   `/base.css` with the SPA; the frontend uses `openapi-fetch` and one URL
   helper. ADR 0016 is Validated.
5. ~~#109 **Photos and faces confined to shares**: a share recipient sees only
   photos/faces under an unexpired share root, not the whole storage.~~ Done —
   one SQL filter (`web::access::ContentAccess`) scopes the photo and face
   listings, meta, thumbnails and face mutations; writable recipients label
   faces inside their share, token holders get files only (ADR 0005).
6. ~~#108 **Merge binaries**: one integration test binary; one server binary with
   subcommands (`serve`, `migrate`, `user`, …) instead of three.~~ Done — the
   suites are modules of `tests/integration/main.rs` sharing one harness, and
   `byteburrow` (default `serve`) carries `migrate`, `user`, `face`, `photo`,
   `db`, `openapi` and `fixtures`; destructive commands need `--yes`.
7. ~~#91 **Module split**: files over 400 lines (`web/storage.rs`, `web/mod.rs`, …).~~
   Done — every `src/` and `frontend/src/` file is within 400 lines (inline
   unit tests moved to sibling `tests.rs`; the large Vue components split into
   child components and composables, duplicated explorer / management / share
   / viewer pieces shared), enforced by `scripts/check-file-size.sh` in
   `make lint` with an empty allowlist.
8. ✅ #92 **Omnia slimming**: small DB pool (`DB_MAX_CONNECTIONS`, ADR 0012),
   sized web runtime (`WORKER_THREADS`), release profile (fat LTO, one codegen
   unit, stripped), static musl builds; RSS measured in
   `docs/deployment-omnia.md`. Runtime decision changed from "one Tokio
   runtime": the task runner stays **separate** (own `nice 10` thread, a
   current-thread runtime) so it never occupies a web worker, with its own DB
   pool (`TASK_CONCURRENCY + 1`, opened on its runtime) split from the
   `DB_MAX_CONNECTIONS` budget, so web queries never depend on its thread;
   `serve` exits non-zero if the runner thread dies.
   ✅ #105 **Release binaries on tag**: `.github/workflows/release.yml` builds
   static x86_64 musl + armv7 musleabihf via `cross` on `v*` tags (and
   manually, build-only), tarballs + `SHA256SUMS` on a GitHub Release.
   ✅ #137 **aarch64 build** for ARM64 NAS (QNAP, Synology): core only
   (`make build-aarch64`, aarch64-unknown-linux-musl in the release
   matrix); the worker stays x86_64. The NAS deployment guide comes with
   version 1.
9. ✅ #93 **Squash migrations** into one baseline (fresh deployment): one
   SeaORM-builder baseline replaced the 27 migrations; UUIDv7 primary keys
   generated in Rust (FKs `uuid`, id arrays `uuid[]`, every API id a UUID
   string), `timestamptz` everywhere, conventional constraint names with an
   index behind every FK, `CREATE EXTENSION vector` (CI image
   `pgvector/pgvector:pg18`). Existing databases are recreated
   (`byteburrow fixtures --yes`).

Phase 2 is complete.

## Phase 3 — extend

1. #94 **Worker** `byteburrow-worker` (ADR 0010), in five steps:
   1. ~~#118 worker crate (`worker/`, shared `api` feature), WebSocket
      control + HTTP data API, worker tokens (admin page, CLI), EXIF on the
      worker with a core fallback (ADR 0010).~~ Done.
   2. ~~#119 thumbnails and type icons (stored by core, served publicly).~~
      Done — worker-only `thumbnails` kind (lossy WebP, mini/small/large),
      one multipart result, public `/thumbnail/{hash}/{size}`, Lucide type
      icons at `/icons/`, `has_thumbnail` in the listings (ADR 0010, #119).
   3. ~~#120 **face recognition on pgvector** (ADR 0019/0020): `halfvec`
      embeddings, SQL kNN matching, rematch and unknown-face clustering;
      `services/face-embed` merged into the worker.~~ Done — worker-only
      `faces` kind (YuNet + SFace on tract, pinned SHA-256-checked model
      downloads, optional FaceONNX), `face` + `face_embedding` with a
      partial HNSW index per model, SQL matching, batched re-match,
      clustering and the "Who is this?" cluster API and SPA screen (`/who`)
      (ADR 0020 Validated).
   4. ~~#121 colours and keywords (llama.cpp).~~ Done — one worker-only
      `analyze` kind: the three dominant palette colours (CIELAB ΔE) in
      `meta.custom.colors` and LLM keywords (llama.cpp chat completions;
      a failing LLM only drops the keywords) in `meta.keywords`; photo
      listings filter by `?keyword=`/`?color=`, which the Photos page's
      keyword search and colour swatches set; the lightbox shows keywords
      and colour dots (ADR 0010, #121).
   5. ~~#124 thumbnails for more types.~~ Done — the worker announces the
      types its `thumbnails` op renders (core queues and backfills by
      them), SVG and STL detected by their content, a 3D-model icon, and
      STL meshes rendered by the worker's own bounded rasteriser (ADR
      0010). The rest — SVG, PDF, G-code, HEIC, RAW and video thumbnails
      — is the follow-up #155.

   Step 1 (the worker) is complete.
2. ~~#95 **Nextcloud-compatible photo-sync endpoint** (ADR 0017).~~ Done,
   pending manual validation — `src/web/nextcloud/`: status/OCS discovery,
   Login Flow v2 issuing an app password per device, a read-only virtual
   root over the shared DAV handlers (`DavMount`), chunked upload v2
   streamed to disk on the target storage. ADR 0017 stays Proposed until
   the phone test of `docs/nextcloud-app.md` passes (Android only; iOS
   later).
3. ~~#96 **FTP for scanners** (ADR 0018).~~ Done, pending manual
   validation — `src/ftp/`: an in-core FTP server (off unless
   `BYTEBURROW__FTP_ADDR`, passive only, plain FTP for the LAN) serving
   *FTP drops*: upload-only credentials bound to one folder, writing
   through the single write path (`Storage::put_new`, never overwriting),
   managed in the SPA (*FTP Drops* in the user menu), at `/api/user/me/ftp-drops` and with
   `byteburrow ftp`. ADR 0018 stays Proposed until the printer test of
   `docs/ftp-scan.md` passes (Brother DCP-L2540DN series).
   ~~#142 **Own FTP server** instead of `libunftp`.~~ Done — our own
   minimal server (20 commands, everything else `502`; `421` and close for
   a second session of a drop; ADR 0018, #142).
   Next: #128 **FTPS** (explicit TLS on rustls) on top of it — the control
   and data streams are already generic.
4. #97 **S3 storage backend** — done (ADR 0021, credentials encrypted per ADR 0009 with associated data); ADR stays Proposed until the manual MinIO/Garage test of `docs/s3-storage.md`.
5. ~~#131 **Own S3 client** instead of `object_store`.~~ Done — the
   workspace crate `s3/` (`byteburrow-s3`: SigV4 checked against AWS's
   vectors, S3 XML, the `S3Client` trait, HTTP and in-memory clients, one
   contract suite against both); lifts the 5 GiB cap (UploadPartCopy) and
   adds `If-None-Match: *` to `put_new` (ADR 0021).
6. #98 **S3 API export** of a storage (new ADR) — **postponed**; the
   decisions are recorded on the issue. Will reuse `s3/`'s `sigv4` and
   `xml`.
7. ~~#99 **UPnP/DLNA** media access (ADR 0022).~~ Done, pending manual
   validation — `src/dlna/`: our own minimal MediaServer:1 (SSDP, device
   and service descriptions, ContentDirectory `Browse` and
   ConnectionManager over SOAP, DIDL-Lite), off unless
   `BYTEBURROW__DLNA_ADDR`, LAN only, no login, read-only, exposing only
   storages flagged `dlna`: their folder trees plus Photos (year → month),
   Music (artist → album, album, genre, all tracks) and Movies (name, date);
   media streamed through the read API with `Range` and the DLNA headers.
   The new `audio_meta` op (worker, with a core fallback and a backfill)
   fills the `audio` and `video` tables; audio cover art becomes the
   audio's thumbnails (ADR 0010). ADR 0022 stays
   Proposed until the TV/VLC test of `docs/dlna.md` passes.

## Backlog (unscheduled)

- #107 SPA view of public shares on its own URL, on the `/api/share/…` JSON API (`/s/{token}/` stays the plain HTML index).

## Minor follow-ups (any time) — #110, #112

#100 is done: client `x-request-id` validated (replaced when malformed), Argon2 hashing off the runtime, the Bearer-without-IP gap documented (ADR 0013, review 2026-12-31).
