# 0003. Password hashing with Argon2id

Status: Accepted
Date: 2026-07-20

## Context

Passwords were hashed with SHA-256 plus a single global salt. SHA-256 is fast
and unsalted per-user, so a leaked database is cheap to brute-force offline,
and one global salt means all accounts can be attacked in parallel with
shared precomputation (issue #8).

Session tokens are high-entropy random values, not user-chosen secrets, so a
fast keyed hash is appropriate for them — only passwords need a slow hash.

## Decision

- `Auth::hash_password` / `Auth::verify_password` use Argon2id (`argon2`
  crate, default OWASP parameters, also on the router) with a fresh random
  salt per password, encoded as a self-describing PHC string
  (`$argon2id$...`). `verify_password` accepts PHC strings only.
- Session tokens and app passwords are not hashed this way: they use the
  keyed HMAC of [0009](0009-secret-key-and-at-rest-encryption.md).
- How the Argon2id cost is kept off the async runtime and bounded for DAV
  clients that send Basic auth on every request (verified-credential cache,
  `spawn_blocking`, dummy hash for unknown users, rate limiting) is
  [0013](0013-basic-auth-hardening.md); per-device app passwords are
  [0014](0014-app-passwords.md).

## Consequences

- The hash format carries its own version; no version column is needed.
- Every password verification costs an Argon2id run (~19 MiB, ~100 ms+ on
  ARMv7) — intentional, since that cost is what makes offline brute-forcing
  expensive; ADR 0013 keeps it from being paid on every DAV request.
