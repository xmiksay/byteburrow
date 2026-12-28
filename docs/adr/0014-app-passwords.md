# 0014. App passwords

Status: Validated
Validated by: branch feat/app-passwords — `src/auth/app_password_tests.rs` (token is `bbapp_` + 32 random bytes base64url without padding and unique; prefix detection; `last_used_at` written once per 60 s interval; failures counted per IP and username and turned into 429 once a bucket is full while a valid token still passes; Basic and Bearer failures through `authenticate_header` fill the global buckets that `basic::authenticate` consults; wrong username and disabled owner rejected), `src/entity/app_password.rs` (`Debug` redacts the hash), `src/web/app_password.rs` unit tests (name validation; the create DTO serializes the token but its `Debug` does not), `tests/integration/app_password_integration.rs` (over HTTP: create/list/revoke, list never contains the token, another user's id → 404 also for an admin, WebDAV PROPFIND with Basic username + app password, Bearer app password, revoked → 401 at once, disabled user → 401, wrong username + valid token → 401, a `bbapp_`-prefixed account password never falls back to Argon2), `tests/integration/app_password_scope_integration.rs` (over the full `web::routes()` router: `/api/user/me/app-passwords` reachable at its real path; with a Basic or Bearer app password, creating/listing/revoking app passwords, changing the account password and creating/updating/deleting shares are 403, deleting a user cascades to their app passwords, an admin's app password gets 403 on admin endpoints; an app password in the `session_token` cookie is 401; a new account password starting with `bbapp_` is 400), `src/web/app_password.rs` unit tests (`require_session`, `validate_account_password`), `frontend/src/services/appPassword.test.ts`
Date: 2026-12-27

## Context

ADR 0013 made Basic auth affordable for DAV clients but left a follow-up:
the account password still sits in every phone's DAV settings, and the only
way to cut off a lost device is to change the password for all devices.

ByteBurrow targets a single user, a family or a very small company. The
credential has to be easy to understand ("one password per device, revoke
the one you lost") — no scopes, no expiry policies, no admin console.

## Decision

1. **Table `app_password`** (`id`, `user_id` FK → `user` ON DELETE CASCADE,
   `name`, `token_hash` UNIQUE, `created_at`, `last_used_at` nullable). Only
   `Auth::hash_token(token)` — the HMAC under the ADR 0009 token subkey — is
   stored. The entity has no `Serialize` and a redacting `Debug`.
2. **Token format** `bbapp_` + 32 random bytes, base64url without padding
   (49 characters). The plaintext is returned exactly once, in the create
   response; afterwards only `id`, `name`, `created_at`, `last_used_at`.
3. **API**, each user manages only their own (an admin has no access to
   other users' app passwords): `POST /api/user/me/app-passwords {name}`,
   `GET /api/user/me/app-passwords` (`Page<…>`), `DELETE
   /api/user/me/app-passwords/:id` (404 for an id that is not the caller's).
   No scopes: an app password grants the account's *data* access (files,
   DAV, the regular API) — but not credential, share or admin management,
   see 6.
4. **Authentication** (`src/auth/app_password.rs`, called from the `Auth`
   extractor):
   - *Basic:* a password starting with `bbapp_` is resolved by one indexed
     lookup of its HMAC and must belong to an enabled user with exactly the
     given username. It never falls back to Argon2; only a password without
     the prefix goes to `basic::authenticate` (ADR 0013).
   - *Bearer:* a `bbapp_` token is resolved the same way, without a
     username check; any other Bearer value is a session token as before.
   - Only the `Authorization` header carries an app password; a `bbapp_`
     value in the `session_token` cookie is treated as a session token and
     fails.
   - No cache: each request reads the row, so a revocation (row delete) or a
     disable takes effect on the next request. Every rejection — unknown
     token, wrong username, disabled owner — is 401 (a DAV client re-prompts).
   - Failures are recorded in the ADR 0013 `auth_failure_limiter` buckets
     (`ip:<addr>`, and `user:<name>` for Basic); once a bucket is full a
     failure is answered 429 + `Retry-After`. A valid token is accepted even
     then — like 0013's cache hit, a device that holds the credential is not
     a guessing attempt, so an attacker cannot lock out connected devices.
     The bucket is therefore not checked *before* the lookup: the limit only
     turns a failure's 401 into 429, and every attempt still costs one
     indexed select (cheap; a 256-bit token is not guessable).
   - `last_used_at` is written at most once per 60 s per token (checked on
     the read row and repeated in the `UPDATE … WHERE` so concurrent requests
     write once), so a sync burst does not become one write per request.
5. **Frontend:** an *App Passwords* page (user menu) lists, creates and
   revokes them; the new token is shown once with a copy button and a
   warning that it will not be shown again.
6. **No credential or share management through an app password.** The `Auth`
   extractor marks such a caller `via_app_password`; `require_session`
   answers 403 on the app-password endpoints themselves, on `POST
   /api/user/:id/password` and — via `require_admin` — on every admin
   endpoint (user/group/storage administration), and on creating, updating
   and deleting shares (`POST /api/storage/{id}/shares?path=`, `PUT`/`DELETE
   /api/shares/{id}` since ADR 0016) — a share, public link included, outlives the
   credential that made it. Otherwise a stolen device
   token could mint a fresh app password, reset the account password or
   create a new admin or a public link, and revoking the stolen token would no longer cut the
   thief off. Managing credentials needs a login session (account password).
   Nor does an app password read a public-link token: the share reads
   (`GET /api/shares`, `/api/shares/{id}`, `/api/storage/{id}/shares`)
   return `token: null` to it (ADR 0016) — the session-only UI gets the link.
   Account passwords starting with `bbapp_` are rejected (400) on create,
   update and change: Basic auth would route them to the app-password lookup.

## Consequences

- A lost phone is cut off by revoking its app password; the account password
  and the other devices are unaffected. The account password can stay out of
  DAV settings entirely.
- A DAV request with an app password costs one indexed select (plus at most
  one update per minute) instead of Argon2 or a cache entry.
- Login (`POST /api/user/login`) does not accept app passwords: an app
  password cannot mint a browser session — together with decision 6 a stolen
  app password cannot outlive its revocation.
- Admin work (users, groups, storages) needs a login session even for an
  admin; scripting it with an app password is not supported.
- An account password that predates this ADR and starts with `bbapp_` keeps
  working for web login but not for Basic/DAV; the user has to change it.
- Changing the account password does not revoke app passwords (they are
  independent credentials); disabling the user does.
- An admin's app password keeps the admin's **data** access: the storage
  access helpers grant admins every storage, and that bypass applies to
  app-password requests too (only admin *management* endpoints are refused).
  Admins should keep app passwords on trusted devices or use a non-admin
  account for DAV/Kodi.
- `last_used_at` is bookkeeping: a failed update is logged and the request
  still succeeds.
- No scopes or expiry: deliberately out of scope for the target audience.
  A read-only or per-storage scope would be a new ADR.
