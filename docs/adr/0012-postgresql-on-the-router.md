# 0012. PostgreSQL stays the only database, also on the router

Status: Accepted
Validated by: current code — all entities and migrations are PostgreSQL-only
Date: 2026-12-27

## Context

The core is targeted at a Turris Omnia (1–2 GB RAM). PostgreSQL costs roughly
100–200 MB resident plus one backend process per pooled connection; SQLite
would be cheaper. The schema relies on PostgreSQL features: integer arrays
(`shared.user_ids`, `shared.group_ids`, `meta.tags`), `bytea` embeddings,
`ON CONFLICT` upserts and, with ADR 0010, row-level queue semantics.

## Decision

PostgreSQL remains the only supported database, including on the router. No
SQLite backend. To bound its cost on the router the core caps the connection
pool explicitly (small fixed `max_connections`, e.g. 4) instead of sqlx's
default of 10, and deployment docs give a low-memory `postgresql.conf`
profile (`shared_buffers`, `work_mem`, `max_connections`).

## Consequences

- One SQL dialect, no feature emulation; array columns and upserts stay.
- The router carries the Postgres footprint; memory budgeting for the core
  (streaming I/O, no image work — ADR 0010/0011) has to leave room for it.
- Revisit only with measurements from the router showing Postgres as the
  limiting factor.

## Review (2026-12-27)

Superseded in part by ADR 0019: the database is a network service that need
not run on the router, and it requires `pgvector` (face search, ADR 0020). "PostgreSQL only" and
the small pool stand.

## Note (2026-12-28): pool cap implemented

#92 implemented the pool knob: `BYTEBURROW__DB_MAX_CONNECTIONS` (default 4;
idle connections close after 5 min) is the process's connection budget, split
into two `crate::connect` pools — the task runner's own
(`TASK_CONCURRENCY + 1`, opened on the runner's runtime, since a sqlx
connection is bound to the runtime that opened it) and the web runtime's (the
rest; startup refuses fewer than 2). The admin CLI commands use a pool of 2.
Validated by `tests/integration/db_pool_integration.rs` (a capped pool queues
instead of opening a connection), the `config` unit tests (the split adds up,
the web pool's minimum) and `job::runner` tests (the runner's pool outlives
the runtime that spawned it). The low-memory
`postgresql.conf` profile and RSS measurements are in
[`docs/deployment-omnia.md`](../deployment-omnia.md).
