# 0014. App passwords

Status: Validated
Validated by: branch feat/app-passwords — `src/auth/app_password_tests.rs` (token is `bbapp_` + 32 random bytes base64url without padding and unique; prefix detection; `last_used_at` written once per 60 s interval; failures counted per IP and username and turned into 429 once a bucket is full while a valid token still passes; wrong username and disabled owner rejected), `src/entity/app_password.rs` (`Debug` redacts the hash), `src/web/app_password.rs` unit tests (name validation; the create DTO serializes the token but its `Debug` does not), `tests/app_password_integration.rs` (over HTTP: create/list/revoke, list never contains the token, another user's id → 404 also for an admin, WebDAV PROPFIND with Basic username + app password, Bearer app password, revoked → 401 at once, disabled user → 401, wrong username + valid token → 401, a `bbapp_`-prefixed account password never falls back to Argon2), `frontend/src/services/appPassword.test.ts`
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
   No scopes: an app password grants what the account can do.
4. **Authentication** (`src/auth/app_password.rs`, called from the `Auth`
   extractor):
   - *Basic:* a password starting with `bbapp_` is resolved by one indexed
     lookup of its HMAC and must belong to an enabled user with exactly the
     given username. It never falls back to Argon2; only a password without
     the prefix goes to `basic::authenticate` (ADR 0013).
   - *Bearer:* a `bbapp_` token is resolved the same way, without a
     username check; any other Bearer value is a session token as before.
   - No cache: each request reads the row, so a revocation (row delete) or a
     disable takes effect on the next request. Every rejection — unknown
     token, wrong username, disabled owner — is 401 (a DAV client re-prompts).
   - Failures are recorded in the ADR 0013 `auth_failure_limiter` buckets
     (`ip:<addr>`, and `user:<name>` for Basic); once a bucket is full a
     failure is answered 429 + `Retry-After`. A valid token is accepted even
     then — like 0013's cache hit, a device that holds the credential is not
     a guessing attempt, so an attacker cannot lock out connected devices.
   - `last_used_at` is written at most once per 60 s per token (checked on
     the read row and repeated in the `UPDATE … WHERE` so concurrent requests
     write once), so a sync burst does not become one write per request.
5. **Frontend:** an *App Passwords* page (user menu) lists, creates and
   revokes them; the new token is shown once with a copy button and a
   warning that it will not be shown again.

## Consequences

- A lost phone is cut off by revoking its app password; the account password
  and the other devices are unaffected. The account password can stay out of
  DAV settings entirely.
- A DAV request with an app password costs one indexed select (plus at most
  one update per minute) instead of Argon2 or a cache entry.
- Login (`POST /api/user/login`) does not accept app passwords: an app
  password cannot mint a browser session.
- Changing the account password does not revoke app passwords (they are
  independent credentials); disabling the user does.
- No scopes or expiry: deliberately out of scope for the target audience.
  A read-only or per-storage scope would be a new ADR.
