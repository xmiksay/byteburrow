# 0012. PostgreSQL is the only database, also for the router

Status: Accepted
Validated by: all entities and migrations are PostgreSQL-only; `tests/integration/db_pool_integration.rs` (a capped pool queues instead of opening a connection), the `config` unit tests (the pool split adds up, the web pool's minimum) and `job::runner` tests (the runner's pool outlives the runtime that spawned it)
Date: 2026-12-27

## Context

The core is targeted at a Turris Omnia (1–2 GB RAM). PostgreSQL costs roughly
100–200 MB resident plus one backend process per pooled connection; SQLite
would be cheaper. The schema relies on PostgreSQL features: `uuid[]` arrays
(`shared.user_ids`, `shared.group_ids`, `meta.tags`), `pgvector` embeddings,
`ON CONFLICT` upserts and row-level queue semantics (ADR 0010).

## Decision

PostgreSQL is the only supported database. No SQLite backend. Where it runs
— on the router or on another host, with `pgvector` — is
[0019](0019-postgresql-with-pgvector.md).

To bound its cost the core caps its connections explicitly instead of sqlx's
default of 10: `BYTEBURROW__DB_MAX_CONNECTIONS` (default 4; idle connections
close after 5 min) is the process's connection budget, split into two
`crate::connect` pools — the task runner's own (`TASK_CONCURRENCY + 1`,
opened on the runner's runtime, since a sqlx connection is bound to the
runtime that opened it) and the web runtime's (the rest; startup refuses
fewer than 2). The admin CLI commands use a pool of 2. The deployment docs
give a low-memory `postgresql.conf` profile (`shared_buffers`, `work_mem`,
`max_connections`) and RSS measurements
([`docs/deployment-omnia.md`](../deployment-omnia.md)).

## Consequences

- One SQL dialect, no feature emulation; array columns and upserts stay.
- A router running Postgres carries its footprint; memory budgeting for the
  core (streaming I/O, no image work — ADR 0010/0011) has to leave room for
  it.
- Revisit only with measurements from the router showing Postgres as the
  limiting factor.
