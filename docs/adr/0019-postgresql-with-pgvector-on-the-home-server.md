# 0019. PostgreSQL with pgvector on the always-on home server

Status: Proposed
Validated by: —
Date: 2026-12-27

Supersedes ADR 0012 in part: where the database runs and which extension it
must have. ADR 0012's "PostgreSQL only, no SQLite" and the small pool stand.

## Context

ADR 0012 put PostgreSQL on the router next to the core. Face recognition
(ADR 0020) needs nearest-neighbour search over embeddings — matching a new
face against known people and clustering unknown faces across the whole
library. Brute force in core means loading embeddings into the router's
memory (≈ 2 KB per face at 512 × f32; 200 k faces ≈ 400 MB), which the Omnia
cannot afford. `pgvector` does it in SQL with an HNSW index, but it is not
packaged for TurrisOS.

The household already has an always-on machine acting as the home server
(today the desktop; later a dedicated, consolidated home server). It runs the
embedding service and llama.cpp, and can run PostgreSQL with `pgvector` from
distribution packages.

## Decision

1. **The database runs on the always-on home server, with `pgvector`
   required.** The core (router) connects to it over the LAN with
   `BYTEBURROW__DATABASE_URL`; nothing in core assumes the DB is local.
   A migration runs `CREATE EXTENSION IF NOT EXISTS vector`; startup fails
   with a clear error if the extension is missing.
2. **One code path**: vector search is always SQL (`pgvector`); there is no
   in-core brute-force fallback and no runtime detection.
3. **Supported deployments**: (a) router runs core + disks, home server runs
   PostgreSQL (+ worker, embedding service, llama.cpp); (b) everything on one
   home server. A router-only deployment without the home server is not a
   target.
4. Pool stays small (ADR 0012). On a LAN link, handlers avoid per-row query
   loops (N+1) — batch or join instead — since each round-trip now crosses
   the network.
5. Tests and CI run against PostgreSQL with `pgvector` (local Postgres with
   the extension installed; CI image `pgvector/pgvector`).

## Consequences

- The router sheds PostgreSQL's 100–200 MB and keeps only the core binary.
- The DB host is a hard dependency: if it is down, the whole service is down
  (unlike the worker, whose absence only delays processing). Acceptable for
  an always-on home server; documented for operators.
- The DB connection crosses the LAN: use `sslmode=require` or a trusted
  segment; the URL stays a `SecretString` (ADR 0009).
- Developers need `pgvector` in their local Postgres.
