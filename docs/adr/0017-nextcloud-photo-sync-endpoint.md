# 0017. Nextcloud-compatible endpoint for mobile photo sync

Status: Proposed
Validated by: —
Date: 2026-12-27

## Context

Issue #1 wanted ByteBurrow to work with Nextcloud. What is actually wanted is
the **Nextcloud mobile app's photo auto-upload** pointing at ByteBurrow, i.e.
ByteBurrow acting as the *server*. ADR 0008 built the opposite (Nextcloud as a
remote storage) and is rejected.

The Nextcloud Android/iOS apps need a small, well-known surface: server
discovery, a login flow that yields an app password, a WebDAV files root and
chunked uploads for large videos. Everything else (Talk, sharing, activity,
apps) is unnecessary for photo sync.

## Decision

1. **Scope: photo/video auto-upload from the mobile app only.** Browsing in
   the app works as a side effect of WebDAV; no desktop client sync, no
   Nextcloud sharing, activity, notifications, trash or versions APIs.
2. **Implemented surface** (an access-method adapter over `Storage`, ADR 0015):
   - `GET /status.php` — `installed`, `version`, `productname`.
   - `GET /ocs/v2.php/cloud/capabilities` and `GET /ocs/v1.php/cloud/user`
     (also `/ocs/v2.php/…`) — the minimal capability set the app checks
     (DAV chunking v2) and the user's id/display name.
   - **Login Flow v2** (`POST /index.php/login/v2`, the browser page at
     `/login/v2/flow/{token}`, poll `POST /index.php/login/v2/poll`): the user
     logs in with the account password in the browser page, and the flow
     **issues a new app password (ADR 0014)** named after the device; the
     account password never reaches the app.
   - **WebDAV** at `/remote.php/dav/files/{user}/` (and the legacy
     `/remote.php/webdav/`) — PROPFIND (incl. `oc:` / `nc:` props the app
     requests: `oc:fileid`, `oc:permissions`, `oc:size`, `getetag`,
     quota), GET, PUT, MKCOL, MOVE, DELETE — the same DAV code as ADR 0005's
     gateway, mounted on the virtual root of decision 4.
   - **Chunked upload v2** at `/remote.php/dav/uploads/{user}/{id}/`: MKCOL,
     PUT numbered chunks, `MOVE .file` with `Destination` + `OC-Total-Length`.
     Chunks are **streamed to disk** in a temp directory on the target
     storage; assembly is a concatenating stream + rename through the single
     write path (ADR 0011), hashing while writing. No chunk is held in memory.
3. **Auth**: Basic with `{user}` + app password only (the app always sends
   it); account passwords are refused on this surface.
4. **Virtual root.** `/remote.php/dav/files/{user}/` lists every storage the
   user can access (own, group, admin-granted; share recipients see the
   shared subtree) as a top-level folder named after the storage (names made
   unique and path-safe; the mapping is stable). The root itself is
   read-only: PUT/MKCOL/MOVE/DELETE at the top level → 403. Everything below a
   storage folder is that storage, with the usual ADR 0005 authorization.
   *Amended 2026-12-29, approved by the user:* `MKCOL` of a top-level folder
   that **exists** is 405 ("already exists", RFC 4918's answer for an
   existing collection) — the app creates every segment of its upload path
   with `MKCOL` and takes 405 as "exists, go on", while a 403 would abort
   the upload. Nothing is created, so the root stays read-only; every other
   write at the top level (incl. `MKCOL` of a folder that does not exist)
   stays 403.
   The app's upload folder must therefore be chosen once inside a storage
   (e.g. `/Family/Photos`); the default `/InstantUpload` fails with a clear
   403 and the setup docs say so. No per-user configuration.
5. Stale chunk directories are purged after 24 h.

## To validate in code before accepting

- The current Nextcloud Android and iOS apps complete login, show the root and
  auto-upload a photo and a > 1 GB video (chunked) into a folder chosen
  inside a storage, against a test instance; writing to the virtual root is
  refused.
- Peak RSS on the router stays flat during a chunked upload.
- A revoked app password stops the app on the next request.

## Implementation (#95)

Status stays **Proposed**: the code and its integration tests are in, but
validation awaits the manual phone test of [docs/nextcloud-app.md](../nextcloud-app.md)
(the "To validate" list above). Android only for now — the iOS app
(different `User-Agent`, possibly other PROPFIND properties and chunk
sizes) is checked once Android is validated. Check in particular whether
it sends `Destination` with the chunk upload's `MKCOL`: ByteBurrow needs
it there to place the upload directory on the target storage and answers
400 without it (the Android app sends it).

- **Module** `src/web/nextcloud/`, merged at the server root: `ocs.rs`
  (`/status.php`, `/ocs/{v1,v2}.php/cloud/{capabilities,user}` — JSON for
  `format=json` or `Accept: application/json`, OCS XML otherwise; reports
  version 30.0.0 with `files.bigfilechunking`; `POST /index.php/core/wipe/check`
  answers 404; `GET`/`HEAD /index.php/204`, the app's connectivity check,
  answers an empty 204 without auth — anything else reads as a captive
  portal and holds the uploads back), `auth.rs`, `login_flow.rs` + `login_page.rs`, `vroot.rs` +
  `files.rs`, `chunked.rs` + `chunk_dir.rs`. Any other path under
  `/ocs/` the app probes (notifications, user status, `cloud/users/…`) is
  an OCS "not found" (status code 998, HTTP 404) in the requested format,
  and any other path under `/remote.php/` or `/index.php/` a JSON 404 —
  never the SPA's HTML.
- **No forked DAV code.** The WebDAV handlers now run on a `DavMount`
  (`src/web/dav/mount.rs`): a storage, or a subtree of it, mounted at a URL
  path. The `/dav/storage/{id}` gateway is one mount; each top-level folder
  of the virtual root is another (`dav::dispatch_mount`). The mount renders
  hrefs and resolves `Destination` (a destination at the top level → 403,
  in another top-level folder → 400). On the Nextcloud mount PROPFIND also
  answers `oc:fileid`, `oc:id`, `oc:permissions`, `oc:size`, `oc:favorite`,
  `oc:share-types`, `nc:has-preview`, `nc:is-encrypted` and the quota
  properties when asked by name (`dav/nc_props.rs`), uploads return
  `OC-ETag` / `OC-FileId`, and every explicitly requested property the
  resource lacks gets a `404` propstat (both mounts, RFC 4918 §9.1).
  **Gateway change:** the `/dav/storage/{id}` gateway (WebDAV, CalDAV,
  CardDAV) now answers those 404 propstats too, and a `DAV:` property is
  matched by namespace — a prop with no namespace counts as `DAV:`
  (lenient clients), a same-named prop in another namespace is not served
  but reported missing — so a property is either served or 404, never both.
  `oc:permissions` of a listed child directory is computed for that
  directory when its parent is not writable (a writable share nested in a
  read-only one, both collapsed into one top-level folder): such a child is
  itself a writable share root, so the caller's writable share roots in
  the storage are loaded once per listing (`authz::write_roots`) and
  matched in memory.
  `oc:fileid` is a 53-bit number derived from (storage id, path) — the app
  parses it as an integer and a file may have no row yet; a rename changes
  it. CalDAV/CardDAV (`REPORT`, `MKCALENDAR`) stay gateway-only.
- **Auth** (`auth.rs`): Basic with the username + an app password only; an
  account password is refused with 401 and counted in the ADR 0013
  failure buckets, a full bucket gives 429. App passwords are looked up per
  request, so a revoked one fails on the next request. `{user}` in a URL
  must be the authenticated user (403).
- **Virtual root** (`vroot.rs`): storages reached whole (owner, default
  group; admin: all) are folders named after the storage; a storage reached
  only through shares contributes one folder per outermost received share
  root, always named `Storage (folder)` — also when it is the only one, so
  sharing a second folder of that storage later renames nothing. Names are
  made path-safe (`/`, `\`, control characters → `_`) and unique (` (2)`,
  …) in the stable order storage name, id, root path. The mapping is
  stable while the storages and share roots keep their names; **renaming a
  storage or a shared folder renames its top-level folder** (and can shift
  a ` (2)` suffix), and a share recipient later given the whole storage
  sees it as `Storage` instead — the phone's upload folder must then be
  picked again. `PUT`, `MKCOL`, `MOVE`, `DELETE`, `LOCK`, `PROPPATCH` at the
  top level — and a write into a top-level folder that does not exist,
  like the app's default `/InstantUpload` — are 403 with a message saying
  to pick a folder inside a storage; `MKCOL` of a top-level folder that
  exists is 405 ("already exists", like any collection), as decision 4's
  2026-12-29 amendment records.
- **Login Flow v2**: pending logins live in memory (`LoginFlows`: 20-minute
  TTL, at most 256, starts limited to 10 per client network and minute — an
  IPv4 address, an IPv6 /64 —, at most 3 flows still at the sign-in step
  per network, a new one evicting that network's oldest; at most 3 flows
  past the sign-in step per user, signing in another evicting that user's
  oldest, so one account cannot fill the store with flows that are never
  evicted otherwise; a full store
  evicts the oldest flow still at the sign-in step and refuses (503) only
  when every flow is past it, so a few clients cannot lock everyone out);
  the poll
  token is kept as its SHA-256 and compared in constant time; the poll
  that sees the grant removes the flow and **creates the app password
  then**, named after the init request's `User-Agent` (control characters
  dropped, whitespace collapsed, 100 characters), so no credential sits in
  memory. A lost poll response therefore leaves an app password the app
  never received; it is listed under *App passwords* and can be revoked.
  The browser page (`templates/login_flow.html`, `/base.css`, no
  cookie, no script, autoescaped) posts back to itself with a per-flow
  nonce that rotates at each step: sign-in → confirm "Grant access to
  <device>" → grant / cancel. Login Flow v2 lets whoever starts a flow
  name the device and receive the app password, so a link sent to a
  victim could phish a grant; the pages therefore show the IP address the
  flow was started from and how long ago, and the confirm page says to
  grant only a request one started oneself; only the browser that signed in sees the grant nonce,
  and `GET` of the URL never continues an authenticated flow. The sign-in
  is a `LoginStep` (today `AccountPassword`, verified by ADR 0013's
  `basic::authenticate` with its failure limits) — the seam where an
  external IdP (OIDC) will be added as another step.
- **Chunked upload v2** (`chunked.rs`, `chunk_dir.rs`): the app sends the
  final `Destination` with `MKCOL`, every chunk `PUT` and the `MOVE` (a
  chunk `PUT` whose upload directory lies on another storage than its
  `Destination`, or that has none, still needs write access somewhere in
  the storage holding the upload, so a revoked writable share stops
  filling the disk at once — 403), so
  the upload directory is created **in the root of the target storage**
  (`.byteburrow-upload-nc-{user id}-{upload id}`, a temp name the
  reconcilers skip and listings hide) and chunks never touch memory or a
  RAM-backed `/tmp`; an `MKCOL` without `Destination` is a 400. The upload
  directory is no entry of the storage: `Storage`'s path resolution — the
  choke point of every read (stat, ranged read, listing, copy source) — and
  `Storage::remove` answer `NotFound` for any temp name, so no other door
  (REST, WebDAV, share links) reads or deletes it, not even for a user with
  the whole storage. Chunks
  (numbers 1..=10000 as Nextcloud allows, zero-padded to at most 10
  digits — a chunk re-sent under another spelling of its number,
  `1` for `000001`, replaces the first, so it is never assembled twice —;
  a chunk `PUT` that would make an upload hold more than 10000 chunks is
  507; upload ids `[A-Za-z0-9_-]{1,100}`) stream to a dot-named
  part file renamed into place, so `PROPFIND` (the app's resume check) only
  lists complete chunks; a part file is removed by a drop guard when the
  chunk write fails or the connection drops mid-chunk. `OC-Total-Length`
  over `MAX_UPLOAD_BYTES` is a 413 at once, and so is a chunk that would
  push the stored total over it (checked against a snapshot of the stored
  chunks, so concurrent chunk `PUT`s of one upload may together exceed it
  — accepted: only disk until the sweep, and the assembly refuses the
  total). A user may have at most 8 uploads pending
  (`chunk_dir::MAX_PENDING`, across storages): a further `MKCOL` is 507
  until one is assembled, cancelled (`DELETE`) or swept, which bounds the
  disk pending chunks can fill (counted before the create, so concurrent
  `MKCOL`s may slip a few past it — likewise accepted; each `MKCOL` reads
  every storage root to count them and to find a restarted upload elsewhere,
  also accepted for now: storages are few and `MKCOL` comes once per
  upload). `MOVE .file` requires `OC-Total-Length`
  (from the `MOVE` or recorded from the chunks; without it a gap in the
  chunk numbering would go unseen), compares it with the chunks' total —
  400 on a mismatch — and streams the concatenated chunks (64 KiB reads)
  into `Storage::put`, hashed while writing; the stream fails unless it
  holds exactly that total, so a chunk replaced during the assembly makes
  it a 400 with nothing committed. Then the directory is removed.
  Assembly needs free space for the chunks plus the assembled file (about
  twice the file size) until the chunks are removed. One copy of the bytes (chunks →
  file), no buffering. `X-OC-MTime` is ignored: the file keeps its upload
  time (photo dates come from EXIF).
- **Stale chunks**: an upload directory untouched for 24 h is removed by
  `chunk_dir::sweep_stale` (run in the background once at `serve` startup
  and at most hourly, triggered by `MKCOL`) and by the storage scan's temp
  sweep. An `MKCOL` that finds its upload directory (the app resuming)
  refreshes its mtime before the sweep starts, so a resume after 24 h keeps
  its chunks.

Validated by (once the phone test passes):
`tests/integration/nextcloud_integration.rs` (the app's request sequence),
`tests/integration/nextcloud_limits_integration.rs` (chunk number range,
upload directories unreachable through REST/WebDAV, failed Basic attempts
ending in 429),
`tests/integration/nextcloud_access_integration.rs` (read-only root,
account / revoked / foreign app passwords, `{user}` mismatch, share
recipients, nested writable shares, total-length checks, the pending
upload cap, the escaped device name, stale sweep, a resumed upload
outliving it, chunks of a revoked share with a Destination elsewhere), unit
tests in `src/web/nextcloud/` (`chunk_dir_tests.rs`: the bounded assembly
stream, its length check, the dropped chunk write, re-spelled chunk
numbers, the 10000-chunk cap, `touch`; `login_flow_tests.rs`: the per-network and per-user caps) and `src/web/dav/mount_tests.rs`.

## Consequences

- ByteBurrow speaks a second, Nextcloud-flavoured DAV dialect; it reuses the
  DAV implementation but must track what the apps actually request — an app
  update can break it, so the smoke test above is the contract.
- Login Flow v2 adds a short-lived pending-login table (or in-memory map with
  TTL) and one browser page.
- No Nextcloud server code or data model is emulated beyond this list.
