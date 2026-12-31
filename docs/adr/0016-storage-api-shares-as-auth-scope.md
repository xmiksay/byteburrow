# 0016. Storage API with the path as a query; shares as an auth scope

Status: Validated
Validated by: one handler per
operation behind `Scope` (`src/web/scope.rs`, `entries.rs`; no `share_*`
handler remains): `tests/integration/share_token_integration.rs` (token holder sees
share-relative paths only, never the share's storage path; cannot leave the
share, also not through a symlink in it, or remove its root; listings carry no storage/entry/owner ids;
read-only vs writable tokens; no tag changes; recipients use the storage routes from
`with-me` and cannot remove or move the share root),
`tests/integration/share_recipient_symlink_integration.rs` (a recipient cannot follow a
symlink out of the share: raw, index listing and links, PUT, DAV GET/PUT/listing and a
calendar-query REPORT;
the owner still can), `tests/integration/share_confinement_integration.rs` (an expired
share grants its recipient nothing over REST and DAV; PROPFIND Depth 1 and
the JSON listing — recipient and token holder — stay inside the share, and
PROPFIND `Depth: infinity` on a collection is refused (403); relative links,
group shares, REST rename/create, DAV MOVE/COPY `Destination` and MKCOL
through a link are confined; default-group members are not),
`tests/integration/share_link_owner_integration.rs` (an app password never reads a
token; editing a share keeps its expiry; `/s/` `no-cache` on the index and a
304), `tests/integration/security_hardening_integration.rs` (token stored
plain; owners read the link back from every share read, `with-me` omits it), `tests/integration/path_safety_integration.rs` (ADR 0005
traversal in the URL path, `?path=` and bodies of the storage routes, on
`/api/share/…` and `/s/…`, every DAV verb), `tests/integration/storage_share_scope_integration.rs`,
`tests/integration/share_traversal_integration.rs`, `tests/integration/share_expiry_integration.rs`;
`tests/integration/public_link_integration.rs` (`/s/` directory index + file bytes, the
index hides upload temp files and ignored names, plain-text errors incl. the
limiter's 429, `Cache-Control: no-cache`);
`tests/integration/storage_api_integration.rs` (`#`, `?`, `%`, spaces round-trip through
JSON and raw routes; Range/ETag/If-Range/304/416; `?download=1`;
`Cache-Control: private, no-cache`, also on DAV GET in `tests/integration/dav_read_integration.rs`);
`tests/integration/storage_index_integration.rs` (app password or cookie, cookie index
GET-only, regular files only); `tests/integration/share_file_integration.rs` (file
shares: sub-paths 404 not 500, writable file share updated through
`PUT /api/share/raw`, HTML/SVG/RSS/XSL served under `CSP: sandbox`);
`tests/integration/rate_limit_integration.rs` (only failed token lookups count; more
valid-link requests in flight than the miss budget all pass, and the next one
too; a request cancelled mid-lookup leaves no trace),
`tests/integration/listing_scope_integration.rs` (owners see ignored names in the JSON
listing, PROPFIND and DAV GET, share-bounded callers in none of them nor the
HTML index — a recipient of a share at the storage root included; listing
through an in-share symlinked directory keeps the requested path; PROPFIND
hrefs percent-encoded, the storage root's `/dav/storage/{id}/` with one
slash, one `creationdate` at Depth 0 and 1, `Depth: infinity` → 403
`propfind-finite-depth` on a collection and Depth 0 on a file; an expired
share shows its recipient neither the index nor the storage),
`tests/integration/dav_href_integration.rs` (PROPPATCH and the CalDAV/CardDAV
`*-query`/`*-multiget` REPORTs name a file needing percent-encoding with the
PROPFIND href, a collection with its trailing `/`; a multiget resolves it
back — also an href a client cached unencoded — and answers an href outside
the mount with a 404 echoing it; a `*-query` of a missing collection or a
file is a 404),
`tests/integration/storage_access_integration.rs` (a share to one of the
caller's groups grants storage access, another group's or an expired one
does not; the `accessible_storages` condition agrees with
`require_storage_access`);
unit tests in `src/web/content.rs`,
`src/web/index.rs`, `src/web/scope.rs`, `src/web/dav/mount_tests.rs`,
`src/web/safe_path.rs`, `src/web/rate_limit.rs`, `src/storage/read_tests.rs` and `frontend/src/utils/url.test.ts`, `frontend/src/utils/shareExpiry.test.ts`
Date: 2026-12-27

Where the API carries a path is decided here (ADR 0004 defers to it); what a
share grants is ADR 0005's rule, which the token scope below enforces.

## Context

Every storage JSON route carries the file path after a verb segment
(`/api/storage/{id}/list/{*path}`, `…/rename/{*path}` …), and each of them has
a share twin under `/api/storage/share/{share_id}/…` that accepts either a
numeric share id or a public token. That is 11 storage patterns plus 14 share
patterns, 7 duplicated handlers (`src/web/storage.rs`) that have already
drifted (`share_update` does not trim slashes, `share_update_entry_tags` skips
`require_within_share`, repeated `contains("..")` checks), and root twins
(`/list`, `/list/`) because a wildcard cannot be empty.

Costs found in the analysis:

- Logged-in recipients already pass the generic routes through
  `has_share_for_path` (ADR 0005 surface 1); the share-by-id routes add only
  share-relative paths.
- OpenAPI `{path}` means one segment, so a generated client would encode `/`.
  Components build raw URLs by hand without encoding (`#`, `?`, `%` in names
  break).
- Bugs: Download buttons call a non-existent `/api/storage/{id}/download/…`;
  the public link from `ShareDialog` points at the JSON `list` endpoint.

Path-in-URL is genuinely useful only where the client cannot send anything
else: the browsable index (relative links, Kodi), raw file bytes (`<img>`,
`<video>`, Range, "Save as" file name), public share links and DAV.

## Decision

1. **JSON API takes the path as a query parameter**, encoded once with
   `URLSearchParams`; no verb segments, no root twins:

   | Operation | Route |
   |---|---|
   | list | GET `/api/storage/{id}/entries?path=` |
   | create | POST `/api/storage/{id}/entries` `{path, entry_type, notify}` |
   | rename | PATCH `/api/storage/{id}/entries?path=old` `{path: new}` |
   | remove | DELETE `/api/storage/{id}/entries?path=` |
   | tags | PUT `/api/storage/{id}/entries/tags?path=` |
   | hash | POST `/api/storage/{id}/hash?path=&mode=` |
   | shares of an entry | GET/POST `/api/storage/{id}/shares?path=` |
   | my shares, shared with me | GET `/api/shares`, `/api/shares/with-me` |
   | one share (its owner, login required) | GET/PUT/DELETE `/api/shares/{id}` |

2. **Raw bytes keep the path**: GET/PUT `/api/storage/{id}/raw/{*path}`
   (`?download=1` sets `Content-Disposition: attachment`).

3. **Shares are an auth scope, not a route family.** A `Scope` extractor
   resolves either *(principal, storage id)* or *(share token → share root,
   storage, permission)*. Handlers receive a scope that maps a share-relative
   path to a storage path and authorizes it (subtree + read/write, ADR 0005);
   the same handler serves owners, recipients and token holders. For token
   holders paths stay share-relative, so the share's location in the storage
   is never revealed. JSON calls with a token use `/api/share/…` with the
   token in the **`X-Share-Token` header** (no cookie, so no CSRF surface):
   GET `/api/share` (info), GET `/api/share/entries?path=`, GET/PUT
   `/api/share/raw/{*path}`, and the entry mutations for writable shares.
4. **No share-by-id browsing routes.** `with-me` returns the storage id and
   root path; recipients use the `/api/storage/{sid}/…` routes.
   `/api/shares/{id}` is share management for the entry's owner only.
5. **Path-in-URL remains** for: the index GET `/api/storage/{id}/index[/{*path}]`,
   public links GET `/s/{token}/[{*path}]` (HTML index or file bytes,
   rate-limited) and `/dav/…` (RFC 4918). `/s/{token}/` is the **plain
   server-rendered HTML index** — the same renderer as the storage index,
   relative links, no JavaScript (Kodi, wget) — and it links the base
   stylesheet the SPA shares (`/base.css`). A SPA view of public shares
   follows on its own URL (#107), built on the `/api/share/…` JSON API.
6. **Index auth**: Basic with an app password **or** the web session cookie
   (ADR 0015); a cookie-authenticated index is GET-only.
7. Every path — query, wildcard or body — passes `safe_path` (ADR 0005)
   before authorization.
8. **The share token is a share identifier, not a secret**:
   a capability link the owner hands out and can revoke at any time. It is
   stored plain (`shared.token`, unique, plain equality lookup — the keyed
   hash of ADR 0009 is for session tokens and app passwords), returned to
   the entry's owner on every share read so the link can be copied at any
   time (recipients see only `has_public_link`; an app password gets
   `token: null` — ADR 0014 decision 6), and it may appear in request logs.
   Its 122 random bits keep it unguessable; token access is rate-limited
   against guessing and router load.
9. There are no entry-id routes (`/api/entries/{id}`); they may follow for
   entry-keyed metadata (tags, hash).

## To validate in code before accepting

- One handler per operation; no `share_*` handler twin.
- ADR 0005's traversal and scope tests pass on these routes, including a
  token holder never seeing the share's storage path.
- Share tokens are stored plain and read back by the owner; access that
  comes only from a share — token *or* logged-in recipient — cannot follow a
  symlink out of the share.
- The generated TS client builds every JSON URL (no hand-built URLs in
  components); file names with `#`, `?`, `%`, spaces round-trip.
- Download and public-link bugs fixed with tests.

## Implementation (#90)

- The file-byte responses — raw, index, `/s/` and DAV GET — go through the
  backend-independent read API (`Storage::stat` + `Storage::read_range`,
  `src/storage/read.rs`) and one response builder (`src/web/content.rs`,
  `Cache-Control: private, no-cache`; `/s/` uses `no-cache`); none uses
  `ServeFile`. The other reads — `read_file` (CalDAV/CardDAV REPORT),
  `stat_entry` (PROPFIND), `kind` (the JSON listing's kind-only directory
  check, no content sniffing) and `list_directory_fs` (DAV REPORT and,
  through `list_visible`, every listing) — serve both backends (ADR 0021).
- Path authz (`storage_path_access`, `src/web/authz.rs`) returns
  `PathAccess::Share(root)` when a logged-in caller's access comes only from
  a share; the path must then resolve inside that root (like a token's
  `Scope::confine`). Every listing — the index, the JSON listing
  (`/api/storage/{id}/entries`, `/api/share/entries`), DAV collection GET and
  PROPFIND — lists within that bound (`Storage::list_visible`): no upload temp
  files, symlinks shown as their target (kind, size, times) and dropped when
  broken or leaving the bound, children under the requested path also
  through a symlinked directory. Names matching the storage's ignore patterns
  are hidden only from share-bounded callers — decided by the access kind
  (`PathAccess::Share` for a token holder or share-only recipient, also of a
  share at the storage root), not by the bound's path; owners and
  storage-wide users see them, so a DAV sync client keeps `.git` or
  `node_modules`. PROPFIND refuses `Depth: infinity` on a collection, for
  everyone, with 403 and `<D:propfind-finite-depth/>` (RFC 4918 §9.1): the
  whole subtree would be buffered in memory, and with no subtree walk a
  `loop -> .` cannot hang one; on a file infinity is Depth 0, and an absent
  `Depth` means 1. Every multistatus naming a storage path — PROPFIND,
  PROPPATCH, CalDAV and CardDAV REPORT — builds its href through one helper
  (`DavResponse::at`, the mount's percent-encoded href; the storage root is
  `/dav/storage/{id}/`, a collection ends in `/`), so a client sees one URL
  per file; a multiget decodes the requested hrefs back to storage paths —
  lenient on input: characters a URI cannot hold raw, such as a space, are
  taken as themselves — and answers every one (an href outside the mount:
  a 404 echoing it, RFC 4791 §7.9). A
  `*-query` REPORT lists its collection like PROPFIND does
  (`Storage::list_visible` bounded by the caller's `PathAccess`), so a
  recipient reads no object through a symlink resolving outside the share
  and no ignored name. Only an unexpired share
  grants a recipient anything (`shared::Model::is_expired`) — nor lists its
  storage (`has_share_for_storage`: one join, no entry-id list;
  `GET /api/storage` filters, counts and pages all the caller's storages
  in SQL by the `accessible_storages` condition, whose received shares are
  one `SELECT DISTINCT entry.storage_id` subquery).
- Content reached by hash — photos, faces, meta — follows the same scope
  (#109, ADR 0005): `web::access::ContentAccess`. Thumbnails are public by
  content hash (ADR 0010 decision 8).
  A logged-in recipient sees, inside the share, everything (photos, EXIF,
  place, tags, faces with contact names) and, on a writable share, may change
  tags and label/confirm faces; a token holder gets files only.
- Tags live on the per-hash `meta` row, global to every copy of the content:
  token scopes have no tags route (`/api/share/entries/tags` is 404/405); the
  tags handler's 403 for a token scope is defence in depth.
- `PUT /api/shares/{id}` without `expires_in_days` (or with `null`) keeps the
  share's expiry (`0` clears it), so editing other fields never drops it;
  more than 36500 days is a 400.
- The share-token rate limiter wraps only the token lookup
  (`rate_limit::share_token_lookup`, in `Scope` and `/s/`): an IP over its
  budget of misses gets 429 before the lookup; a miss (404/410 — a DB error
  is not one) is recorded synchronously before it is returned; a hit records
  and holds nothing. So valid-link requests never count toward the limit,
  however many of them are in flight, and a cancelled or panicking request
  leaves no trace. Concurrent misses may all pass the budget check before the first is
  recorded — accepted: a token has 122 random bits, so the limit bounds
  database load from guessing, not the odds of a guess.

Known limitations (accepted for now):

- **TOCTOU between the containment check and the filesystem operation.**
  `resolves_within` canonicalizes, then the storage operation reopens the
  path; a concurrent MOVE of a directory holding a relative symlink can make
  the checked path resolve elsewhere by the time it is used. The fix is to
  pass the bound into the storage operation and resolve beneath it
  (`openat2` with `RESOLVE_BENEATH`).
- **Per-request authz cost for recipients.** A caller whose access comes only
  from a share costs three queries (groups, entries on the path, shares) and
  a canonicalize per authorized path, repeated per `href` in a CalDAV/CardDAV
  multiget. Caching the caller's groups and share roots per request is a
  later optimisation.
- **An IP over its miss budget is throttled on valid links too.** The
  budget is per IP and checked before the lookup, so the 429 does not know
  whether the token is valid: clients behind one NAT, or behind a reverse
  proxy when `TRUST_FORWARDED_HEADERS` is off (every request then comes from
  the proxy's address), share a budget, and one guesser among them gets
  everyone's valid links refused until the window passes. Valid-link
  requests only never *count* toward it.
- **An owner listing through a symlinked directory** (a link inside the
  storage pointing elsewhere in it) gets entries without DB ids — the rows
  live at the target's path, the listing keeps the requested one — and a
  write there goes through the link path rather than the target's. Not a
  regression and not an escape (the link resolves inside the storage);
  share-bounded callers are confined as above.
- `GET /api/share` returns only the shared entry's name, type, write flag
  and expiry. `/api/share/raw` (no path) is the shared file itself. The
  `/api/share/…` operations are documented in the OpenAPI spec, derived from
  the storage routes they share handlers with.
- `GET /api/shares/{id}` is share management (the entry's owner), not a
  recipient view; `with-me` omits expired shares and carries `entry_type`.

## Consequences

- One handler per operation for owners, recipients and token holders: half
  as many storage handlers, and ADR 0011's single write path has half as many
  call sites.
- `shared.token` is a plain unique column (`uq_shared_token`, baseline
  migration `src/migration/m20261228_000001_baseline.rs`); share ids, like
  every row id, are UUIDv7.
- A share token in a URL is in browser history, proxy and server logs; that
  is accepted — revoking the share (or turning its link off and on) is the
  remedy, not secrecy. Rotating `SECRET_KEY` does not end public links.
- The share rate limit applies only to token lookups, not to logged-in
  recipients, and counts only failed ones (unknown/expired), so the requests
  of Kodi, `wget -r` or a seeking video player over a valid link never
  count toward it (an IP already over its miss budget is refused all the
  same — see the known limitations).
- DAV clients cannot PROPFIND a whole tree in one request (`Depth:
  infinity` on a collection is 403); they walk it with Depth 1, as most
  already do.
- User content is served from the app's origin: every read-API response
  except a passive allowlist (non-SVG images, audio, video, `text/plain`,
  PDF, `application/octet-stream`) carries `Content-Security-Policy: sandbox`
  — HTML, SVG and every XML/XSLT type included — so it never runs as the
  app. A separate user-content origin may follow.
