# 0019. PostgreSQL with pgvector, reachable over the network

Status: Proposed
Validated by: —
Date: 2026-12-27

Supersedes ADR 0012 in part: the database no longer has to run next to the
core, and it must have the `pgvector` extension. ADR 0012's "PostgreSQL only,
no SQLite" and the small pool stand.

## Context

ADR 0012 assumed PostgreSQL runs on the router next to the core. Face
recognition (ADR 0020) needs nearest-neighbour search over embeddings —
matching a new face against known people and clustering unknown faces across
the whole library. Brute force in core means loading embeddings into core's
memory (≈ 2 KB per face at 512 × f32; 200 k faces ≈ 400 MB), which the router
cannot afford. `pgvector` does it in SQL with an HNSW index.

## Decision

1. **`pgvector` ≥ 0.8 is required.** A migration runs `CREATE EXTENSION IF
   NOT EXISTS vector`; startup fails with a clear error if it is missing.
   0.8 brings `hnsw.iterative_scan`, which the face matching and clustering
   (#120) rely on to search an index past filtered-out rows.
2. **One code path**: vector search is always SQL; no in-core brute-force
   fallback, no runtime detection.
3. **The database is a network service.** The core reaches it only through
   `BYTEBURROW__DATABASE_URL` (TCP or unix socket) and assumes nothing about
   its location; the DB may run on the same host or on another one.
4. **Communication rules for a remote DB**: the pool stays small (ADR 0012);
   handlers avoid per-row query loops (N+1) — batch or join — because each
   round-trip may cross the network; TLS (`sslmode=require`) when the link is
   not trusted; the URL stays a `SecretString` (ADR 0009).
5. Tests and CI run against PostgreSQL with `pgvector` (local Postgres with
   the extension installed; CI image `pgvector/pgvector`).

## Consequences

- The router does not have to carry PostgreSQL; the core binary alone fits
  its memory budget more easily.
- The DB is a hard dependency: if it is unreachable, the service is down
  (unlike the worker, whose absence only delays processing).
- A DB host needs `pgvector` from its distribution or built for it.
- Developers need `pgvector` in their local Postgres.

## Note (2026-12-28): extension in the baseline

#93 implemented decisions 1 and 5: the baseline migration
(`src/migration/m20261228_000001_baseline.rs`) runs `CREATE EXTENSION IF NOT
EXISTS vector` first and fails the migration (and so `serve`, which migrates
on start) with "could not create the pgvector extension (ADR 0019)" when it
is not installed or the role may not create it; its `down` keeps the extension. CI runs on
`pgvector/pgvector:pg18`. The first vector column came with #120:
`face_embedding.embedding halfvec` (migration `m20261228_000005_face`, ADR
0020), with a partial HNSW index per model identity. Validated by
`tests/integration/schema_baseline_integration.rs` (the extension exists
after `up` on an empty database).
