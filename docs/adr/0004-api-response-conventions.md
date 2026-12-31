# 0004. API response conventions: envelopes, pagination, error bodies

Status: Accepted
Date: 2026-07-22

## Context

An API-consistency audit (issue #35 / H2) found the JSON HTTP surface had drifted:

- **Response envelopes were inconsistent.** Some endpoints returned typed
  structs (`StorageResponse`, `ShareResponse`), others ad-hoc
  `Json(json!({"message": ...}))`, others ad-hoc object literals
  (`me`, `get_share_info`, `health`, `version`), and `regenerate_thumbnail`
  returned a bare `202` with no body at all.
- **No pagination.** Every list endpoint returned an unbounded collection,
  a scaling hazard as user/tag/photo tables grow.
- **A dead query param.** The frontend sent `?format=json` on directory
  listings; the server ignored it.
- **RPC-style verb paths.** Content/entry routes use verb segments
  (`/show/`, `/raw/`, `/update/`, `/create/`, `/rename/`, `/remove/`,
  `/hash/`) and `rename` is a `POST`, rather than REST resource nouns
  (resolved by ADR 0016).

This coordinates with the generated-client work (H1): a predictable, typed
surface is what makes a generated client worth having.

## Decision

1. **One acknowledgement envelope.** Endpoints whose only useful response is a
   confirmation return `MessageResponse { message: String }`, built with the
   `web::message(..)` helper. This replaces every ad-hoc
   `Json(json!({"message": ...}))`; a `202` carries a `MessageResponse`
   body too.

2. **Everything is typed.** The remaining ad-hoc object literals became named,
   `ToSchema`-derived structs: `MeResponse`, `HealthResponse`,
   `VersionResponse`, `DirectoryListingResponse`, `ShareInfoResponse`. No
   handler emits an untyped `json!` object. `/api/health` and
   `/api/version` are part of the OpenAPI document.

3. **Uniform pagination envelope.** List endpoints accept `?page` (1-based)
   and `?per_page`, parsed by the shared `Pagination` extractor
   (default `per_page` = 50, hard cap 200 — the guard against unbounded
   payloads), and return `Page<T> { items, page, per_page, total,
   total_pages }`. Used by the DB-backed lists — users, groups, tags,
   storages, app passwords, FTP drops, workers, faces, face clusters and the
   photo search.

4. **No dead parameters.** The frontend sends no `?format=json` (the
   server never read it).

5. **Where a path goes** (query parameter, body or URL) is decided by
   [0016](0016-storage-api-shares-as-auth-scope.md).

6. **Internal errors carry no detail.** A 500 body is the same
   `ErrorResponse` with only `"Internal server error"`; the detail is logged
   in the request span tagged with the `x-request-id` header every response
   carries (`src/web/error.rs`, `src/web/request_id.rs`).

## Consequences

- Clients get one error shape (`ErrorResponse`), one ack shape
  (`MessageResponse`), and one list shape (`Page<T>`) — far friendlier to a
  generated client and to hand-written callers.
- List responses are bounded per request. The Vue services keep their plain
  `T[]` surface via a `getAllPages()` helper (`frontend/src/utils/api.ts`)
  that walks pages; purpose-built pagination UI (infinite scroll, page
  controls) is deferred.
- **Not paginated, to avoid the appearance of full coverage:** the photo
  listings of one date bucket (gallery-style consumption) and directory
  listings (filesystem-backed, their own response types). They are
  follow-ups; `Pagination`, `Page<T>` and `MessageResponse` are in place for
  them to adopt. Bounded payloads matter most on the router.
