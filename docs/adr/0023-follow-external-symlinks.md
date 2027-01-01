# 0023. Storage option: follow symlinks that leave the storage root

Status: Validated
Validated by: #103 — `tests/integration/external_symlink_integration.rs`
(`off_refuses_an_outside_symlink_on_every_door`: raw, index, DAV GET/PUT/
MKCOL/PROPFIND, REST mkdir and rename, a share link, hashing and scan refuse
or drop the link, and nothing is created behind it — missing ancestors
included; `on_serves_and_writes_through_an_outside_symlink_over_rest_and_dav`:
REST upload/mkdir/rename/delete, DAV PUT/MKCOL/PROPFIND/MOVE/DELETE inside
the target, a share link and hashing, `notify: true` behind the link refused;
`toggling_the_flag_takes_effect_and_s3_is_refused`: admin-only, effective on
the next request, 422 for S3 on create and update),
`tests/integration/external_symlink_scan_integration.rs`
(`a_symlink_cycle_does_not_hang_a_scan`: every link walked, cycles not,
a re-scan stable; `deleting_or_moving_the_link_keeps_the_target`,
`a_share_recipient_is_bounded_by_the_storage_path`),
`tests/integration/external_symlink_doors_integration.rs`
(`switching_off_drops_the_rows_and_content_behind_the_link`: on the update at
once, on the next scan after a switch in the row alone — rows, photo, face
and photo-search visibility gone, the target untouched;
`nextcloud_and_dav_copy_follow_the_flag`: Nextcloud WebDAV GET/PUT, DAV COPY
of the link and inside it; `an_ftp_drop_may_sit_behind_the_link_but_refuses_symlinks_below_it`;
`dlna_streams_media_behind_a_followed_link`),
`tests/integration/inotify_integration.rs`
(`a_notify_directory_outside_the_root_is_not_watched`),
unit tests
`storage::bound::tests::following_storages_bound_shares_by_storage_path`,
`storage::read::tests::following_storages_read_and_list_through_external_symlinks`,
`storage::scan::tests::descends_external_directory_targets_but_not_cycles`,
`storage::scan::tests::an_outside_path_is_marked_as_escaping_the_root`,
`storage::scan::tests::forget_escaping_pages_through_the_paths`,
`storage::tests::resolves_outside_root_judges_the_deepest_existing_ancestor`,
`web::dav::webdav::tests::a_cross_device_rename_is_502_over_dav_and_409_over_rest`,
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
   effect on the next one. Switching it **off** (the update and the CLI
   switch) drops the rows below every symlink that now resolves outside the
   root (`Storage::forget_escaping`, reading the storage's paths 500 per
   query in path order, keyset on `path`), with their content's photo,
   face, audio, video, meta and thumbnail data (GC, ADR 0011) — nothing
   indexed while it was on stays reachable through the photo, face, search
   or DLNA libraries; the target on disk is untouched. It runs after the
   update has committed: the flag already refuses every door, so a failure
   there is logged and the update still answers 200 with the storage. A
   scan does the same for a path that escapes (`reconcile_path` forgets it
   before refusing), so such a failure, or a switch written to the row by
   other means, is settled by the next scan. A request or scan in flight
   when the flag goes off resolved its paths under the old row and may
   still finish through a link — even index behind it after the cleanup
   ran; the rows it leaves are dropped by the next scan.
   The update also signals the inotify watcher to reload its storage
   snapshots; the CLI switch reaches a running server's watcher at its next
   periodic reload (15 s).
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
   nothing else in the read or write path changes. **One limit:** a rename is
   `rename(2)`, which cannot cross filesystems — between the storage root and
   a target on another mount, or between two such targets, it fails
   (`CrossesDevices`, checked by device before anything is replaced and
   from `EXDEV` itself, which bind mounts of one device still raise). It is
   never done as a copy and delete: REST answers 409 and DAV `MOVE` 502
   (RFC 4918 §9.9.4), with a message to copy, then delete the source.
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
   (one inside the root is scanned at its own path, as before) — every link
   to it, so each storage path behind a link gets its rows and its vanished
   children forgotten, whatever the walk order. It keeps the canonical
   targets of the links a path was reached through (its chain): a link whose
   target is the same as, or an ancestor of, a target on its chain or its own
   directory closes a cycle and is skipped and logged (`Scan: symlink
   cycle`). Links to the same targets nested in each other multiply the walk
   without a cycle, so one scan descends at most 1024 external links
   (`scan::MAX_FOLLOWED`; past it each is logged and skipped). The walk
   always ends. A copy never follows symlinks below its source (ADR 0011);
   a copy *of* a followed link copies its target's content.
8. **inotify does not follow symlinks** (`notify::Config::with_follow_symlinks
   (false)`): a recursive watch never enters a symlinked directory, so changes
   behind a followed external symlink are picked up by a scan only. notify
   dereferences a watch *root*, though, so a `notify` directory that is, or
   lies behind, such a link (`Storage::resolves_outside_root`: its canonical
   path leaves the canonical storage root) is not watched — the watcher skips
   it at every reload and logs it — and `POST …/entries` refuses `notify:
   true` for one (400).
9. **Unchanged:** the router-boundary `safe_path` checks (`.`/`..` segments,
   control characters) apply as before, and FTP drops never traverse a
   symlink below their folder (ADR 0018), whatever the flag. With the flag
   on, the drop folder itself may be, or lie behind, a symlink leading out of
   the root — content behind it is an ordinary part of the storage — so the
   FTP chroot can sit outside the storage root; symlinks below it are still
   refused.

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
  inotify; the same target under two links is indexed under both storage
  paths (shared content data by hash, one row per path).
- Switching the flag off costs one `lstat` per row of the storage (only
  symlinks are resolved), run in the update request, with at most 500 paths
  in memory at a time.
- Moving between the storage root and a target on another mount needs a
  copy and a delete by the client.
