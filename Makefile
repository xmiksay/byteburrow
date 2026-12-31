export CARGO_BUILD_JOBS ?= 4

.DEFAULT_GOAL := help
.PHONY: help build build-musl build-armv7 build-aarch64 cross-build cross-build-worker build-worker-musl worker-build worker-run worker-test s3-test run dev frontend-install frontend-dev frontend-build frontend-dist-stub \
        check fmt fmt-check clippy file-size-check no-tmp-check lint frontend-typecheck frontend-lint \
        test test-guard test-unit test-integration test-backend test-frontend frontend-test test-list verify coverage install-hooks \
        openapi-spec openapi-generate openapi-check \
        migrate-up migrate-down clean

OPENAPI_SPEC ?= frontend/openapi.json

help: ## Show this help
	@grep -E '^[a-zA-Z_-]+:.*?## .*$$' $(MAKEFILE_LIST) | awk 'BEGIN{FS=":.*?## "}{printf "  \033[36m%-18s\033[0m %s\n", $$1, $$2}'

## --- Build & run ---

build: frontend-build ## Build everything for release (frontend + server)
	cargo build --release

# Static release binaries (#92/#105) are built with `cross` (docker image with
# the musl C toolchain aws-lc-sys/ring need; Cross.toml passes
# CARGO_BUILD_JOBS and GIT_COMMIT into the container). Output:
# target/<TARGET>/release/byteburrow.
TARGET ?= x86_64-unknown-linux-musl

cross-build: ## Static release binary for TARGET via cross; frontend/dist must exist [TARGET=triple]
	GIT_COMMIT=$$(git rev-parse HEAD) cross build --release --locked --target $(TARGET)

build-musl: frontend-build ## Static x86_64 musl release binary (frontend embedded, via cross)
	$(MAKE) cross-build TARGET=x86_64-unknown-linux-musl

build-armv7: frontend-build ## Static ARMv7 musl release binary for the Turris Omnia (frontend embedded, via cross)
	$(MAKE) cross-build TARGET=armv7-unknown-linux-musleabihf

build-aarch64: frontend-build ## Static aarch64 musl release binary for ARM64 NAS/servers (frontend embedded, via cross)
	$(MAKE) cross-build TARGET=aarch64-unknown-linux-musl

## --- Processing worker (worker/, ADR 0010) ---

worker-build: ## Build the processing worker binary (release; no frontend needed)
	cargo build --release --locked -p byteburrow-worker

worker-run: ## Run the worker in debug mode (BYTEBURROW_WORKER__* from env / .env)
	cargo run -p byteburrow-worker

worker-test: ## Unit tests of the worker crate only (no database)
	cargo test -p byteburrow-worker

s3-test: ## Unit + contract tests of the S3 client crate only (no database)
	cargo test -p byteburrow-s3

cross-build-worker: ## Static worker binary for TARGET via cross [TARGET=triple]
	GIT_COMMIT=$$(git rev-parse HEAD) cross build --release --locked --target $(TARGET) -p byteburrow-worker

build-worker-musl: ## Static x86_64 musl worker binary (via cross)
	$(MAKE) cross-build-worker TARGET=x86_64-unknown-linux-musl

run: frontend-build ## Build and run everything in release mode
	cargo run --release -- serve

dev: frontend-dist-stub ## Run the server in debug mode (no frontend build)
	cargo run -- serve

frontend-install: ## Install frontend dependencies (nvm + npm)
	cd frontend && . "$$NVM_DIR/nvm.sh" && nvm use && npm install

frontend-dev: frontend-install ## Frontend dev server with hot reload
	cd frontend && . "$$NVM_DIR/nvm.sh" && nvm use && npm run dev

frontend-build: frontend-install ## Build the frontend for production
	cd frontend && . "$$NVM_DIR/nvm.sh" && nvm use && npm run build

frontend-dist-stub: ## Ensure frontend/dist exists (rust_embed needs the folder to compile) without a real build
	@mkdir -p frontend/dist
	@[ -e frontend/dist/index.html ] || echo '<!doctype html><title>ByteBurrow</title>' > frontend/dist/index.html

## --- OpenAPI / typed client ---

openapi-spec: frontend-dist-stub ## Dump the OpenAPI spec from the Rust code to frontend/openapi.json
	cargo run --quiet -- openapi > $(OPENAPI_SPEC)
	@echo "Wrote $(OPENAPI_SPEC)"

openapi-generate: openapi-spec frontend-install ## Refresh the spec and regenerate the TS client types
	cd frontend && . "$$NVM_DIR/nvm.sh" && nvm use && npm run generate
	@echo "Regenerated frontend/src/api/schema.d.ts"

openapi-check: frontend-dist-stub ## Fail if the committed spec has drifted from the Rust code
	@cargo run --quiet -- openapi > target/openapi-current.json
	@if ! diff -q $(OPENAPI_SPEC) target/openapi-current.json >/dev/null; then \
		echo "ERROR: $(OPENAPI_SPEC) is stale — run 'make openapi-generate' and commit the result."; \
		diff $(OPENAPI_SPEC) target/openapi-current.json | head -40; \
		exit 1; \
	fi
	@echo "OpenAPI spec is in sync with the Rust code."

## --- Quality gates ---

check: frontend-dist-stub ## Fast workspace typecheck (no codegen)
	cargo check --workspace

fmt: ## Apply rustfmt to the whole workspace
	cargo fmt --all

fmt-check: ## Check formatting without modifying files
	cargo fmt --all -- --check

clippy: frontend-dist-stub ## Lint the whole workspace, deny warnings
	cargo clippy --workspace --all-targets -- -D warnings

frontend-typecheck: frontend-install ## Type-check the frontend (vue-tsc --noEmit)
	cd frontend && . "$$NVM_DIR/nvm.sh" && nvm use && npm run typecheck

frontend-lint: frontend-install ## Lint the frontend (ESLint, flat config)
	cd frontend && . "$$NVM_DIR/nvm.sh" && nvm use && npm run lint

file-size-check: ## Fail on a source file over 400 lines (src/, worker/src/, s3/src/, frontend/src/; exemptions in the script)
	scripts/check-file-size.sh

no-tmp-check: ## Fail on Rust code using the system temp dir — tests use scratch_dir under target/ (#151)
	scripts/check-no-tmp.sh

lint: fmt-check clippy file-size-check no-tmp-check openapi-check frontend-typecheck frontend-lint ## fmt-check + clippy + file-size cap + no-/tmp check + openapi drift check + frontend typecheck + frontend lint

## --- Tests ---

# Every cargo test target runs against the *test* database: scripts/test-db.sh
# exports DATABASE_URL from TEST_DATABASE_URL (env or .env; CI's DATABASE_URL
# otherwise) and refuses any database whose name does not end in `_test`.
# T=<filter> narrows a run to tests whose name contains it, e.g.
# `make test-integration T=dav`, `make test-unit T=rate_limit`.
T ?=
CARGO_TEST = scripts/test-db.sh cargo test --workspace

test-guard: ## Self-check the *_test database guard (scripts/test-db.sh)
	scripts/test-db-guard-check.sh

test-unit: frontend-dist-stub ## Lib unit tests (in-module #[cfg(test)]; DB-backed ones use TEST_DATABASE_URL) [T=filter]
	$(CARGO_TEST) --lib $(T)

test-integration: frontend-dist-stub ## Integration tests (the one tests/integration binary, local Postgres) [T=filter]
	$(CARGO_TEST) --test integration $(T)

test-backend: frontend-dist-stub ## Unit + integration tests in one cargo run, no frontend [T=filter]
	$(CARGO_TEST) --lib --test integration $(T)

test-list: frontend-dist-stub ## List all Rust tests (unit + integration) without running them [T=filter]
	$(CARGO_TEST) --lib --test integration $(T) -- --list

test-frontend: frontend-install ## Frontend unit tests (Vitest)
	cd frontend && . "$$NVM_DIR/nvm.sh" && nvm use && npm run test

frontend-test: test-frontend # Alias of test-frontend

test: test-guard test-unit test-integration test-frontend ## Full gate: guard self-check + unit + integration + frontend

verify: lint test ## Pre-"done" gate: lint + all tests

coverage: frontend-dist-stub ## Generate an HTML coverage report (cargo-llvm-cov) into coverage/
	scripts/test-db.sh cargo llvm-cov --workspace --lib --html --output-dir coverage
	@echo "Report: coverage/html/index.html"

install-hooks: ## Wire up the repo's git hooks (pre-push: run tests before pushing)
	git config core.hooksPath .githooks
	@echo "Git hooks installed (core.hooksPath=.githooks)"

## --- Database ---

migrate-up: ## Apply pending database migrations
	cargo run -- migrate up

migrate-down: ## Roll back the last database migration (asks for confirmation; drops its tables/columns)
	cargo run -- migrate down

## --- Cleanup ---

clean: ## Remove build artifacts (cargo + frontend dist)
	cargo clean
	rm -rf frontend/dist
