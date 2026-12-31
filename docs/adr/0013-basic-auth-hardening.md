# 0013. Basic-auth hardening for DAV clients

Status: Validated
Validated by: branch fix/security-critical — `src/auth/basic_tests.rs` (cache hit skips re-verification, password change invalidates the cached entry, disabled user rejected on a cache hit, unknown user verifies against the dummy hash and is throttled, cache bounded with oldest-first eviction and TTL expiry, dummy hash uses the default Argon2 params), `src/web/rate_limit.rs` unit tests (`is_limited` peeks without counting), `tests/integration/basic_auth_hardening_integration.rs` (over HTTP: password change and disable invalidate cached Basic credentials, unknown user → 401, 429 + `Retry-After` after repeated failures per username and per client IP on Basic auth, and per username on `POST /api/user/login`)
Date: 2026-12-27

## Context

WebDAV/CalDAV/CardDAV clients send `Authorization: Basic` on **every**
request. ADR 0003 settled on Argon2id with the default (OWASP) parameters —
~19 MiB and tens to hundreds of milliseconds per verification, the latter on
the router (Turris Omnia, ARMv7, 1-2 GB). The review of 0003 recorded the
gaps this left:

- every DAV request paid a full Argon2id run, synchronously on an async
  runtime worker, so a sync burst from one phone could stall unrelated
  requests;
- there was no limit on failed Basic-auth attempts (the login endpoint had a
  per-IP all-attempts limit, Basic auth had none), so DAV was an unthrottled
  password-guessing oracle;
- an unknown username returned before hashing, so response timing revealed
  which usernames exist.

Lowering the Argon2 parameters was rejected: the defaults stay (decided in
0003's review).

## Decision

All password verification — the Basic-auth path of the `Auth` extractor and
`POST /api/user/login` — goes through one function,
`auth::basic::authenticate` (`src/auth/basic.rs`):

1. **Off the runtime.** Argon2 verification runs in
   `tokio::task::spawn_blocking`.
2. **Verified-credential cache.** A successful verification is cached in
   memory for 5 minutes, bounded to 1024 entries (oldest evicted first).
   The key is `hash_token("<username>\0<password>")` — the HMAC under the
   token subkey from ADR 0009 — never the plaintext. The value is the user id
   and the user's password hash at verification time. A hit still loads the
   user and accepts only if it is enabled and its current password hash equals
   the cached one, so a password change or a disable invalidates the entry on
   the next request without any explicit eviction. Only successes are cached.
3. **No username oracle.** An unknown username runs one Argon2 verification
   against a static precomputed hash (default params) before failing, so it
   costs the same as a wrong password.
4. **Failed-attempt rate limit.** Failed verifications are counted per client
   IP (resolved with the same `trust_forwarded_headers` rule as everywhere
   else) and per username, in the process-local fixed-window limiter of
   `src/web/rate_limit.rs` (10 failures / 60 s each). Once either bucket is
   full the request gets 429 with `Retry-After` *before* any Argon2 work. A
   cache hit is checked first: a client that already proved the password is
   not a guessing attempt, so an attacker hammering a username cannot lock out
   an already-connected DAV client. The login endpoint additionally keeps its
   all-attempts limit of 10 / 60 s per IP.

## Consequences

- A DAV sync costs one Argon2 run per 5 minutes per device instead of one per
  request, and that run no longer blocks the async runtime.
- Guessing over Basic auth or login is capped at 10 attempts per minute per
  IP and per username; distributed guessing against one username is capped by
  the username bucket.
- The per-username bucket lets an attacker keep a *new* login for a known
  username in 429 (a lockout DoS) — accepted for a personal deployment;
  already-cached clients keep working.
- The cache holds credential-derived HMACs and password hashes in memory for
  up to 5 minutes. A password change takes effect immediately (hash compare);
  revoking a password that leaked *without* changing it is not possible —
  changing it is the revocation.
- State is process-local, like the other limiters and the WebDAV lock
  manager; a multi-node deployment would need a shared store (out of scope).
- **Follow-up:** per-device app passwords for DAV clients (revocable,
  scope-limited credentials so the account password never sits in a phone's
  DAV settings) are the next step of this ADR and get their own ADR.

## Review 2026-12-31 (#100)

- **Hashing off the runtime too.** `Auth::hash_password` (user create and
  update, password change, `byteburrow user add`, `fixtures`) now runs Argon2
  in `spawn_blocking` like verification (decision 1);
  `Auth::hash_password_sync` remains for tests and code off the runtime.
  Validated by `src/auth/tests.rs` (`hash_password_off_runtime_verifies`).
- **Known limitation — failures without a client IP.** A failed credential
  is counted in the `ip:` bucket only when the client IP is known
  (`resolve_ip_address`). A Bearer app password (or a worker token used
  outside `/api/worker/…`) carries no username, so with no IP its failure is
  counted in no bucket at all and is never answered with 429. Accepted as is:
  every listener is served with `ConnectInfo`, so the TCP peer is always
  known in practice — only in-process tests run without one —, and guessing
  a 256-bit app password is not a practical threat.
