# 0002. Code quality remediation: DRY / KISS / tests / CI

Status: Superseded by issue tracker
Date: 2026-07-18

## Context

A code-quality audit (DRY, KISS, test coverage, CI, docs) found no CI, almost
no tests, no frontend lint or test tooling, oversized handler files and
repeated lookup boilerplate. Mechanical fixes that matched an existing hard
rule in `CLAUDE.md` (fmt/clippy clean, no `unwrap` on I/O paths, dead modules
removed, one GNU `Makefile` instead of `cargo-make`, `CLAUDE.md` split into a
lean brief plus `docs/architecture.md`) were applied at once; the rest was
proposed for review.

## Decision

Six items were accepted as scope:

1. Split the oversized storage handler file by responsibility.
2. Extract the repeated `find_by_id(..).ok_or_else(not_found)` lookup of
   `web/{user,group,tag}.rs` — a helper only, explicitly no generic CRUD trait.
3. Centralise the plugin FFI constructor in a macro.
4. Test coverage: unit tests for pure logic first, then integration tests
   against a real Postgres.
5. CI: fmt, clippy `-D warnings`, the tests and the frontend typecheck on
   every push.
6. Frontend lint and test tooling (ESLint, vitest).

## Consequences

This record is an audit backlog, not a design decision, so it is closed and
its items live in the issue tracker:

- Done: item 4 (unit tests and one integration binary, `tests/integration/`),
  item 5 (GitHub Actions, `.github/workflows/ci.yml`; coverage is
  `make coverage`, run locally; `make install-hooks` wires a pre-push hook
  that runs the tests), item 6 (ESLint + vitest in `frontend/package.json`),
  item 1 (`src/web/storage/` split, and the 400-line file cap of `make lint`,
  #91).
- Obsolete: item 3 — the plugin system was removed (#88, ADR 0010).
- Open, tracked as an issue: item 2.
