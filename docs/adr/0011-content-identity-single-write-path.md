# 0011. Content identity by hash; single transactional write path

Status: Proposed
Validated by: —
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
- Upload of a file larger than RAM on the router keeps RSS flat.
- Failure in processing → retried; unchanged re-scan → no read of the file.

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
