# Architecture Decision Records

This directory tracks significant architectural and engineering-process decisions for ByteBurrow, using the lightweight [Michael Nygard ADR format](https://cognitect.com/blog/2011/11/15/documenting-architecture-decisions).

## When to write one

Write an ADR when a change is hard to reverse, affects multiple modules, or trades off competing concerns (e.g. KISS vs DRY, coupling vs duplication, sync vs async). Skip it for routine bug fixes or additive endpoints that follow an existing pattern.

## Process

1. Copy `0000-template.md` to `NNNN-short-title.md` (next sequential number).
2. Fill in Context / Decision / Consequences. Status starts as `Proposed`.
3. **Validate in code.** A decision is only as good as the code that carries it. Once it is implemented, add a `Validated by:` line naming the commit/PR **and the tests that prove each invariant** the ADR states, then set Status to `Validated`.
4. Flip to `Accepted` only after validation and review. A design that the code shows to be wrong goes to `Rejected`; one that stops fitting goes to `Deprecated` (pending a replacement) or `Superseded by NNNN`.
5. Changing a decision — see *Changing an ADR* below.

## Changing an ADR

- **Before the first release** (nothing of ByteBurrow is released yet), an ADR is **rewritten in place**: it states only the current decision as one clean text in its normal structure (Context, Decision, Consequences, Implementation / `Validated by:`). Outdated text is deleted — no amendment or review sections, no "superseded"/"amended on …"/"revised" notes, no history of what the decision used to be; git keeps the history. Keep the Status and the `Validated by:` list accurate, and point references at the ADR (`ADR 0010`) or its section, never at an amendment.
- **After the first release**, a change of a decision is a dated amendment in the ADR or a new ADR that supersedes it (`Superseded by NNNN`).

## Status lifecycle

`Proposed` → `Validated` (code + tests exist) → `Accepted` · terminal: `Rejected`, `Deprecated`, `Superseded by NNNN`

ADRs are judged through one lens: **is it good design for the deployment target, and does the code actually enforce it?** The primary target is a Turris Omnia (ARMv7, 1–2 GB RAM, static musl); expensive work runs on a separate stateless worker (ADR 0010). The overall shape — access methods, storage backends, worker — is ADR 0015; the delivery plan is [`docs/roadmap.md`](../roadmap.md).

## Index

| # | Title | Status |
|---|-------|--------|
| [0001](0001-record-architecture-decisions.md) | Record architecture decisions | Accepted |
| [0002](0002-code-quality-remediation.md) | Code quality remediation: DRY/KISS/tests/CI | Superseded by issue tracker |
| [0003](0003-argon2id-password-hashing.md) | Password hashing with Argon2id | Accepted |
| [0004](0004-api-response-conventions.md) | API response conventions: envelopes, pagination, error bodies | Accepted |
| [0005](0005-share-access-scope.md) | Share access scope: entry-subtree, not storage-level | Validated |
| [0006](0006-plugin-ffi-contract.md) | Plugin FFI contract: accept Rust-ABI coupling, harden the host | Deprecated — replaced by 0010; code removed in #88 |
| [0007](0007-external-ml-provider-seam.md) | External ML provider seam: per-plugin enum, not a host trait | Deprecated — replaced by 0010; code removed in #88 |
| [0008](0008-nextcloud-connector.md) | Nextcloud connector: full remote storage backend over WebDAV | Rejected — misread of issue #1, see 0017 |
| [0009](0009-secret-key-and-at-rest-encryption.md) | One master secret key: keyed token hashing and at-rest encryption | Validated |
| [0010](0010-stateless-processing-worker.md) | Stateless processing worker (connects to core: WebSocket control, HTTP data) with static ops; core owns hashing, tree and queue | Proposed |
| [0011](0011-content-identity-single-write-path.md) | Content identity by hash; single transactional write path | Proposed |
| [0012](0012-postgresql-on-the-router.md) | PostgreSQL is the only database, also for the router | Accepted |
| [0013](0013-basic-auth-hardening.md) | Basic-auth hardening for DAV clients | Validated |
| [0014](0014-app-passwords.md) | App passwords: named per-device credentials for DAV and API clients | Validated |
| [0015](0015-target-architecture.md) | Target architecture: access methods, storage backends, external worker | Proposed |
| [0016](0016-storage-api-shares-as-auth-scope.md) | Storage API with the path as a query; shares as an auth scope | Validated |
| [0017](0017-nextcloud-photo-sync-endpoint.md) | Nextcloud-compatible endpoint for mobile photo sync | Proposed |
| [0018](0018-ftp-for-scanners.md) | FTP access for scan-to-FTP devices | Proposed |
| [0019](0019-postgresql-with-pgvector.md) | PostgreSQL with pgvector, reachable over the network | Proposed |
| [0020](0020-face-recognition-cycle.md) | Face recognition cycle: worker extracts, core decides, pgvector searches | Validated |
| [0021](0021-s3-storage-backend.md) | S3 storage backend (MinIO, Garage): DB rows as the tree, objects as the bytes | Proposed |
| [0022](0022-upnp-dlna-access-method.md) | UPnP/DLNA access method: own minimal MediaServer, flagged storages read-only, libraries from photo, audio and video tables | Proposed |
| [0023](0023-follow-external-symlinks.md) | Storage option `follow_external_symlinks`: read and write through symlinks leaving the root, authorization on the storage path | Validated |
