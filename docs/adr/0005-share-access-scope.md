# 0005. Share access scope: entry-subtree, not storage-level

Status: Validated
Validated by: `tests/integration/path_safety_integration.rs` (share recipient on the REST storage routes with raw `..`, `%2e%2e`/`%2E%2E` and `%2F`-encoded traversal, NUL/control characters in `?path=` queries and bodies; WebDAV GET/PUT/DELETE/PROPFIND; COPY/MOVE with `..` in `Destination`; MOVE needs write on source and destination; cross-storage COPY/MOVE rejected), `tests/integration/storage_share_scope_integration.rs` (subtree scope, read-only shares), `tests/integration/share_traversal_integration.rs` (share-token routes `/api/share/…` and `/s/…`), `tests/integration/share_content_scope_integration.rs` (photos, faces, contact counts — also in a rename's answer —, meta per share subtree; symlinks leaving a share; `%`/`_` in roots; expired and vanished roots), `tests/integration/share_content_write_integration.rs` (face and tag changes need a writable share; unseen faces 404; tokens reach no photo/face/contact/meta; a photo's `can_write` matches the tag route at its path), `tests/integration/share_content_errors_integration.rs` (an I/O error on a share root or an entry is skipped in listings and a 500 for one item, a face confirmation and a cluster naming; EACCES on a root hides it, also from a share token; a present root reaches nothing outside it), `src/web/safe_path.rs`, `src/web/dav/destination.rs`, `src/web/access/tests.rs`, `src/web/access/resolve_tests.rs` (a failed root stays a 500 for `Fail` after a `Skip`; a writable entry preferred), `src/storage/bound_tests.rs` (EACCES on and below a root unreachable, ELOOP an error) and `src/storage/read_tests.rs` unit tests
Date: 2026-07-23

## Context

A share (`shared` table) targets a single `entry`, but the access derived from
a share was applied at **storage** granularity and disagreed with itself
depending on which door a request came through (issue #33 / G2): holding a
share on any entry unlocked the whole storage through the generic storage
routes (the escalation of issue #9 / A6), while share-scoped browsing was
subtree-scoped. Content addressed by hash (photos, faces, `meta`) was likewise
visible to anyone with a share anywhere in the storage — sharing `docs/a.pdf`
showed every photo and face in it. One model has to hold on every door.

## Decision

**A share grants access to the shared entry's subtree only** — the shared
entry itself and everything at or below its path. Nothing else in the storage
is reachable through a share. An expired share grants its recipients
nothing.

**Paths are validated once at the request boundary.** `src/web/safe_path.rs`
rejects `.`/`..` segments, NUL and control characters — after
percent-decoding, in the path, the `?path=` query and the DAV `Destination`
header — with 400 as a layer on the storage, share and DAV routers, before
`Auth` or any handler; body-borne paths are validated by `Scope` before
authorization, and the path authz helpers re-validate their input, so no
authz helper ever sees an unnormalized path. `Destination` is
percent-decoded (`src/web/dav/destination.rs`); WebDAV MOVE requires write on
source and destination, and cross-storage COPY/MOVE is rejected.

Three authorization surfaces enforce the subtree, each matched to what it
exposes:

1. **Content by path — `require_storage_path_access` /
   `require_storage_path_write_access`** (`storage_path_access`,
   `src/web/authz.rs`). Guards every endpoint that reads or mutates content
   at a concrete path: the REST storage routes, the browsable index and the
   WebDAV/CalDAV/CardDAV gateways. Admins and the storage's default
   owner/group get the whole storage; a logged-in share recipient (user or
   group) passes **only** when the requested path equals or descends from a
   shared entry's path, and the write variant additionally requires the
   share's `can_write`. When access comes only from a share
   (`PathAccess::Share`), the path must also *resolve* (following symlinks)
   inside the canonical share root (`Storage::resolves_within`), so a symlink
   inside the share pointing elsewhere in the storage does not widen it — in
   a storage following external symlinks (ADR 0023) the storage path alone
   decides; every listing (index, JSON entries, PROPFIND) lists only within
   the share root.
   A share root the server may not resolve (EACCES) or that leaves the
   storage grants nothing.
   Recipients find their shares in `/api/shares/with-me` and use the storage
   routes; there is no separate share-browsing route family.

2. **Public-link token — an auth scope** (`src/web/scope.rs`, ADR 0016):
   `/api/share/…` with the `X-Share-Token` header and `/s/{token}/…`. Paths
   are share-relative, joined under the share root after `safe_path`
   validation, and the joined path must resolve inside the canonical share
   root. The token identifies the share (a capability link stored plain,
   ADR 0016), not a secret.

3. **Storage metadata — `require_storage_access`** (`src/web/authz.rs`). A
   deliberately retained, narrower exception. It gates only the endpoints
   that expose storage *metadata* and no content (`GET /api/storage/{id}`,
   `GET /api/storage`). Holding a share on any entry in a storage lets the
   recipient see that the storage exists and its name and path, because they need it
   in their storage list to navigate to the subtree they were granted.
   `require_storage_access` must **never** guard a content-bearing or
   mutating endpoint — those use the path-scoped checks in (1).

**Content reached by hash obeys the subtree too.** Photos, faces and `meta`
are addressed by content hash, not path. A hash is reachable iff some `entry`
row carrying it is: in a storage the caller reaches whole (admin, owner,
default-group member), or under the root of one of their unexpired shares (as
a user or group recipient). One helper, `web::access::ContentAccess`, turns
that into SQL (a path-prefix match of `entry.path` on the share roots, `%`/`_`
escaped, bound as arrays) used by the photo listing, the face listing (still
paginated in SQL), `meta/{hash}` and the face mutations. Thumbnails are
outside this rule: public by content hash, `GET /thumbnail/{hash}/{size}`
(ADR 0010 decision 8). Entry rows carry real storage paths, but a symlink
inside a share is indexed at its own path with its target's content: as for
paths, an entry reached only through a share must also resolve inside the
share root, so a symlink leaving the share does not make its target's photo or
faces visible. That check needs the filesystem, so it cannot move into SQL:
the face list counts its `total` by the SQL rule and drops such an item from
its page — a page may be short (even empty), and `total` may include faces
reachable only through a symlink leaving the share; likewise the cluster list
(#120) counts a cluster's `size` and `revision` by the SQL rule, so such a
cluster may be listed with its size but no sample faces. Contact face counts
(`confirmed_faces`, `total_faces`) are computed in SQL by the same rule only,
and say so in their API docs: with a symlink leaving a share they are an upper
bound of what the face list shows; the contact list itself stays global, and
renaming a contact answers with its counts too. A non-admin gets 404 for a
face they do not see, the same as for a missing id, and 403 for one they see
but may not change (the write check runs first; the read check only tells a
denial's 403 from 404). Each photo in a listing carries `can_write` — whether
the caller may change its tags — and is shown at an entry they may change
when there is one, so the client shows tag controls to exactly the callers
the tag route lets through (writable-share recipients included; the face
controls stay an admin's in the UI).

**Resolving share roots** (`Storage::share_bound`, `resolves_under`,
`web::access::RootCache`): each share root is resolved once per request — the
canonical storage root and share root — and every entry below it is probed
against that. EACCES has one policy everywhere: what the server may not
resolve is unreachable (hidden), on the share root as below it. A root gone
from disk or leaving the storage reaches nothing too. A real I/O error (EIO,
ESTALE, ELOOP, …) depends on what is asked: a **single-item check** (meta, a
face mutation — naming a cluster included, so it never names only part of
the cluster) answers 500 — an outage must not read as a denial; a
**listing** (photos, faces, clusters) logs it and treats
that root, or that one entry, as unreachable, so one broken share does not
take the rest of the caller's library down.

Two kinds of sharing, deliberately different:

- **Public link / token** (`X-Share-Token`, `/s/{token}/`): the files and
  their bytes only. No photo, face, contact or meta API takes a token, so a
  token holder sees no faces and no contact names; tags are never changed
  through a token (ADR 0016).
- **Logged-in recipient**: inside the shared subtree, everything — photos,
  EXIF and place, tags, faces with contact names. A writable share
  (`can_write`) also lets them change tags and assign, confirm or unconfirm
  faces; a read-only share answers those with 403. Outside the subtree:
  nothing. Contacts stay global (creating, renaming, deleting them and the
  full re-match are admin-only); confirming a face adds it to the global
  exemplar pool, so a writable recipient's confirmation influences matching
  everywhere — accepted, like tags on the per-hash `meta` row.

The invariant, stated once: **share ⇒ subtree of the shared entry, for
content by path and by hash. Storage-level visibility from a share is limited
to non-content metadata.**

## Consequences

- One unambiguous answer to "what does a share grant": the shared entry's
  subtree, on every door.
- The split is enforced by *which helper a handler calls*, not by a flag, so
  the rule for reviewers and new endpoints is mechanical: content or mutation
  → `require_storage_path_access` / `require_storage_path_write_access`;
  content by hash → `ContentAccess`; bare storage metadata →
  `require_storage_access`. Reaching for `require_storage_access` on anything
  that serves bytes is the bug to catch in review.
- We deliberately keep a small, documented storage-metadata leak (existence +
  name/path) to a share recipient rather than hiding the parent storage entirely.
  Fully hiding it would force share recipients to reach their subtree only
  through share links, which is more restrictive than intended. If that leak
  is ever judged unacceptable, it is a new decision, not a silent change.
