# 0015. Target architecture: access methods, storage backends, external worker

Status: Proposed
Validated by: —
Date: 2026-12-27

## Context

ByteBurrow grew features faster than a shape: a remote Nextcloud storage
backend nobody needed (ADR 0008, rejected), in-process ML plugins that cannot
load on a static musl build (ADR 0006/0007), seven share twins of the storage
handlers, and write doors that each update the DB differently (ADR 0011
context). The deployment target is a Turris Omnia (ARMv7, 1–2 GB RAM, static
musl) serving a single user, a family or a very small company.

There are no deployments to keep compatible with, so the design is fixed
first and the code simplified to it before anything new is added.

## Decision

ByteBurrow is **one core** (on the router) with three layers:

1. **Access methods (clients)** — every one authenticates through the `Auth`
   extractor (session, account password with ADR 0013, app password with
   ADR 0014, or a share token) and reaches content only through the
   `Storage` write/read API (ADR 0011):

   | Access method | Purpose | ADR |
   |---|---|---|
   | Web SPA | management UI, browsing, sharing | 0016 |
   | Index (HTML / Kodi) | browsable directory listing; HTTP Basic with an app password **or** the web session cookie; public shares at `/s/{token}/` | 0016 |
   | WebDAV incl. CalDAV/CardDAV | desktop/phone file access, calendars, contacts | 0005, 0013 |
   | Nextcloud-compatible endpoint | **server** for the Nextcloud mobile app's photo auto-upload — not a storage | 0017 |
   | FTP | scan-to-FTP from a printer/scanner | 0018 |
   | S3 API | export a storage as an S3 bucket | later ADR |
   | UPnP/DLNA | media playback on TVs/players (flagged storages, read-only, LAN) | 0022 |

2. **Storage backends** — a storage is **local filesystem** or (later)
   **S3**. Nothing else; no WebDAV/Nextcloud backend. The `Storage` API is the
   only code that touches backend content and `entry` rows.
   Every access method reads content through that API, independent of the
   backend: `stat` (size, mtime, ETag, content type, file/directory) and a
   ranged byte stream. The index, raw downloads, DAV GET, public share links,
   the Nextcloud endpoint, FTP and worker content all serve local and S3
   storages the same way, with Range support. Backend-specific rules stay in
   the backend: the local one serves only regular files and refuses symlinks
   that leave the storage root unless the storage enables
   `follow_external_symlinks` (admin-only, off by default, #103, ADR 0023). Since #90 the
   web layer reads only through `Storage::stat` + `read_range` and one
   response builder (`src/web/content.rs`); no handler calls `ServeFile` or
   touches a local path.

3. **Processing** — an **external stateless worker** (ADR 0010) does
   expensive work (thumbnails, faces, colours, keywords). It **connects to
   core** and pulls tasks, so it may run on the same machine or on another
   host; core owns hashing, the tree, dedup, the durable queue and every
   decision that needs context (e.g. which person a face is, ADR 0020).

**Communication**: the core is the only component clients talk to. The
worker connects to the core (pull, ADR 0010); the core connects to
PostgreSQL with `pgvector` (ADR 0019) over `DATABASE_URL`. Where each runs is
a deployment choice, not part of the design.

Delivery order (`docs/roadmap.md`): **phase 1** design (this set of ADRs),
**phase 2** simplify the current code to this shape (no new features),
**phase 3** extend (worker, Nextcloud endpoint, FTP, S3 backend, S3 export,
UPnP). Each step is its own branch and PR against `master`.

## Consequences

- One auth model and one write path for every protocol; a new access method
  is an adapter over `Storage`, not a new set of handlers with its own DB
  logic.
- Core stays small enough for the router: no image decoding, no ML, no
  `dlopen`, no blocking remote-storage client.
- Some current features disappear before their replacement exists (the
  Nextcloud backend, in-core classification); acceptable because nothing is
  deployed.
- S3 as a backend forces the `Storage` API to stay object-store friendly (no
  reliance on inotify or local paths outside the local backend).
