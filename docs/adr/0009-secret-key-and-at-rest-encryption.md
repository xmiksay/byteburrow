# 0009. One master secret key: keyed token hashing and at-rest encryption

Status: Validated
Validated by: PR fix/secrets — `src/crypto.rs` unit tests (round trip, wrong key, tampering, plaintext rejection, pre-upgrade golden values, redacted Debug), `src/config` Debug-redaction tests (the storage-level at-rest tests were removed with the Nextcloud backend in #87)
Date: 2026-12-27

Supersedes the global-salt token hashing and the legacy SHA-256 password
path of [0003](0003-argon2id-password-hashing.md).

## Context

Secrets were handled inconsistently:

- Session and share tokens were hashed at rest with SHA-256 over a global
  `BYTEBURROW__SALT` string concatenated with the token — a prefix-salted
  plain hash, not a keyed MAC, and the salt had no length or entropy
  requirement.
- `verify_password` still accepted legacy SHA-256 + global-salt password
  hashes and rehashed them on login (ADR 0003). Every password created since
  is Argon2id; the legacy path only kept weak hashes verifiable.
- Nextcloud app passwords sat in plaintext in `storage.remote_password`
  (ADR 0008 consequence), so a DB dump alone handed out working credentials
  for remote servers.
- Secrets were plain `String`s: `Config` held the DB URL (with credentials),
  the geocoding API key and plugin config; request DTOs carrying passwords
  and the `storage`/`user` entities derived `Debug`. `#[instrument]` on the
  storage update handler recorded the request payload (including the app
  password) in its span. The CLI printed the DB URL (`test-db`) and took
  passwords as arguments (`user add --password`), and the migration binary
  copied the URL into the process environment.

The service is redeployed with a fresh database, so no data migration or
backwards compatibility is required.

## Decision

- **One required master key**, `BYTEBURROW__SECRET_KEY`: 32 random bytes,
  base64 (`openssl rand -base64 32`). Startup fails with a clear error —
  never echoing the value — if it is missing or the wrong length.
  `BYTEBURROW__SALT` is removed.
- **HKDF-SHA256** (crate `hkdf`, no salt, distinct info labels
  `byteburrow/v1/token-hmac` and `byteburrow/v1/at-rest-encryption`) derives
  two independent subkeys in `src/crypto.rs`. They live in `crypto::Keys`
  (held as keyed primitives, redacted `Debug`); the raw master key is not
  retained after derivation.
- **Token hashing** (`Auth::hash_token`, formerly `hash_string`) is
  HMAC-SHA256 under the token subkey, hex-encoded, for session tokens (and
  app passwords, ADR 0014). Deterministic, so lookup-by-hash still works.
  *Amended by ADR 0016:* public-link share tokens are share identifiers
  (capability links), not secrets, and are stored plain.
- **Passwords**: `verify_password` accepts Argon2id PHC strings only; the
  legacy SHA-256 branch and rehash-on-login are deleted.
- **At-rest encryption** of `storage.remote_password` with
  ChaCha20-Poly1305 (crate `chacha20poly1305`) under the encryption subkey,
  a fresh random 96-bit nonce per value, stored as
  `v1:` + base64(nonce ‖ ciphertext). The column stays `Option<String>`;
  encryption/decryption happens at the storage boundary
  (`storage::encrypt_remote_password`,
  `storage::Model::decrypt_remote_password`) (removed in #87) and the
  plaintext only exists as a `SecretString`.
- **`secrecy::SecretString` everywhere a secret is read** — `Config`
  (`database_url`, `reverse_geocode_api_key`, every `plugin` value), request
  DTOs with passwords (`#[schema(value_type = String)]` keeps the OpenAPI
  shape), the Nextcloud client's Basic-auth header (removed in #87), the geocoding request
  URL. Exposed only at the point of use. `Config` and the `user`/`storage`
  entities have redacting `Debug` and no `Serialize`.
- **CLI/bins**: `test-db` does not print the URL; `user add` reads the
  password from a hidden TTY prompt (twice) or one stdin line, never an
  argument; the migration binary connects with the configured URL directly
  (own clap subcommands calling `MigratorTrait`) instead of
  `set_var("DATABASE_URL")` + `cli::run_cli`.
- Plugin config values stay a `HashMap<String, SecretString>` exposed into
  the FFI's plain `PluginConfig` only while plugins are loaded — a stopgap
  until plugin config moves to the database.

## Consequences

- A DB dump alone no longer yields usable Nextcloud credentials or lets an
  attacker verify token guesses offline; both now also need the key.
- **Key rotation is disruptive by design**: a new key invalidates every
  session token and app password (users log in again) and makes stored app passwords undecryptable (they must be
  re-entered). There is no multi-key / re-encryption support; the `v1:`
  prefix leaves room for one if ever needed.
- Losing the key loses the stored app passwords — back it up with the
  deployment secrets, not the database.
- Pre-existing legacy SHA-256 password hashes no longer verify (acceptable:
  fresh database).
- Every deployment must set the new variable; a missing key is a hard
  startup error rather than a silent weak default.

## Review (2026-12-27)

The only at-rest ciphertext today is `storage.remote_password` of the
Nextcloud backend, which phase 2 removes (ADR 0008 rejected). The
ChaCha20-Poly1305 subkey and the `v1:` format stay: the S3 backend (ADR 0015)
will store remote S3 credentials the same way. Until then the at-rest
encryption has no caller, and its validation tests move to that backend. The
token-HMAC subkey is unaffected.

#87 removed the Nextcloud backend together with `storage.remote_password`,
`tests/storage_secret_at_rest_integration.rs` and `tests/nextcloud_integration.rs`.
The at-rest encryption is now covered only by the `src/crypto.rs` unit tests
(`encrypt_roundtrips_with_fresh_nonce`,
`decrypt_rejects_wrong_key_tampering_and_plaintext`,
`pre_upgrade_token_hash_and_ciphertext_still_match` — since #97
`golden_token_hash_and_ciphertext_still_match`) until #97, when the S3
backend stored credentials again — see the amendment below for the
integration tests that cover it since.

## Amendment (2026-12-30, #97, ADR 0021): associated data

The first column to use the cipher since #87 is
`storage.s3_secret_access_key`. Ciphertexts are now bound to where they are
stored: `Keys::encrypt(plaintext, aad)` / `decrypt(stored, aad)` with
`aad = crypto::column_aad(table, column, row id)`
(`storage.s3_secret_access_key:{id}`), format **`v2:`** + base64(nonce ‖
ciphertext). A ciphertext copied to another row or read as another column
fails to authenticate. `v1:` (no associated data) is no longer accepted —
no column held one. Covered by `src/crypto.rs`
(`ciphertext_is_bound_to_row_and_column`, `v1_ciphertext_is_refused`,
`golden_token_hash_and_ciphertext_still_match`),
`src/storage/s3/settings.rs` (`stored_secret_round_trips_only_on_its_own_row`)
and `tests/integration/s3_admin_integration.rs`.
