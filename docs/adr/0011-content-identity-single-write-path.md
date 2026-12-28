# 0011. Content identity by hash; single transactional write path

Status: Validated
Validated by: #89 — `tests/integration/write_path_integration.rs`
(`concurrent_writes_on_one_path_leave_one_row`: 16 parallel uploads, reconciles
and mkdirs on one path → one row; `directory_rename_keeps_shares_and_flags_on_children`
(REST) and `dav_move_keeps_the_share`: rows keep their ids, shares and the
notify flag survive a directory rename; `uploads_are_streamed_and_hashed_while_writing`:
a 6 MiB streamed body passes REST update and DAV PUT — beyond axum's 2 MiB
buffered limit and the DAV 4 MiB XML buffer — and is stored with its hash and no
re-hash task; `gc_removes_per_hash_data_only_with_the_last_reference`: copies carry
the hash, `meta`/`photo`/tasks go only with the last reference, by removal or
overwrite), `tests/integration/task_queue_integration.rs` (`failed_task_is_retried_after_backoff`,
`expired_lease_is_reclaimed_once_and_attempts_are_capped`,
`unchanged_rescan_does_not_read_the_file`: an unreadable but unchanged file
re-scans with nothing queued), `tests/integration/inotify_integration.rs`
(`external_changes_are_reconciled_and_renames_keep_ids`: real inotify — file and
directory renames paired, ids and the share kept; new file tracked after the
debounce; delete forgotten), `tests/integration/storage_hash_integration.rs`, and the unit
tests of `src/inotify/events.rs` (rename pairing, unpaired fallback, debounce,
`MOVE_SELF` delay), `src/storage/rows.rs` (`LIKE` escaping, mtime tolerance),
`src/storage/write.rs` (streamed hashing, upload cap), `src/storage/rename.rs`
(source/destination nesting) and `src/job/queue.rs` (backoff). The write path's
guard rails are in `tests/integration/write_path_safety_integration.rs` (no move/copy onto an
ancestor, plain renames never overwrite, copies skip symlinks, upload cap,
re-hash tasks and storage content collected on delete) and its ordering in
`tests/integration/write_path_ordering_integration.rs` (a stale row at a rename destination
does not strand the moved file or its share; a subtree remove racing puts under
it hits no deadlock; a re-scan keeps a failing re-hash task's attempts; a scan
racing renames keeps the moved rows); its edge cases in
`tests/integration/write_path_edge_integration.rs` (a write whose caller is dropped still
completes, dangling symlinks and vanished files are removable, an untracked
directory renamed is indexed with its subtree)
Date: 2026-12-27

## Context

The data model already treats the SHA-256 hash as content identity: `entry`
is one row per path with a nullable `hash`; `meta`, `photo`, `face_reference`
and thumbnails are keyed by hash with no FK to `entry`. This was never
recorded as a decision, and the code does not hold it together:

- No unique `(storage_id, path)` and no index on `parent_id`; concurrent jobs
  for one path both insert (`ensure_entry` is select-then-insert), and
  `meta`/`photo`/face writes race the same way. No transactions outside
  migrations.
- Each write door handles the DB differently: REST upload/rename/remove and
  DAV PUT/DELETE touch only the filesystem; DAV MOVE inserts a new row and
  orphans the old; inotify treats a rename as delete + create (re-hash, shares
  and `skip_plugins` lost), ignores directory renames for children, and its
  delete uses an unescaped `LIKE`. Remote storages have no inotify at all.
- The hash is persisted before classification, so a failed classification is
  never retried; old-hash data (rows, thumbnails) is never purged.
- Hashing happens in a separate full read by the job runner, after the write.

## Decision

1. **Hash = content identity; entry = location.** All per-content data is
   keyed by hash and shared by every entry with that hash. Dedup is a core
   property: per-content work runs once per hash (ADR 0010 `task(hash, kind)`).
2. **One write path.** Every mutation — from every access method of ADR 0015
   (REST incl. share-scoped calls (ADR 0016), the index, DAV/CalDAV/CardDAV,
   the Nextcloud endpoint (ADR 0017), FTP (ADR 0018), S3 export) and from
   inotify and scan — goes through `Storage` write methods (`put`, `rename`, `copy`,
   `remove`, `mkdir`) that change the backend **and** the `entry` rows in one
   DB transaction (subtree rename = one `UPDATE … path = new || substr(path…)`),
   then enqueue work. Handlers never write `entry` directly.
3. **Constraints carry the invariants**: unique `(storage_id, path)`, index on
   `parent_id`, unique `face_reference(hash, face_index)`; all inserts are
   `INSERT … ON CONFLICT`.
4. **Hash while writing.** Uploads (REST + DAV PUT) stream to a temp file in
   the target directory, computing SHA-256 on the fly, then `rename` into
   place; the hash is stored in the same transaction. No body is buffered in
   memory; the job runner re-hashes only files changed outside ByteBurrow
   (inotify close-write with debounce, scan by size+mtime).
5. **Processing state is separate from the hash**: completion is recorded per
   `(hash, kind)` (ADR 0010 `task`), so failures retry and a re-scan of an
   unchanged file is free.
6. **Garbage collection**: per-hash data and thumbnails are deleted when no
   entry references the hash any more, in the same transaction as the last
   entry's removal (thumbnail files after commit).

## To validate in code before accepting

- Concurrency test: N parallel writes/jobs on one path → one row.
- Rename of a directory with shares keeps share/flags on the children.
- Upload of a file larger than RAM on the router keeps RSS flat. (Validated
  structurally: the body is a stream written chunk by chunk, never collected;
  an RSS measurement on the Omnia is left to #92.)
- Failure in processing → retried; unchanged re-scan → no read of the file.

## Implementation notes (#89)

- `src/storage/write.rs` (put, mkdir, remove), `rename.rs` and `copy.rs` hold
  the write methods, `rows.rs` the row primitives (upserts, subtree
  move/delete, path locks), `gc.rs` the per-hash GC, `temp.rs` the in-flight
  temps, `reconcile.rs` the inotify/scan side, `hash.rs` the `hash` task; the
  queue is `src/job/queue.rs` (ADR 0010).
- Order inside a write transaction: every DB statement first, the filesystem
  operation last, right before commit — a failing statement leaves the disk
  untouched, a failing filesystem operation rolls the rows back. The
  transactional part runs on a spawned task (`Storage::detached`), so a
  dropped request future (client disconnect) cannot cancel it between the
  filesystem operation and the commit. (A commit failing after the
  filesystem operation, a crash in that window, or a partially failed tree
  removal is the remaining gap; the next scan reconciles it.)
- Lock order: ancestors top-down (`FOR KEY SHARE`, not written when present),
  then the target rows (`lock_path_row`; a rename/copy also locks its
  destination, two paths in path order), a subtree delete parent-first
  (`SELECT … ORDER BY path FOR UPDATE`), and the content hashes last, all of a
  transaction's at once in sorted order (`queue::lock_hashes`). Row locks are
  thus taken in one consistent order; an ancestor insert that loses a race to
  a concurrent delete retries.
- `forget` (a path vanished) re-checks the disk under the path's row lock, so
  a scan cannot drop a row a concurrent write just moved or created.
- A hash of content written by ByteBurrow is known at commit; only files
  changed outside it (inotify with a 1.5 s write debounce, scan by size +
  mtime) get a `hash` task, keyed by entry id so it survives renames.
- Content type (#119): detected **once, at write time**, by
  `storage::detect(name, first 64 bytes)` and stored in
  `entry.content_type` — by `put` (the header of the temp file), `copy`
  (each copy's own header under its new name), the `hash` task (the header
  it reads while re-hashing a scan/inotify change) and `rename` /
  `reconcile_rename` (re-read from the file only when the extension changed
  — the only part of the name `detect` reads; re-reading the bytes is
  simpler than storing their format family). Precedence: magic bytes
  naming one specific format win whatever the name; container families
  (TIFF → camera RAW, ISO-BMFF by `ftyp` brand, ZIP, OLE, RIFF, EBML) are
  refined by bytes, then by an extension belonging to the family, never
  contradicted by it; unrecognised bytes → extension (`mime_guess`), but
  only for a type without a signature (text, JSON, SVG, …) — every format
  with a signature always starts with it (classic and BigTIFF, RIFF/RIFX/
  RF64, …), so its absence proves the name wrong; PDF and MPEG audio, whose
  signature may follow leading bytes, are typed by name then; an ID3v2 tag
  is a container refined by an audio extension (FLAC, AAC, MP3); nothing →
  `application/octet-stream`. An empty header means an empty file, never
  "not read". **Stored type vs. display hint**: the stored type is strict
  (a name never claims a format with a signature — text named `x.jpg` is
  `application/octet-stream` and queues nothing). A file whose bytes were
  never read (no stored type: not indexed yet, re-hash pending, a
  pre-column row) is shown by readers — the JSON listing, the HTML/Kodi
  index, PROPFIND Depth 1 — with a name-only hint (`mime_guess` by
  extension, `foto.jpg` → `image/jpeg`) from `display_type(stored, name,
  kind)`, the only caller of the private `name_hint`; the hint is never
  stored and never used to queue tasks or assign workers. Listings, the read API's
  `Storage::stat_stored` (raw, index, `/s/`, DAV GET, worker content),
  PROPFIND and the
  thumbnail queueing read the stored value while the row's size + mtime
  match the disk; a file without a row, not hashed yet (`NULL`) or changed
  on disk with its re-hash pending gets the display hint in listings,
  while byte responses and PROPFIND's own resource (`stat_stored`) detect
  from its bytes. A hashed file without a type (indexed
  before the column existed) counts as changed for reconciliation, so the
  next scan or inotify event re-hashes and types it.
- GC and writers serialize per hash on a transaction-scoped advisory lock
  (`queue::lock_hash`): a collection never deletes the completion record of
  content a concurrent upload is adding — the upload's task is re-inserted
  after the collection commits.

## Consequences

- Every write door gets identical semantics; inotify becomes a reconciler for
  external changes instead of the primary sync mechanism.
- Phase 2 implements this for the local backend only (the Nextcloud backend
  is removed, ADR 0008 rejected). The `Storage` write methods stay
  object-store friendly so an S3 backend (ADR 0015) fits later; for S3,
  external changes need a scan.
- New access methods (ADR 0017, 0018) are adapters over these methods and
  never touch `entry` themselves.
- Handlers lose direct `entry` access — a large refactor of `web/storage.rs`
  and `dav/webdav.rs`, which also serves the 400-line split.
