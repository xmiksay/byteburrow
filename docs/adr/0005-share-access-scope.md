# 0005. Share access scope: entry-subtree, not storage-level

Status: Validated
Validated by: branch fix/security-critical — `tests/integration/path_safety_integration.rs` (share recipient on the generic REST routes `show`/`raw`/`list`/`index`/`update`/`remove`/`rename` with raw `..`, `%2e%2e`/`%2E%2E` and `%2F`-encoded traversal, NUL/control characters; share-by-id routes; WebDAV GET/PUT/DELETE/PROPFIND; COPY/MOVE with `..` in `Destination`; MOVE needs write on source and destination; cross-storage COPY/MOVE rejected), `tests/integration/storage_share_scope_integration.rs` (subtree scope, read-only shares), `tests/integration/share_traversal_integration.rs` (share-token routes), `src/web/safe_path.rs` and `src/web/dav/destination.rs` unit tests; #109 (content by hash) — `tests/integration/share_content_scope_integration.rs` (photos, faces, contact counts, meta per share subtree; symlinks leaving a share; `%`/`_` in roots; expired and vanished roots), `tests/integration/share_content_write_integration.rs` (face and tag changes need a writable share; unseen faces 404; tokens reach no photo/face/contact/meta), `src/web/access/tests.rs` and `src/storage/read_tests.rs` unit tests
Date: 2026-07-23

## Context

A share (`shared` table) targets a single `entry` by `path_id`, but the
access derived from a share used to be applied at **storage** granularity and
disagreed with itself depending on which door a request came through (issue
#33 / G2):

- `require_storage_access` (via `has_share_for_storage`) granted access to the
  *whole* storage for anyone holding a share on *any* entry in it — so sharing
  one nested file unlocked the entire storage tree through the generic
  `/api/storage/:id/...` endpoints. This was also the security escalation
  tracked as issue #9 / A6.
- Share-scoped browsing (`get_share_context` → `verify_share_access`) was
  entry/subtree scoped: a request rooted at the shared entry could only reach
  that entry and its descendants.

Two contradictory notions of "what a share grants" lived in one codebase. The
effective scope was ambiguous and, on the storage path, over-broad. G2 is the
work-item to pick one model and make every access path obey it; the code fix
for the over-broad grant landed with A6 (commit `f9b91a2`). This ADR records
the model that fix committed to, so it is not re-litigated later.

## Decision

**A share grants access to the shared entry's subtree only** — the shared
entry itself and everything at or below its path. Nothing else in the storage
is reachable through a share. Three authorization surfaces enforce this, each
matched to what it exposes:

1. **Content — `require_storage_path_access` /
   `require_storage_path_write_access`** (`src/web/authz.rs`). The check that
   guards every endpoint that reads or mutates content at a concrete path
   (REST storage handlers, the Kodi directory index, and the
   WebDAV/CalDAV/CardDAV gateways). Admins and the storage's default
   owner/group get the whole storage; a share holder passes **only** when the
   requested path equals or descends from a shared entry's path
   (`has_share_for_path` over the path's ancestor prefixes). The write variant
   additionally requires the share's `can_write` flag. This is the
   subtree-scope enforcement point.

2. **Direct share browsing — `get_share_context` → `verify_share_access`**
   (`src/web/storage.rs`). Access to a share by numeric id (authorized to the
   share's `user_ids`/`group_ids` recipients) or by token (public link). These
   requests are rooted at the shared entry, so they are subtree-scoped by
   construction.

3. **Storage metadata — `require_storage_access`** (`src/web/authz.rs`). A
   deliberately retained, narrower exception. It gates only the two endpoints
   that expose storage *metadata* and no content: `GET /api/storage/:id`
   (`get_storage_handler`) and `GET /api/storage` (`list_storages_handler`).
   Holding a share on any entry in a storage lets the recipient see that the
   storage exists and its name/path, because they need it in their storage
   list to navigate to the subtree they were granted. `require_storage_access`
   must **never** guard a content-bearing or mutating endpoint — those use the
   path-scoped checks in (1).

The invariant, stated once: **share ⇒ subtree of the shared entry, for
content. Storage-level visibility from a share is limited to non-content
metadata.**

## Consequences

- One unambiguous answer to "what does a share grant": the shared entry's
  subtree. The A6 escalation (one shared file → whole storage) is closed, and
  the three access paths no longer disagree.
- The split is enforced by *which helper a handler calls*, not by a flag, so
  the rule for reviewers and new endpoints is mechanical: content or mutation
  → `require_storage_path_access` / `require_storage_path_write_access`; bare
  storage metadata → `require_storage_access`. Reaching for
  `require_storage_access` on anything that serves bytes is the bug to catch in
  review.
- We deliberately keep a small, documented storage-metadata leak (existence +
  name/path) to a share recipient rather than hiding the parent storage
  entirely. Fully hiding it would force share recipients to reach their
  subtree only through share links, which is more restrictive than intended.
  If that leak is ever judged unacceptable, it is a follow-up that supersedes
  this ADR, not a silent change.
- Regression coverage lives in `tests/integration/storage_share_scope_integration.rs`
  (shares scoped to subtree; read-only shares denied write via the generic
  endpoints).

## Review — 2026-12

The model (share ⇒ subtree of the shared entry) is the right design and stays.
**The enforcement does not fully hold:**

- `require_storage_path_access` authorizes the **raw** request path.
  `path_prefixes` (`src/web/authz.rs`) does not collapse `..`, and
  `resolve_safe_path` only confines to the *storage* root. A share recipient of
  `shared/` can therefore reach `shared/../private/x` through the generic
  `/api/storage/:id/...` routes. `tests/integration/share_traversal_integration.rs` covers
  only the share-token routes, which normalize via `normalize_lexical`.
- WebDAV MOVE authorizes only **read** on the source
  (`src/web/dav/methods.rs`), so content can be moved out of a read-only share.

Required for this ADR to count as validated: paths are validated once at the
request boundary (any `.`/`..` segment, NUL or control character → 400) so no
authz helper ever sees an unnormalized path; MOVE requires write on source and
destination; regression tests on the generic REST routes and every DAV verb.

**Resolved (2026-12-27, branch fix/security-critical):** `src/web/safe_path.rs`
rejects `.`/`..` segments, NUL and control characters — after
percent-decoding, in the path and the DAV `Destination` header — with 400 as a
layer on the storage and DAV routers, before `Auth` or any handler; the path
authz helpers re-validate their input. WebDAV MOVE requires write on source
and destination, cross-storage COPY/MOVE is rejected, and `Destination` is
percent-decoded (`src/web/dav/destination.rs`). Status moved to Validated.

**Amended by ADR 0016 (#90):** surface 2 is no longer a route family. The
share-by-id routes are gone — recipients reach their subtree through the
storage routes and surface 1 (`require_storage_path_access`) — and a public
token is an auth scope (`src/web/scope.rs`): `/api/share/…` with the
`X-Share-Token` header and `/s/{token}/…`, joined under the share root after
`safe_path` validation, and the joined path must also *resolve* (following
symlinks) inside the canonical share root (`Storage::resolves_within`), so a
symlink inside the share pointing elsewhere in the storage does not widen
it. The same resolve check applies to surface 1 when a logged-in caller's
access comes only from a share (`storage_path_access` → `PathAccess::Share`,
`src/web/authz.rs`): REST, the index and every DAV verb, and every listing
(index, JSON entries, PROPFIND) lists only within the share root. An expired
share grants its recipients nothing. The token identifies
the share (a capability link stored plain, ADR 0016), not a secret. The
regression tests above were retargeted to the new routes (`?path=` queries,
bodies, `/api/share/…`, `/s/…`).

**Amended (#109): content reached by hash obeys the subtree too.** Photos,
faces, `meta` and thumbnails are addressed by content hash, not path, and
used to be visible to anyone with a share *anywhere* in the storage
(`accessible_storage_ids` added the whole storage) — sharing `docs/a.pdf`
showed every photo and face in it. Now a hash is reachable iff some `entry`
row carrying it is: in a storage the caller reaches whole (admin, owner,
default-group member — unchanged), or under the root of one of their
unexpired shares (as a user or group recipient). One helper,
`web::access::ContentAccess`, turns that into SQL (a path-prefix match of
`entry.path` on the share roots, `%`/`_` escaped, bound as arrays) used by the
photo listing, the face listing (still paginated in SQL), `meta/{hash}`
and the face mutations (thumbnails left this rule in #119: they are public
by content hash, `GET /thumbnail/{hash}/{size}` — ADR 0010 decision 8). Entry rows carry real storage
paths, but a symlink inside a share is indexed at its own path with its
target's content: as for paths (`Storage::resolves_within`), an entry reached
only through a share must also resolve inside the share root, so a symlink
leaving the share does not make its target's photo or faces visible. The
face list counts its `total` by the SQL rule and drops such an item from its
page: a page may be short (even empty), and `total` may include faces
reachable only through a symlink leaving the share; likewise the cluster
list (#120) counts a cluster's `size` and `revision` by the SQL rule, so such a
cluster may be listed with its size but no sample faces. That check needs the
filesystem, so it cannot move into SQL. Contact face counts are computed in
SQL by the same rule; the contact list itself stays global. A non-admin gets
404 for a face they do not see, the same as for a missing id. Each share root
is resolved once per request; a root gone from disk reaches nothing.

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

## Note (2026-12-28): UUID ids

Since #93 every row id is a UUIDv7, so "access to a share by numeric id"
above is access by its UUID; the scope rules are unchanged.
