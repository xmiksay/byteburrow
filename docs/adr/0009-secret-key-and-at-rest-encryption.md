# 0009. One master secret key: keyed token hashing and at-rest encryption

Status: Validated
Validated by: `src/crypto.rs` unit tests (`from_base64_accepts_32_bytes`, `from_base64_rejects_wrong_length_and_garbage_without_echoing_it`, `hash_token_is_deterministic_keyed_and_hex`, `encrypt_roundtrips_with_fresh_nonce`, `decrypt_rejects_wrong_key_tampering_and_plaintext`, `ciphertext_is_bound_to_row_and_column`, `v1_ciphertext_is_refused`, `golden_token_hash_and_ciphertext_still_match`, `debug_is_redacted`), `src/config` Debug-redaction tests, `src/storage/s3/settings.rs` (`stored_secret_round_trips_only_on_its_own_row`), `tests/integration/s3_admin_integration.rs`
Date: 2026-12-27

Token hashing and password verification here replace the global-salt token
hashing and the SHA-256 password path of
[0003](0003-argon2id-password-hashing.md).

## Context

Secrets were handled inconsistently:

- Session tokens were hashed at rest with SHA-256 over a global
  `BYTEBURROW__SALT` string concatenated with the token — a prefix-salted
  plain hash, not a keyed MAC, and the salt had no length or entropy
  requirement.
- `verify_password` still accepted SHA-256 + global-salt password hashes and
  rehashed them on login; every password created since ADR 0003 is Argon2id.
- Remote-storage credentials sat in plaintext in the database, so a DB dump
  alone handed out working credentials for remote servers.
- Secrets were plain `String`s: `Config` held the DB URL (with credentials)
  and the geocoding API key; request DTOs carrying passwords and the
  `storage`/`user` entities derived `Debug`; `#[instrument]` recorded request
  payloads with passwords in spans; the CLI printed the DB URL and took
  passwords as arguments.

The service is deployed with a fresh database, so no data migration or
backwards compatibility is required.

## Decision

- **One required master key**, `BYTEBURROW__SECRET_KEY`: 32 random bytes,
  base64 (`openssl rand -base64 32`). Startup fails with a clear error —
  never echoing the value — if it is missing or the wrong length. There is no
  `BYTEBURROW__SALT`.
- **HKDF-SHA256** (crate `hkdf`, no salt, distinct info labels
  `byteburrow/v1/token-hmac` and `byteburrow/v1/at-rest-encryption`) derives
  two independent subkeys in `src/crypto.rs`. They live in `crypto::Keys`
  (held as keyed primitives, redacted `Debug`); the raw master key is not
  retained after derivation.
- **Token hashing** (`Keys::hash_token`, used by `Auth::hash_token`) is
  HMAC-SHA256 under the token subkey, hex-encoded, for session tokens and app
  passwords (ADR 0014). Deterministic, so lookup-by-hash works. Public-link
  share tokens are share identifiers (capability links), not secrets, and are
  stored plain (ADR 0016).
- **Passwords**: `verify_password` accepts Argon2id PHC strings only; there
  is no SHA-256 branch and no rehash-on-login.
- **At-rest encryption** of secrets stored in the database — today
  `storage.s3_secret_access_key` (ADR 0021) — with ChaCha20-Poly1305 (crate
  `chacha20poly1305`) under the encryption subkey, a fresh random 96-bit
  nonce per value, stored as **`v2:`** + base64(nonce ‖ ciphertext). Every
  ciphertext is bound to where it is stored: `Keys::encrypt(plaintext, aad)` /
  `decrypt(stored, aad)` with `aad = crypto::column_aad(table, column, row
  id)` (`storage.s3_secret_access_key:{id}`), so a ciphertext copied to
  another row or read as another column fails to authenticate. A `v1:` value
  (no associated data) is refused. The plaintext only exists as a
  `SecretString`.
- **`secrecy::SecretString` everywhere a secret is read** — `Config`
  (`database_url`, `secret_key`, `reverse_geocode_api_key`), request DTOs
  with passwords and S3 secret access keys (`#[schema(value_type = String)]`
  keeps the OpenAPI shape), the geocoding request URL. Exposed only at the
  point of use. `Config` and the `user` entity have redacting `Debug` and no
  `Serialize`.
- **CLI**: no command prints the database URL (`db check`); `user add` reads
  the password from a hidden TTY prompt (twice) or one stdin line, never an
  argument, and `storage add` reads an S3 secret access key the same way;
  `migrate` connects with the configured URL directly (`MigratorTrait`),
  never via `set_var("DATABASE_URL")`.

## Consequences

- A DB dump alone yields no usable remote credentials and does not let an
  attacker verify token guesses offline; both also need the key.
- **Key rotation is disruptive by design**: a new key invalidates every
  session token and app password (users log in again) and makes stored S3
  secrets undecryptable (they must be re-entered). There is no multi-key /
  re-encryption support; the version prefix leaves room for one if ever
  needed.
- Losing the key loses the stored S3 secrets — back it up with the
  deployment secrets, not the database.
- Every deployment must set the variable; a missing key is a hard startup
  error rather than a silent weak default.
