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

## Consequences

- ByteBurrow speaks a second, Nextcloud-flavoured DAV dialect; it reuses the
  DAV implementation but must track what the apps actually request — an app
  update can break it, so the smoke test above is the contract.
- Login Flow v2 adds a short-lived pending-login table (or in-memory map with
  TTL) and one browser page.
- No Nextcloud server code or data model is emulated beyond this list.
