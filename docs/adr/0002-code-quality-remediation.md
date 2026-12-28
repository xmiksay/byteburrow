# 0002. Code quality remediation: DRY / KISS / tests / CI

Status: Superseded by issue tracker (2026-12 review)
Date: 2026-07-18

## Context

A code-quality audit (DRY, KISS, test coverage, CI, docs) was run as a follow-up to the earlier "DRY & KISS cleanup pass" (commit `3d3fea4`). This ADR records what the audit fixed immediately (mechanical, low-risk, matched an existing hard rule in `CLAUDE.md`) versus what it proposes for review (judgment calls, larger effort, or scope the audit shouldn't decide unilaterally).

## Already fixed (this pass)

- **`cargo fmt --all` / `cargo clippy --workspace --all-targets -- -D warnings`**: now 0 diffs / 0 warnings across the main crate, all 5 plugin crates, `byteburrow-plugin-api`, and the standalone `plugins/face-embedder/service`.
- **Removed dead `plugin-contactlist` feature** (`Cargo.toml`, `src/lib.rs`, `src/migration/mod.rs`): it gated `src/plugins/contactlist.rs`, which was never committed — broke `cargo fmt` outright and any `--features plugin-contactlist` / `--all-features` build. The already-applied `contact` entity/migration (`src/entity/contact.rs`, `m20220101_000016_contact`) were left in place since the migration is already applied to real schemas; they're orphaned (no handler references `entity::contact`) but harmless. Revisit if the contact-list feature is ever picked back up.
- **`plugins/face-embedder/service/Cargo.toml`**: added an empty `[workspace]` table. It was `exclude`d from the root workspace but, contrary to intent, Cargo still refused to lint it standalone ("believes it's in a workspace when it's not") — so it was silently unchecked by both the root and standalone clippy/fmt runs. Now lintable.
- **Three `.unwrap()`-on-I/O-path panics** (violates the hard `CLAUDE.md` rule: no unwrap/expect/panic reachable from I/O/user input):
  - `src/storage/hash.rs::calculate_hash` — `metadata().modified()` unwrap → propagated with `?`.
  - `src/storage/mod.rs::get_parent_id` and `::ensure_entry` — `.ok()...unwrap()` (the `.ok()` looked defensive but the trailing `.unwrap()` negated it) → `.unwrap_or_else(|| Utc::now().naive_utc())`, consistent with the existing fallback intent.
  - `src/job/mod.rs::run` — bare `.unwrap()` on `semaphore.acquire_owned()` → `.expect("semaphore is never closed")`, documenting the invariant instead of hiding it.
- **Removed two orphaned zero-byte modules**, `src/thumbnail/mod.rs` and `src/upnp/mod.rs` — neither was ever declared in `src/lib.rs` (confirmed via `cargo build --workspace` before/after removal); not to be confused with the real, in-use `src/storage/thumbnail.rs` and `src/web/upnp/mod.rs`.
- **Replaced `cargo-make` with a plain GNU `Makefile`** (`Makefile.toml` removed) — see `/make` skill output; consolidates all dev commands (build/run/lint/test/migrate) under one tool per the workspace's "use the Makefile, not ad-hoc commands" rule.
- **Split `CLAUDE.md` into a lean brief + `docs/architecture.md`** (275 → 67 lines): the module map, OpenAPI tag table, application flow, and key-pattern write-ups moved to `docs/architecture.md`; `CLAUDE.md` keeps the overview, `make`-based commands, env vars, and a pointer. Fixed drift found in the process: the `src/entity/` list was missing `contact`/`face_reference`/`meta`; `src/job/` still described the old `CheckFile`/`ChangedHash` job types instead of the current `Job::ProcessFile { mode: ProcessMode }`; `plugins/` only listed `exif-classifier`, missing the 4 plugins added since (`face-detector`, `face-embedder`, `keyword-extractor`, `color-classifier`).

## Proposed (open — accept/reject/defer per item)

1. **Split `src/web/storage.rs`** (1948 lines, 24 handlers — over the 400-line cap). Root cause is breadth (entry/directory/share/thumbnail handlers all in one file), not duplication — the storage-lookup + permission-check boilerplate already goes through shared helpers (`storage_lookup_err`, `require_storage_access`). Proposed split: `storage/handlers/{meta_thumb,entry,directory,share}.rs`.
2. **Extract `find_or_404<E: EntityTrait>(db, id, label)`** for `web/user.rs`, `web/group.rs`, `web/tag.rs`, which each repeat `Entity::find_by_id(id).one(&db).await?.ok_or_else(|| not_found(...))?` 3× per file. Explicitly **not** proposing a generic CRUD trait beyond this — three resources with different per-entity validation/conflict rules would make a full CRUD abstraction a KISS violation for the size of this codebase.
3. **Add a `declare_plugin!` macro** to `byteburrow-plugin-api`, centralizing the identical `#[no_mangle] extern "C" fn byteburrow_create_plugin` FFI constructor currently copy-pasted across all 5 plugin crates. This is an `unsafe` ABI boundary — centralizing it prevents copy-paste drift (wrong signature, missing `#[no_mangle]`) as more plugins are added.
4. **Test coverage** — currently 5 `#[test]` functions total, all in `src/storage/content_type.rs`; zero integration tests; zero frontend test infrastructure (no vitest/jest, no `.spec.ts` files). Proposed priority order for first tests (pure logic first, cheapest to isolate):
   - `src/auth/mod.rs` (token issuance/validation/revocation, password hashing) — security-critical and mostly DB-isolable.
   - `src/plugin/mod.rs` (`classify_file`, `MergedClassification::absorb`) — pure multi-plugin merge/dependency-resolution logic.
   - `src/job/mod.rs` (`should_classify`, `is_image_file`) — pure gating logic.
   - `src/storage/hash.rs::calculate_hash`.
   - Integration tests (real Postgres via `docker-compose.yml`) for `web/storage.rs` handlers once split per (1).
5. **CI** — no pipeline exists (no `.github/workflows`, no `.gitlab-ci.yml`), despite the project's `documentation` field pointing at GitLab. Proposed minimal pipeline: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, plus frontend `vue-tsc --noEmit` and (once added per item 6) `vitest run`.
6. **Frontend lint/test tooling** — no ESLint config exists despite `CLAUDE.md` requiring `npm run lint` as part of the lint-clean bar; no test framework installed. Add ESLint (flat config, Vue 3 + TS rules) and vitest, starting with `frontend/src/services/storage.ts` and `composables/useAuth.ts` (real branching logic, currently zero coverage).

## Consequences

Items 1–3 are internal refactors with no behavior change — safe to schedule independently. Items 4–5 are the highest-leverage risk reduction (the auth and core storage code paths are the most complex and currently have the least safety net) but require real implementation time, not a mechanical pass. Item 6 brings the frontend up to the same lint-clean standard already enforced on the backend. None of these are blocking — this ADR exists so they're tracked as accepted scope rather than lost as a one-off audit comment.

## Update — 2026-07-19

Items 4 and 5 partially landed:

- **Unit tests** added for the first three items in the item-4 priority list — `src/auth/mod.rs` (`hash_string`, `extract_token` credential-source priority), `src/plugin/mod.rs` (`MergedClassification::absorb` merge/overwrite semantics), `src/job/mod.rs` (`should_classify`, `is_image_file`) — 20 new tests, 25 unit tests total (`make test-unit`).
- **First integration test** added: `tests/auth_integration.rs` exercises `Auth` against a real Postgres (login success/failure/disabled-user, token create/authenticate/revoke, revoke-all) — 7 tests, `make test-integration`. `storage/hash.rs::calculate_hash` (item 4's last bullet) and the `web/storage.rs` handler tests (blocked on item 1's split) are still open.
  - Gotcha for future integration tests in this crate: don't put a shared `DatabaseConnection` behind `#[tokio::test]` (each test gets its own per-test runtime that's dropped after the test, killing the pool's background tasks and hanging any later test that reuses it). Use a single process-lifetime `tokio::runtime::Runtime` static instead — see `tests/auth_integration.rs`.
- **CI** (item 5) added: `.gitlab-ci.yml` runs `fmt-check` + `clippy` + `frontend-typecheck` + `test-unit`/`test-integration` (with a `postgres:15` service) on every push/MR; a `coverage` job (`cargo-llvm-cov`) runs only on tag pipelines and publishes an HTML report artifact. *(A GitHub Actions pipeline at `.github/workflows/ci.yml` mirrors this since the 2026-09 audit wave. 2026-12-28: `.gitlab-ci.yml` was removed in #92 — CI is GitHub Actions only, and coverage is `make coverage`, run locally; the tag-only coverage job has no replacement.)*
- Also added, not originally scoped by this ADR but needed to make "tests run before push" actually true locally: `.githooks/pre-push` (wired up via `make install-hooks`) runs `make test-unit` before every push.

## Update — 2026-09 (audit wave)

The test-infra item outgrew this ADR's scratch-note scope; current state:

- Item 4 (tests): integration suites now cover web handlers, sharing/access-control, path-traversal regressions, DAV gateways, rate limiting, storage hashing/scan, and the contacts/faces management API (`tests/face_management_integration.rs`); unit tests cover auth, plugin pipeline, job runner, storage hashing, face matching, and the re-match engine.
- Items 1–3 and 6 remain open; tracked under the umbrella issues rather than this ADR.

## Review — 2026-12

This record is an audit backlog with progress updates, not a decision, so it
is closed rather than kept as an open ADR. State checked against the code:

- Done: item 3 (`declare_plugin!`, though ADR 0010 deletes the plugin system),
  item 4 (17 integration suites, unit tests), item 5 (GitHub Actions; the GitLab
  CI file was removed in #92), item 6 (ESLint + vitest in `frontend/package.json`).
- Open, moved to issues: item 1 — `src/web/storage.rs` is now 2705 lines
  (was 1948 when proposed), and 15 more files exceed the 400-line cap; item 2 —
  `find_by_id(..).ok_or_else(not_found)` is still repeated 3–4× in
  `web/{user,group,tag}.rs`.
