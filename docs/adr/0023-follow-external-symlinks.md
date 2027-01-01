# 0023. Storage option: follow symlinks that leave the storage root

Status: Validated
Validated by: #103 — `tests/integration/external_symlink_integration.rs`
(`off_refuses_an_outside_symlink_on_every_door`: raw, index, DAV GET/PUT/
MKCOL/PROPFIND, REST mkdir and rename, a share link, hashing and scan refuse
or drop the link, and nothing is created behind it — missing ancestors
included; `on_serves_and_writes_through_an_outside_symlink_over_rest_and_dav`;
`toggling_the_flag_takes_effect_and_s3_is_refused`: admin-only, effective on
the next request, 422 for S3 on create and update),
`tests/integration/external_symlink_scan_integration.rs`
(`a_symlink_cycle_does_not_hang_a_scan`,
`deleting_or_moving_the_link_keeps_the_target`,
`a_share_recipient_is_bounded_by_the_storage_path`), unit tests
`storage::bound::tests::following_storages_bound_shares_by_storage_path`,
`storage::read::tests::following_storages_read_and_list_through_external_symlinks`,
`storage::scan::tests::descends_each_external_directory_target_once`,
`storage::tests::check_creatable_judges_the_deepest_existing_ancestor`,
`cli::tests::storage_follow_symlinks_flag_and_switch_parse`.
Date: 2027-01-01

## Context

A local storage is a directory on the server (ADR 0015). Every request-driven
path is resolved canonically and must stay inside the storage root
(`Storage::resolve_safe_path`, ADR 0005), so a symlink whose target lies
outside the root is refused on every door — raw downloads, the browsable
index, DAV, share links, hashing, scan — and a listing drops it.

Some installations want the opposite for one storage: a storage root that
gathers other directories of the server by symlinks (a disk mounted
elsewhere, a media folder owned by another service), read and written like
any other folder. That must stay an explicit, per-storage choice of an admin:
with it, everything the server process can read and write is reachable
through the storage.

## Decision

1. **A per-storage boolean `follow_external_symlinks`**, default `false`,
   column of `storage` (migration `m20270101_000013_storage_follow_symlinks`,
   with `ck_storage_follow_local`: never set on an S3 storage). Only an admin
   sets it: `POST`/`PUT /api/storage` (`follow_external_symlinks`), `byteburrow
   storage add --follow-external-symlinks`, `byteburrow storage
   follow-symlinks <storage> on|off`, and the SPA's storage form, which warns
   that enabling it exposes everything the server user can read and write.
   The flag is read from the storage row on every request, so a change takes
   effect on the next one.
2. **Local backend only.** A bucket has no symlinks: the flag on an S3
   storage is refused with 422 (create and update; the CLI refuses it too).
3. **Off** is the behaviour of ADR 0005: a symlink resolving outside the root
   is refused everywhere (`PermissionDenied` from `resolve_safe_path`) and
   hidden from listings. A path about to be created is checked *before*
   anything is made (`Storage::check_creatable`: its deepest existing
   ancestor must resolve inside the root), so an upload, `mkdir`, rename or
   copy below an outside symlink creates nothing behind it.
4. **On**, a symlink may point anywhere the server process can reach, and
   content behind it is an ordinary part of the storage, **read and write**:
   list, read, upload, mkdir, rename, copy and delete inside the target, over
   every door (REST, index, DAV, share links, Nextcloud, DLNA, hashing and the
   workers' content reads). `resolve_in` simply skips the containment check;
   nothing else in the read or write path changes.
5. **Authorization stays path-based on the storage path** (ADR 0005, ADR
   0016). Owners, default-group members and admins reach the whole storage as
   before. A share — recipient or token — covers the paths under its root's
   *storage path*: `Storage::resolves_within`/`resolves_under` compare storage
   paths (as for S3) instead of resolved ones, and a listing no longer hides a
   symlink by where it resolves. A share root must still exist (else 404).
   The same target reached under another storage path stays outside the
   share. A consequence: in such a storage a symlink inside a share leading
   elsewhere in the storage is part of the share too — its content is behind
   the share's path.
6. **The link, not the target.** `DELETE` and `MOVE` (REST, DAV) of the link
   path remove or move the symlink itself — `remove` looks at the entry with
   `symlink_metadata` and `rename` works on the link — never the target
   directory; the rows under the link path go with it.
7. **Bounded traversal.** A listing is one directory, never recursive. The
   scan descends a symlinked directory only when it leads outside the root
   (one inside the root is scanned at its own path, as before), and each
   canonical target at most once per scan: a cycle — or a second link to a
   target already walked — is skipped and logged (`Scan: symlink target
   already walked`). The filesystem is finite, so the walk always ends. A
   copy never follows symlinks below its source (ADR 0011).
8. **inotify does not follow symlinks** (`notify::Config::with_follow_symlinks
   (false)`): a recursive watch never enters a symlinked directory, so changes
   behind a followed external symlink are picked up by a scan only.
9. **Unchanged:** the router-boundary `safe_path` checks (`.`/`..` segments,
   control characters) apply as before, and FTP drops never traverse a
   symlink below their folder (ADR 0018), whatever the flag.

## Consequences

- An admin can graft other server directories into a storage without bind
  mounts, and users read and write them like any folder.
- Enabling the flag hands the storage's users — and everyone it is shared
  with — everything the server user can read and write (`/etc`, the
  database's files, other storages' roots), through any symlink they manage
  to create or find. That is why it is off by default, admin-only, local
  only and warned about in the UI; the server should run as an unprivileged
  user.
- Share confinement by resolution (a symlink inside a share leading elsewhere
  in the storage) is given up in such a storage: the storage path alone
  decides.
- Content behind an external symlink is kept current by scans, not by
  inotify; the same target under two links is indexed under the first one a
  scan walks.
