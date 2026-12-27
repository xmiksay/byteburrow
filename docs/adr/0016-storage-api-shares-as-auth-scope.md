# 0016. Storage API with the path as a query; shares as an auth scope

Status: Proposed
Validated by: —
Date: 2026-12-27

Supersedes ADR 0004 decision 5. Amends ADR 0005 (surface 2: share-token access).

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
- Share tokens sit in URLs and therefore in trace logs (`request_id.rs` records
  `uri.path()`).
- Bugs: Download buttons call a non-existent `/api/storage/{id}/download/…`;
  the public link from `ShareDialog` points at the JSON `list` endpoint.

Path-in-URL is genuinely useful only where the client cannot send anything
else: the browsable index (relative links, Kodi), raw file bytes (`<img>`,
`<video>`, Range, "Save as" file name), public share links and DAV.

## Decision

1. **JSON API takes the path as a query parameter**, encoded once with
   `URLSearchParams`; no verb segments, no root twins:

   | Before | After |
   |---|---|
   | GET `/{id}/list[/{*path}]` | GET `/api/storage/{id}/entries?path=` |
   | POST `/{id}/create/{*path}` | POST `/api/storage/{id}/entries` `{path, entry_type, notify}` |
   | POST `/{id}/rename/{*path}` | PATCH `/api/storage/{id}/entries?path=old` `{path: new}` |
   | DELETE `/{id}/remove/{*path}` | DELETE `/api/storage/{id}/entries?path=` |
   | PUT `/{id}/tags/{*path}` | PUT `/api/storage/{id}/entries/tags?path=` |
   | POST `/{id}/hash/{*path}?mode` | POST `/api/storage/{id}/hash?path=&mode=` |
   | GET/POST `/{id}/share/{*path}` | GET/POST `/api/storage/{id}/shares?path=` |
   | GET `/share`, `/share/with-me` | GET `/api/shares`, `/api/shares/with-me` |
   | GET/PUT/DELETE `/share/{id}` | `/api/shares/{id}` (numeric, login required) |

2. **Raw bytes keep the path**: GET/PUT `/api/storage/{id}/raw/{*path}`
   (`?download=1` sets `Content-Disposition: attachment`); `show` is merged
   into `raw`.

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
4. **Share-by-id routes are removed.** `with-me` returns the storage id and
   root path; recipients use the `/api/storage/{sid}/…` routes.
5. **Path-in-URL remains** for: the index GET `/api/storage/{id}/index[/{*path}]`,
   public links GET `/s/{token}/[{*path}]` (HTML index or file bytes,
   rate-limited, token redacted in logs) and `/dav/…` (RFC 4918).
6. **Index auth**: Basic with an app password **or** the web session cookie
   (ADR 0015); a cookie-authenticated index is GET-only.
7. Every path — query, wildcard or body — passes `safe_path` (ADR 0005)
   before authorization.
8. Entry ids (`/api/entries/{id}`) are **not** introduced now; they may follow
   for entry-keyed metadata (tags, hash) once ADR 0011 makes entry rows
   reliable.

## To validate in code before accepting

- One handler per operation; no `share_*` twin remains in `src/web/storage.rs`.
- ADR 0005's traversal and scope tests pass, retargeted to the new routes,
  including a token holder never seeing the share's storage path.
- Trace logs never contain a share token (`/s/{token}` redacted, header not
  logged).
- The generated TS client builds every JSON URL (no hand-built URLs in
  components); file names with `#`, `?`, `%`, spaces round-trip.
- Download and public-link bugs fixed with tests.

## Consequences

- About half the storage handlers disappear; ADR 0011's single write path has
  half as many call sites to port.
- Breaking change for the frontend and any script — acceptable, nothing is
  deployed.
- Public links change shape (`/s/{token}/`); old links do not exist yet.
- The share rate limit applies only to token access, not to logged-in
  recipients.
