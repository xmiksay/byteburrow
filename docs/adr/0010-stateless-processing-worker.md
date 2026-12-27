# 0010. Stateless processing worker with static plugins; core owns hashing, tree and queue

Status: Proposed — stays Proposed until a prototype confirms the design in code
Validated by: —
Date: 2026-12-27

## Context

The core must run on a Turris Omnia (ARMv7, 1–2 GB RAM, static musl). Today the
job runner does all heavy work in-process: full image decodes for thumbnails
(3× per image), and the classifier pipeline loaded as cdylib plugins via
`libloading` (ADR 0006) — face detection, face embedding (local ONNX or HTTP,
ADR 0007), colour classification and Ollama keyword extraction. On a static
musl build `dlopen` does not work, so the plugins cannot load on the target at
all, and the decodes alone can exhaust RAM (≈100 MB per 24 MP photo per job).
The job queue is an in-memory `mpsc` channel: lost on restart, silently drops
jobs when full.

A PC on the LAN already runs the face-embedding service and will run llama.cpp
(vision) for keyword extraction.

## Decision

1. **Core (Turris) keeps everything that needs context**: file tree and entry
   rows, SHA-256 hashing (streamed), EXIF, reverse geocoding, face matching,
   permissions, and the durable processing queue. **Dedup happens here**:
   per-content work is keyed by hash, so a copy or move never reaches the worker.
2. **Durable queue in core**: table `task(id, hash, kind, status, attempts,
   next_attempt_at, last_error, created_at)`, unique `(hash, kind)`. Enqueued
   after hashing when the hash has no result of that kind yet. A core job loop
   (concurrency 1 on the Omnia) picks due tasks, calls the worker, stores the
   result, or schedules a retry with exponential backoff. Survives restarts;
   nothing is dropped.
3. **`byteburrow-worker` is stateless and context-free** — a pure request →
   response service. No DB, no queue, no hashes, no paths, no knowledge of
   users or storages, no config from core (its own env only: embed-service URL,
   llama.cpp URL, model settings). Core pushes; the worker only answers:
   - `POST /thumbnails` — body: image bytes (streamed) → the thumbnail sizes
     (WebP), decoded once, sized large → small.
   - `POST /analyze?ops=faces,colors,keywords` — body: image bytes → JSON
     `{faces: [{bbox, embedding, model_id, model_version, dim}], colors,
     keywords}`. Internally it decodes once, detects faces, crops, calls the
     existing face-embed HTTP service, downscales for llama.cpp
     (`/v1/chat/completions`, OpenAI-compatible) — orchestration of its own
     sub-services is allowed, state is not.
   - `GET /health` — capabilities + model identities.
   Optional shared bearer token (core → worker) for LAN hardening.
4. **Worker offline → wait.** Core does no image work; tasks stay queued with
   backoff, the frontend shows a placeholder until the thumbnail exists.
5. **Plugins live inside the worker, statically compiled — no `dlopen`.**
   The plugin model is kept as designed: the `ClassifierPlugin` trait,
   multi-pass pipeline with dependencies (detect → embed), result merging and
   `init(config)` (config from the worker's env). What changes:
   - plugins are ordinary modules of the worker crate, each behind a cargo
     feature; registration is static, there is no FFI, no `unsafe`, no Rust-ABI
     coupling and no `byteburrow-plugin-api` cdylib contract;
   - the pipeline **decodes the image once** and hands plugins the decoded
     image (`&RgbImage`) plus the results of earlier passes (e.g. face crops)
     instead of raw file bytes — the decode count drops from ~6 to 1 per image;
   - heavy models stay separate HTTP services (face-embed, llama.cpp) and the
     plugin is a thin client; **out-of-tree extensibility is HTTP**, not `.so`:
     a third-party model is a service the worker calls, or a whole alternative
     worker implementing the same stateless contract.
   Removed from core: `src/plugin`, `libloading`, `plugin_dir`,
   `make build-plugins`, `BYTEBURROW__PLUGIN__*`, the `image` crate. Core
   config gains `WORKER_URL` (+ optional token, a `SecretString`).
   **Worker layout is flat and minimal** — one crate, no plugin-api crate,
   no registry/loader layer, no per-plugin crates:
   ```
   worker/src/
     main.rs       env config, axum routes (/thumbnails, /analyze, /health)
     pipeline.rs   Plugin trait, decode once, run enabled plugins in order
     thumbs.rs     thumbnail sizes
     faces.rs      detect + crop + embed-service client
     colors.rs     colour classification
     keywords.rs   llama.cpp client
   ```
   A "plugin" is just a type implementing `Plugin` listed in `pipeline.rs`
   behind its cargo feature; shared HTTP plumbing stays in the module that uses
   it until a second user appears.
6. `POST /api/face/rematch` becomes a queued core job instead of running inside
   the request.

Supersedes ADR 0006 (plugin model kept, FFI loading dropped) and ADR 0007 (once Accepted).

## To validate in the prototype before accepting

- Streaming a large original from core to the worker keeps Omnia memory
  flat (local storage in phase 2; an S3-backed object later, ADR 0015).
- One `/analyze` round-trip per image is fast enough; timeouts for llama.cpp
  sized so a slow keyword call doesn't block faces (split ops if not).
- Pipeline passes the decoded image between plugins without copies; peak
  worker memory per image ≈ one decode.
- Thumbnail response shape (multipart vs. one size per call) — pick the one
  that keeps core code simplest.

## Consequences

- The Omnia build drops `image`, `libloading`, the plugin API and every ML
  dependency; peak memory is bounded by streaming I/O, not image size.
- The worker is trivially replaceable/scalable and testable in isolation; core
  has no new inbound internal API to secure.
- Retries, backoff and ordering live in core (simple, single loop).
- Processing is eventually consistent; a powered-off PC means no new
  thumbnails or classification until it returns.
- Adding a classifier means a worker module + rebuild (same effort the
  Rust-ABI cdylibs already required, since host and plugin had to share
  rustc); runtime `.so` loading is given up deliberately. If third-party
  binary plugins are ever needed, that is a new ADR with a C-stable ABI.
- Re-processing after a model change = re-enqueue tasks of that `kind`.
