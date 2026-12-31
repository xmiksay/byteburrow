# 0021. S3 storage backend

Status: Proposed
Validated by: — (stays Proposed until the manual test against MinIO/Garage in
[docs/s3-storage.md](../s3-storage.md) has been run, including the RSS check on
the Omnia)
Date: 2026-12-30

## Context

ADR 0015 fixes two storage backends: the local filesystem and S3. The router
(Turris Omnia: ARMv7, 1–2 GB RAM, little disk) is a poor place for a large
photo library, while a self-hosted object store on a NAS is a common setup.
Since #90 every door reads content through the backend-independent read API
(`Storage::stat` + `read_range`) and since #89 every mutation goes through
the single write path (ADR 0011), so a second backend is an implementation
of those two APIs, not a change to the doors.

Constraints: a static musl binary for x86_64 and ARMv7 (no OpenSSL, no new
C build), bounded memory and no local temp files for uploads, the secret
access key stored encrypted (ADR 0009), and the same behaviour at every door
(REST raw + download, the index, public links, DAV, the Nextcloud endpoint,
FTP, worker content).

## Decision

1. **Client: the `object_store` crate** (features `aws-base`, `reqwest`,
   `ring`; reqwest with `rustls-no-provider`, the `ring` provider installed
   as the process default). Its `aws` feature would add `aws-lc-rs`; the
   chosen set adds no C code to the build. The few requests `object_store`
   cannot express — directory marker objects (keys ending in `/`) and the
   one-key connection check — are signed with its own `AwsAuthorizer` and
   sent through its own `HttpClient`. *Amended 2026-12-30 (#131): replaced
   by our own client, the workspace crate `byteburrow-s3` — see the
   amendment below.*
2. **Providers: self-hosted MinIO and Garage.** A storage names an endpoint
   URL (`http://` or `https://`), a bucket, a key prefix, a region (default
   `garage`), an access key id and a secret access key; requests are
   path-style. AWS virtual-host addressing, B2 and other providers are out of
   scope.
3. **Layout mirrors the tree.** A file at storage path `a/b.jpg` is the
   object `<prefix>/a/b.jpg`; a directory is the empty marker object
   `<prefix>/a/`, written by `mkdir` and for every directory a write creates.
   *Amended 2026-12-31 (#133): no markers — a directory is only its `entry`
   row; in the bucket a folder exists only through its files' keys. See
   the amendment, item 2.*
   Object keys use `object_store`'s path encoding (characters S3 recommends
   avoiding, such as `%`, `#` or `?`, are percent-encoded in the key).
   *Amended (#131): the key is the storage path itself, byte for byte — a
   file `100%.txt` is the object `<prefix>/100%.txt`, no longer
   `<prefix>/100%25.txt`; only the request URL encodes it.*
4. **The DB is the source of truth.** For an S3 storage the `entry` rows are
   the tree: `stat`, listings, existence checks and PROPFIND read the rows;
   only bytes come from the bucket (ranged `GET`). An object without a row is
   invisible garbage. There are no symlinks, so share confinement is lexical.
5. **Writes keep the ADR 0011 order** — every DB statement first, the backend
   step last before commit, detached from the request future. Directory
   marker requests are retried (3 times, 200/400/800 ms) like
   `object_store`'s own requests (*#133: no markers any more — mkdir is
   rows only, moves and removes touch file objects only*):
   - **put**: the body streams into an S3 multipart upload while being
     hashed (parts of `max(5 MiB, MAX_UPLOAD_BYTES / 10000)`, at most two in
     flight, so memory stays at a few parts whatever the size); a body that
     fits in one part is held and sent as a single `PUT` instead. Nothing
     touches local disk. The upload is *completed* inside the transaction,
     after the rows are written — the S3 analogue of the rename into place;
     any failure (body error, size cap, DB error, dropped request) aborts the
     multipart upload.
   - **put_new** (FTP, never replaces): guaranteed by the **DB path lock**,
     not a conditional put. ByteBurrow is the only writer of the prefix
     (decision 7) and every writer takes `lock_path_row` before its backend
     step, so "no row under the lock" means no live object can appear at
     that key meanwhile; an object already there without a row is garbage
     and may be replaced. *Amended (#131): the completion also sends
     `If-None-Match: *` — see the amendment.*
   - **mkdir**: rows, then the marker objects. *(#133: rows only.)*
   - **rename/move and copy**: per-object server-side copy, not atomic.
     Inside the transaction (rows updated, locks held) every object of the
     source subtree is copied to its new key and markers are written; then
     the transaction commits; then the old keys are deleted. A failure
     before commit leaves the old state (stray copies at the destination
     keys are deleted best-effort and replaced on a retry); a failure after
     commit leaves stray old objects, invisible because no row points at
     them. `Overwrite` of an existing destination (WebDAV `Overwrite: T`)
     happens in the same transaction: the destination's rows are deleted
     with the move's other statements, and before any copy its objects are
     *set aside* — copied under the hidden prefix
     `<prefix>/.byteburrow-upload-ow-{uuid}/`, then deleted from their keys
     — so the copies never land on (or next to) live objects. A failure
     before commit deletes the copies written so far and puts the set-aside
     objects back while the locks are still held, then rolls back: the
     destination is kept, as on a local storage, and a retry starts over.
     After commit the set-aside copies are deleted. A restore that fails
     keeps them (logged with their prefix) rather than losing the
     destination; a commit that fails keeps them too, since whether it took
     effect is unknown. Cost: two extra copies and a delete per replaced
     object, and reads of the destination fail (404) while the move runs.
     Single `CopyObject` requests limit an object
     to 5 GiB, so an S3 storage takes no file over 5 GiB (a larger upload is
     413 whatever `MAX_UPLOAD_BYTES` allows): every file it holds can be
     moved and copied. *Amended (#131): lifted — a larger object is copied
     with `UploadPartCopy`; `MAX_UPLOAD_BYTES` is the only limit.*
   - **remove**: rows deleted and committed, then the objects. A deletion
     after commit (remove, the old keys of a move) runs in batches of 256
     paths; each batch takes the advisory locks writers take for a path
     without a row (`lock_path_row`) on its paths **and their ancestors**
     — a put or mkdir locks its own path, a move or copy of a subtree its
     destination root, an ancestor of every path it creates — and skips
     any path that has a row again. So a file write (put, or the objects
     of a move or copy) that recreates a removed path is never deleted.
     A directory marker the writer creates for a new *ancestor* row
     (`ensure_ancestors`, no path lock) can still lose that race; markers
     are only for other S3 tools, the rows are the tree. *(#133: gone with
     the markers.)*
6. **Nextcloud chunked upload** keeps its semantics with its upload
   directory in the bucket: chunks are objects under the hidden prefix
   `<prefix>/.byteburrow-upload-nc-{user}-{id}/` (written like a put, never
   to local disk), with a `.created` object whose `Last-Modified` is the
   directory's age for the 24 h sweep — rewritten after every chunk, as a
   new chunk file bumps the directory's mtime on disk. Assembly streams the
   chunks (ranged `GET`s) into `Storage::put`. Looking for upload
   directories lists each S3 storage's root (one `LIST` page per 1000 root
   entries) on `MKCOL` and `HEAD`s each one per chunk request; an S3
   storage whose bucket did not answer is left out of these lookups for a
   minute, so a dead endpoint does not slow uploads to other storages.
7. **ByteBurrow owns bucket + prefix.** Changes made outside it are not
   reconciled: no inotify, and `POST /api/storage/{id}/scan` refuses an S3
   storage (400); notify flags are refused too. Two S3 storages may not
   share a bucket with overlapping prefixes (409) — compared on bucket and
   prefix only, never the endpoint: two names of one server (`nas` and its
   IP) are not told apart, and a home setup has one S3 server. Deleting a
   storage (only possible without entries) leaves what remains under its
   prefix (markers it could not delete, garbage) in the bucket. *(#133:
   garbage only — and markers older versions wrote, which nothing deletes
   any more.)*
8. **Management.** Admins create and edit S3 storages over
   `POST/PUT /api/storage` (`backend: "s3"` + `s3: {…}`) — the SPA's storage
   form — and with `byteburrow storage add|list`. The secret access key is
   write-only: never returned by the API or the CLI, never logged; an edit
   keeps it unless a new one is given. The backend of a storage cannot be
   changed after creation, and the bucket and prefix of an S3 storage
   cannot change while it has entries (409): the rows name keys there and
   no scan rebuilds them. *Amended (#133): checked under the storage
   row's lock, see the amendment 2026-12-31.* The endpoint and credentials may change — only
   to reach the same data (another address of the same server, a rotated
   key).
9. **Credentials at rest**: `storage.s3_secret_access_key` holds
   ChaCha20-Poly1305 ciphertext under the ADR 0009 subkey, format `v2:`,
   with **associated data** `storage.s3_secret_access_key:{storage id}` — a
   ciphertext copied to another row or column fails to decrypt. This closes
   the "AEAD without associated data" follow-up of ADR 0009; `v1:` (no
   associated data, never stored by any column since #87) is no longer
   accepted.
10. **Validation on create and on every edit of the connection settings**:
    one signed `ListObjectsV2` with `max-keys=1` under the prefix. An
    unreachable endpoint, refused credentials or a missing bucket is a 422
    with a fixed reason — never the secret, never the provider's raw error
    (that is logged).

## Consequences

- Every door serves S3 content through the same read API as local files,
  including Range; S3 content is processed (thumbnails, EXIF, faces) like
  local content — the worker reads it through core.
- A move or copy of a large tree costs one server-side copy per object and
  holds the rows' locks **and one pooled DB connection** while it runs: with
  the default `DB_MAX_CONNECTIONS=4` the web pool has 2 connections, so
  moving a folder of thousands of files on the Omnia takes half of it for
  minutes (raise `DB_MAX_CONNECTIONS` when such moves are common,
  docs/s3-storage.md). Copying before the transaction would shorten that;
  not done, to keep the copies under the rows' locks.
- Upload parts run as their own Tokio tasks (at most two at once), so they
  progress while a slow client is still sending the next part.
- Crash windows mostly leave garbage: stray copies (crash before commit)
  and stray old objects (crash after commit) stay in the bucket until a
  later write of that key replaces them. A crash during an overwriting
  rename/copy, after the destination's objects were set aside but before
  its transaction ended, does leave rows without objects: the rolled-back
  destination rows remain while their bytes exist only under
  `<prefix>/.byteburrow-upload-ow-{uuid}/`. `serve` recovers them at
  startup (`s3/recover.rs`, in the background): each set-aside object whose
  path still has a file row with the object's hash is copied back under
  the path's lock (its ancestors' markers rewritten; markers of empty
  directories are not restored — reads use the rows. *Amended (#133):
  there are no markers at all, see the amendment 2026-12-31*); any other
  object —
  the move committed after all, or the path was written again — is kept
  and logged, for the admin to delete (docs/s3-storage.md). One window is
  worse: a `put` that **replaces** an existing file completes the upload
  (the new bytes are live at the key) right before the commit; when that
  commit fails, the old row (old hash, size and type) stays over the new
  bytes. Reads then fail with an unexpected EOF or serve bytes that do not
  match the row's hash, and — no scan on S3 — nothing repairs it until the
  file is written again (re-upload or delete). On a local storage the same
  window exists but a scan or inotify repairs it. The same state follows
  an **ambiguous completion**: `CompleteMultipartUpload` (or the single
  `PUT` of a small body) succeeds on the server but the client sees an
  error (a timeout, a dropped response); the transaction rolls back, so a
  replace leaves the new bytes under the old row, and a `put_new` leaves an
  object without a row (invisible garbage, replaced by the next write of
  that path). Accepted: the commit and the completion are the last steps
  and rarely fail once the statements before them succeeded. A sweep that
  deletes objects without a row is a possible follow-up. An abandoned
  multipart upload (crash mid-upload) is left to the bucket's lifecycle rule
  (`AbortIncompleteMultipartUpload`, docs/s3-storage.md).
- Core's dependency tree gains `object_store`, `reqwest`, `hyper-rustls` and
  `crc-fast` (pure Rust); `ring` and `rustls` were already there. *Amended
  (#131): `object_store`, `reqwest`, `crc-fast` and the rest leave it again.*
- Rotating `SECRET_KEY` makes the stored secret access keys undecryptable:
  re-enter them (ADR 0009).

## Implementation (#97)

- `src/storage/s3/` — `settings.rs` (`S3Settings`: validation, decrypting
  the row's secret with its associated data), `client.rs` (the cached
  `object_store` client per storage, rebuilt when the row's settings change;
  markers and the connection check signed with `AwsAuthorizer`; connect
  timeout 10 s, read timeout 60 s, no whole-request timeout so downloads
  stream as long as they take, 3 retries), `upload.rs` (`stage`: hashing
  while streaming into a multipart upload, `Staged::finish` completes it,
  dropping it aborts it), `read.rs` (stat, listings, ranged `GET`s from the
  rows), `write.rs` (put, mkdir, remove, the post-commit `s3_cleanup` under
  path locks), `moves.rs` (rename, copy; the destination's advisory lock
  is always taken, so a pending cleanup below it never deletes a fresh
  copy), `aside.rs` (the destination of an overwriting rename/copy set
  aside and restored on failure), `recover.rs` (set-aside objects left by
  a crash, restored at `serve` startup). `Storage` holds the S3 handle
  (`Storage::open(model, db)`: the client and the pool its tree is read
  from; `find_by_id` opens); every public `Storage` method dispatches on
  `is_s3()`, and the local filesystem helpers (`resolve_safe_path` …)
  refuse an S3 storage (`Unsupported`), so a missed dispatch fails instead
  of touching the server's disk.
- Inside a write transaction an S3 storage never reads rows through the
  pool (a second connection per writer): ancestors get `now` as mtime and
  re-typing reads the object with the row's size.
- Doors: `web/nextcloud/chunk_store.rs` picks the upload directory
  (`chunk_dir.rs` on disk, `chunk_s3.rs` in the bucket); core's EXIF
  fallback reads S3 images in memory (`job/exif_remote.rs`: a 256 KiB head,
  the whole file up to 32 MiB); FTP skips its symlink probe for S3; the
  scan and notify routes refuse S3 (400).
- Management: `web/storage/s3.rs` (DTOs, validation, uniqueness of bucket +
  prefix, the 422 check, writing the encrypted settings), shared by
  `POST/PUT /api/storage` and `byteburrow storage add|list` (`cli/storage.rs`).
  Schema: migration `m20261230_000010_storage_s3` (`storage.backend`,
  `s3_*`, check constraints).
- Tests: `tests/integration/common/s3.rs` starts an in-process `s3s` +
  `s3s-fs` server per test (SigV4 checked); `s3_storage_integration.rs`
  (read API incl. Range, markers, put_new, multipart streaming — parts reach
  the server while the body is still open — and abort on a failing body,
  rename/move incl. a failed copy rolled back and retried, copy, remove and
  GC), `s3_overwrite_integration.rs` (a failed overwriting move or copy
  keeps the destination — rows and objects — and a retry replaces it, a
  directory replacing a file, a copy waiting for a concurrent replace of
  its source, `a//b` refused, a misplaced put refused before its body is
  read), `s3_doors_integration.rs` (REST raw + download + Range + 304, DAV
  MKCOL/PUT/GET/MOVE/PROPFIND, public link, Nextcloud PUT and chunked upload
  with the chunks in the bucket, FTP `STOR` without overwrite, worker
  content), `s3_admin_integration.rs` (422 for wrong secret / missing bucket
  / unreachable endpoint without the secret in the answer, secret never
  returned, `v2:` ciphertext that fails on another row, edits keeping or
  re-checking the secret, overlapping prefixes 409); unit tests in each
  `s3/` module and `src/crypto.rs` (associated data binding).
- Build: `cargo tree` for `armv7-unknown-linux-musleabihf` adds only pure
  Rust crates (`object_store`, `reqwest`, `hyper-rustls`,
  `rustls-platform-verifier`/`rustls-native-certs`, `crc-fast` — no build
  script); `ring` and `aws-lc-rs` were already in the tree. Re-checked
  with `cargo tree -p byteburrow --target armv7-unknown-linux-musleabihf
  -e features,normal -i rustls`: `aws-lc-rs` (and `aws-lc-sys`) reach
  rustls through core's `ureq` default features (`rustls` →
  `_aws-lc-rs`), not through `object_store` (built without its `aws`
  feature) or reqwest (`rustls-no-provider`); `ring` comes from
  `object_store`, `libunftp` and rustls. `-i openssl-sys` and
  `-i native-tls` match nothing.
  Cross-built on 2026-12-30 with `make build-armv7` and `make build-musl`
  (`cross`, release profile): both succeed — `crc-fast`, `object_store`,
  `hyper-rustls` and `rustls-platform-verifier` compile for
  `armv7-unknown-linux-musleabihf` — and give static binaries (armv7: ELF
  32-bit ARM EABI5, statically linked, 25 MB stripped; x86_64:
  static-pie). Not yet run on the Omnia (the manual checklist).

## Amendment 2026-12-30: our own S3 client (#131)

`object_store` needed workarounds (its `Path` drops a trailing `/`, so
markers and the connection check were signed by hand; no `If-None-Match`;
no `UploadPartCopy`, hence the 5 GiB cap) and pulled reqwest and the
platform verifier onto the Omnia. #98 (the S3 API export) needs SigV4 and
the S3 XML anyway. So:

1. **Crate `s3/` (`byteburrow-s3`)**, a workspace member core depends on:
   - `sigv4` — header SigV4 with S3's rules (path encoded once, never
     normalized), every step a pure function so a server can rebuild and
     compare a received request's signature (#98). Checked against AWS's
     published vectors: the aws-c-auth suite (`s3/testdata/sigv4/`,
     Apache-2.0, source and commit in its README; the cases whose result
     depends on path normalization, double encoding or session tokens are
     left out) and the four examples of the Amazon S3 API Reference.
   - `xml` — the request and answer bodies, quick-xml + serde.
   - the `S3Client` trait with exactly the operations ByteBurrow uses:
     PutObject (optionally `If-None-Match: *`), GetObject with Range,
     HeadObject, DeleteObject, DeleteObjects, CopyObject, multipart
     create/upload part/complete (optionally `If-None-Match: *`)/abort,
     UploadPartCopy, ListObjectsV2 (pagination, prefix, delimiter),
     HeadBucket; plus `list_all`, `list_dirs`, `delete_many`, `copy_sized`
     (CopyObject up to 5 GiB, a multipart copy of 1 GiB parts beyond; core
     passes the entry's size) and `copy` (a `HeadObject` for the size
     first). Listings are asked with `encoding-type=url` and decoded (`+`
     a space): an XML text loses its leading and trailing whitespace in
     quick-xml's reader, and a key may end in a space. A truncated listing
     without a continuation token is an error, not a short listing.
   - `HttpS3` — hyper-util's pooled client over hyper-rustls with the
     `ring` provider (core's; no aws-lc-rs from this crate), trusting the
     system CA store (`rustls-native-certs`, as `rustls-platform-verifier`
     did on Linux) plus the Mozilla roots (`webpki-roots`, already in the
     tree through sqlx). Path-style addressing on a custom endpoint and
     region. Keys are sent exactly: every byte but `A-Za-z0-9-._~` and `/`
     percent-encoded once, a trailing `/` kept — markers are ordinary
     `PutObject`s now (*#133: core writes none any more*). Request bodies are in memory (an upload goes part
     by part, each part hashed once per request for SigV4 — with `ring`,
     on the blocking pool from 1 MiB, never per retry; the payload stays
     signed, no `UNSIGNED-PAYLOAD`); answers stream. Timeouts: 10 s
     connect, the answer's head within 60 s + 1 s per 16 KiB sent + 1 s
     per 16 MiB a server-side copy copies (`copy_object` takes the
     source's size), 60 s between body chunks; a transport error, 429, 5xx or `<Error>` in a
     200 answer (CopyObject, UploadPartCopy, CompleteMultipartUpload) is
     retried three times (200/400/800 ms) — every request, since every
     body is in memory. A replay may meet its own effect when only the
     answer was lost: a conditional `PUT` its own object (412, see 4); a
     `CompleteMultipartUpload` the finished upload (404 `NoSuchUpload`),
     taken as success when a `HeadObject` finds an object of the parts'
     total size (`CompletedPart::size`, the check core makes too).
     `DeleteObjects` keys are written with tab, line feed and carriage
     return as character references (an XML parser would normalise them
     into another key); a key with a control character XML 1.0 cannot
     carry at all is deleted alone with `DeleteObject`. A ranged
     `GET` answered 200 (the range ignored) is an error.
   - `memory::MemoryS3` (feature `memory`) — one bucket in a map, for
     tests (core's `storage::s3::upload` unit tests use it); as strict as
     S3 where core could slip (a part but the last under 5 MiB:
     `EntityTooSmall`; a completion without parts: 400).
   - `fake::serve` (feature `fake`) — the in-process `s3s` + `s3s-fs`
     server of the HTTP tests, here and in core; it URL-encodes listings
     as AWS does (`s3s-fs` echoes `encoding-type=url` but sends keys raw),
     answers an unknown multipart upload with 404 `NoSuchUpload` like AWS
     (`s3s-fs`: 403 `AccessDenied` — its uploads belong to an access key,
     and the fake has one) and refuses part number 0 (400, `s3s-fs`
     accepts it); `serve_with` + `Faults` lose completion answers so the
     replayed completion is tested over HTTP.
2. **One contract suite, two targets** (`s3/src/contract_tests.rs`): every
   case runs against `MemoryS3` and against `HttpS3` talking to an
   in-process `s3s` + `s3s-fs` server (which verifies SigV4). No MinIO or
   Garage target. HTTP-only cases: wrong secret (403
   `SignatureDoesNotMatch`), missing bucket (404 `NoSuchBucket`),
   unreachable endpoint.
3. **The 5 GiB cap is gone.** `copy` copies a larger object with
   `UploadPartCopy`, so `MAX_UPLOAD_BYTES` is the only limit of an S3
   storage — also for a Nextcloud chunked upload to one — up to S3's own
   5 TiB per object (a larger `MAX_UPLOAD_BYTES` is capped there, a larger
   body refused as too large, 413 — a Nextcloud chunked upload to an S3
   storage already at the chunk that announces or exceeds it, not only at
   assembly). An upload is at most 10 000 parts of
   `max(5 MiB, MAX_UPLOAD_BYTES / 10000)` (at most ~524 MiB, which a
   32-bit `usize` holds); up to three are in memory, so a limit over about
   48 GiB costs RAM per upload in flight — the operator sizes it.
4. **`put_new` completes with `If-None-Match: *`** in addition to the DB
   path lock, which stays the guarantee. Under that lock no row exists, so
   a `412` means an object no entry claims (garbage from a failed cleanup
   or an ambiguous completion); as decision 5 allows, it is replaced — the
   completion is repeated unconditionally and the key logged (*An S3
   object no entry claims was at the key of a new file*). The staged
   upload survives the `412` (S3 keeps an upload whose conditional
   completion failed; the contract suite completes it again on both
   targets). A retry after a lost answer can also meet its own object
   (412): the unconditional completion then finds the upload gone
   (`NoSuchUpload`) and `Staged::commit` takes the object at the key as its
   own when its size is the upload's — only after a completion of that
   upload was sent before; a `NoSuchUpload` at the first completion (the
   upload aborted by a lifecycle rule or an operator) fails the write,
   whatever object is at the key. A server answering `501
   NotImplemented` to the condition (not retried) gets the write again
   without it, logged. A multipart copy aborts its upload on failure, not
   when its future is dropped; like a lost `CreateMultipartUpload` answer
   that leaves it to the bucket's lifecycle rule. Request bodies are
   buffered per part (the SigV4 payload hash needs the bytes first), the
   upload as a whole streams part by part; an answer body may take any
   time as long as no gap between two chunks exceeds 60 s.
5. **Behaviour of `src/storage/s3/` unchanged** otherwise; its client
   layer (`client.rs`: the cached client and the key/prefix mapping;
   `upload.rs`, `read.rs`, `recover.rs`, `aside.rs`,
   `web/nextcloud/chunk_s3.rs`) calls the trait. Core's integration suites
   keep the in-process `s3s-fs` server (`tests/integration/common/s3.rs`,
   on `byteburrow_s3::fake`):
   the doors then exercise the real HTTP path, SigV4 included, and the
   suites inspect the bucket on disk; the suite stays fast (one server per
   test, ~7 s for the 22 S3 tests).

Consequences:

- Keys of files whose names hold a character `object_store` encoded (`%`,
  `#`, `?`, `\`, `{`, `}`, `[`, `]`, `^`, `|`, `<`, `>`, `"`, a backtick,
  control characters) differ from #97's: such objects written before #131
  are not found under their rows (reads fail). There is no upgrade path —
  re-upload those files (roadmap: no backward compatibility).
- A `put_new` whose key holds garbage costs one extra request (the `412`)
  and a log line.
- Dependency tree of core for `armv7-unknown-linux-musleabihf`
  (`cargo tree -p byteburrow -e normal`): 978 → 914 lines, 332 → 322
  distinct crates. Removed: `object_store`, `reqwest`,
  `rustls-platform-verifier`, `crc-fast`, `h2`, `ipnet`, `itertools`,
  `parking_lot` 0.13 (+ `parking_lot_core` 0.10, `lock_api` 0.5),
  `quick-xml` 0.42; added: `byteburrow-s3` only (`hyper-rustls`,
  `rustls-native-certs`, `webpki-roots`, `md-5` were already there).
  `aws-lc-rs` remains, through core's `ureq` default features, not this
  crate (`cargo tree -p byteburrow-s3 -e normal -i aws-lc-rs` matches
  nothing; its rustls provider is `ring`).
- Cross-built on 2026-12-30 after the switch with `make build-musl` and
  `make build-armv7` (`cross`, release profile, one after the other): both
  succeed. x86_64: static-pie, 28.3 MB stripped; armv7: ELF 32-bit ARM
  EABI5, statically linked, 22.9 MB stripped (25 MB with `object_store`).
  RSS on the Omnia is still part of the manual checklist.

## Amendment 2026-12-31: recovery robustness and the storage-row lock (#133)

Follow-ups from the review of #97.

1. **Startup recovery** (`s3/recover.rs`): a set-aside object is compared
   with its path's file row by **size** first and hashed **before** the
   transaction (the row is checked again under the path's lock), so no
   transaction stays open while up to 5 TiB are downloaded, and a kept
   object of another size is never hashed again at the next start. An
   object that fails (transient S3 or DB error) is **logged and skipped**;
   the others are restored and the next start retries it — one failure no
   longer stops a whole storage (a root that cannot be listed is skipped
   the same way).
2. **No directory markers** (owner decision, revised). On an S3 storage
   a directory is only its `entry` row — decision 4 already made the rows
   the tree (stat, listings, existence) —, and in the bucket a folder
   exists only implicitly, through the keys of the files below it. `mkdir`
   writes rows only; put, rename, copy and remove create, copy and delete
   file objects only; the Overwrite set-aside (`aside.rs`) keeps file
   objects only (a destination of only directories sets nothing aside);
   the startup recovery restores file objects only. Empty folders keep
   working in every door (REST, WebDAV `MKCOL`, FTP `MKD`, Nextcloud) —
   they are rows — but are not visible to other S3 tools, which is fine:
   ByteBurrow owns the prefix (decision 7). Markers an older version (or
   another tool) wrote are ignored: never read, listed or probed with
   `HEAD` (a listing skips keys ending in `/`), and never deleted — a
   removed folder's old marker stays as garbage. Why: markers existed only
   for other S3 tools, yet they made every directory a request, and
   keeping them correct across a crash needed a manifest — the first
   decision of this review was to rewrite them after a restore, which
   took a `.byteburrow-upload-dest` record in each set-aside root naming
   the replaced directory, a recovery transaction holding the directory
   rows `FOR SHARE` while it made one `PUT` per row, a parents-first order
   of the deleted rows for the deepest-first marker deletes, and a test
   fake answering `HEAD` of a marker that `s3s-fs` cannot tell from an
   implied parent. All of that is gone with the markers.
3. **Storage-row lock** (`src/storage/lock.rs`). `ensure_location_kept` ran
   outside the update's transaction, so a write could land between the
   check and the location change (a race older than #97). Now the update
   (`PUT /api/storage/{id}`) locks the storage row `FOR UPDATE` in its
   transaction and runs the check there (it also runs once early, before
   the connection check, as a cheap refusal). Every write transaction of
   the `Storage` write path — put, put_new, mkdir, rename, copy, remove, the
   reconcile/scan writes (`reconcile_path`, `forget`, `reconcile_rename`),
   the re-hash, the set-aside recovery, and so the Nextcloud chunk assembly
   and FTP, which write through `put` — begins with `Storage::begin_write`:
   `SELECT … FROM storage WHERE id = $1 FOR KEY SHARE`. **`FOR KEY SHARE`,
   not `FOR SHARE`**: key-share locks never conflict with each other (nor
   with the key-share lock the `entry → storage` foreign key takes, nor
   with a plain `UPDATE` that leaves the key alone), so concurrent writes
   never wait for each other on the row; only `FOR UPDATE` conflicts with
   them. The lock also returns the row's location (local `path`, S3
   bucket + prefix): a write whose `Storage` handle was opened before a
   location change committed is refused (`storage::StorageMoved`, the
   inner error of an `io::ErrorKind::ResourceBusy` error, matched by type —
   a genuine `EBUSY` from the OS on a local storage stays a 500 —,
   "the storage's location changed during the write"; REST, DAV and
   Nextcloud answer 409 *… retry*, FTP 450 — a retry opens the storage at
   its new location) instead of writing rows
   that name the old location — this closes the window where an S3 put
   staged its parts before its transaction began; its staged upload is
   aborted. A deleted storage is `NotFound`. The post-commit cleanup of
   removed objects takes no row lock: it deletes keys at the location the
   rows it removed named. Should the bucket or prefix change before it runs
   (allowed once no entry is left) and a write recreate one of its paths at
   the new location, that path's old object counts as live and stays as
   garbage under the old prefix — never a loss; accepted.
   **Lock order**: the storage row first, before any advisory path lock
   (seed 1) or `entry` row lock; the update takes the row, then only the
   bucket's advisory lock (seed 2), which writers never take — no cycle.
   Deleting a storage (`gc::purge_storage`) locks its row `FOR UPDATE`
   before deleting the `entry` rows, in the same order: writes in flight
   finish first, later ones find the storage gone (`NotFound`). Deleting
   the rows first would deadlock with a writer that holds the key-share
   lock and waits for one of those rows.
   **Every update locks the row `FOR UPDATE`** (the owner decision), the
   location change (a local path, an S3 bucket or prefix) and any other
   edit (name, description, DLNA, owners, endpoint, credentials) alike, so
   every update waits for every write in flight (an S3 move copies objects
   inside its transaction — minutes for large ones), and once it holds the
   lock new writes wait for it; updates serialize on it. While it still
   waits, Postgres lets new key-share lockers through (they are compatible
   with the holders, not queued behind the waiting update), so a steady
   stream of writes can delay an update — accepted for an admin operation.
   **The waiting update holds a web-pool connection** (its transaction is
   open while it waits; no `lock_timeout`): on the Omnia's web pool of 2
   (`DB_MAX_CONNECTIONS=4` minus the runner's pool) one update waiting
   behind a long write — an S3 move copying large objects, which holds
   the other connection — leaves no connection for any other request
   until that write commits. Accepted: updates are rare admin operations;
   don't edit a storage while large moves run on it
   (docs/deployment-omnia.md).
4. **Lock tests** prove a wait by polling `pg_blocking_pids` until the
   call blocks on the test's lock holder (`tests/integration/common/locks.rs`),
   never by sleep + `!is_finished()`, which passes without a lock too.
5. **Chunked-upload lookups** (`web/nextcloud/chunk_store.rs`): the
   storages a user's upload directories may live on are filtered in SQL
   (`id IN (…)` from `ContentAccess`), loaded once per request and passed
   to `find` and `pending_others`. `ContentAccess` itself is loaded once
   per request and passed to both the virtual-root mounts
   (`vroot::mounts`, the `Destination` check) and the storage lookup —
   `MKCOL` (and a chunk `PUT`, the assembling `MOVE`) loaded it twice.

Validated by: `tests/integration/s3_location_lock_integration.rs` (a
location change waits for a write in flight and then refuses — the file is
there; a REST write waits for a location change in flight and is then
refused with 409, no row, no object, its staged upload aborted; writes
never wait for each other on the row; an update that keeps the location
waits for a write too), `storage_write_lock_integration.rs` (every write
method — put, put_new, mkdir, rename, copy, remove on both backends,
reconcile_path, forget, reconcile_rename and the re-hash on a local one —
waits for a held `FOR UPDATE` and is refused with `StorageMoved` once the
location changed), `s3_overwrite_integration.rs::startup_recovery_skips_a_failing_object_and_ignores_markers`
(a failing object skipped and retried at the next start, a marker key in
the set-aside root ignored, no marker written),
`::an_overwrite_of_empty_directories_sets_nothing_aside`, the lock-wait tests of `s3_overwrite_integration.rs` and
`s3_admin_integration.rs` on `pg_blocking_pids` (each on a pool of its
own, `common::locks::own_pool`, so a lock holder never waits for a
connection other suites keep),
`s3_overwrite_integration.rs::a_failed_restore_is_recovered_at_the_next_start`
(a real overwriting move whose restore fails keeps the set-aside copy;
recovery restores it, the empty subdirectories stay rows without a
marker), `s3_storage_integration.rs::folders_are_rows_only_and_stray_markers_are_ignored`
and `::mkdir_writes_rows_only_and_a_file_in_the_way_is_refused` (an empty
folder lists and stats; copy, rename and remove of a subtree move only
file objects and write no marker; a stray marker is ignored),
`s3_doors_integration.rs` (an empty folder over REST, WebDAV `MKCOL`, the
Nextcloud `MKCOL` and FTP `MKD` is a row without a marker),
`storage_location_lock_integration.rs` (a local `path` change over REST
waits for a write in flight; a write during it is refused with 409;
deleting a storage waits for a write in flight), and the unit tests in
`storage/lock.rs` (only `StorageMoved` is recognised, not a bare
`ResourceBusy` or OS `EBUSY`), `web/dav/webdav.rs` (409 for a moved
storage on every door, 500 for `EBUSY`), `ftp/backend.rs` (450 vs. not)
and `s3/recover.rs`.
