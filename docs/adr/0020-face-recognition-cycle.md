# 0020. Face recognition cycle: worker extracts, core decides, pgvector searches

Status: Proposed
Validated by: —
Date: 2026-12-27

## Context

Today the job runner detects faces and computes embeddings in-process
(plugins, ADR 0006/0007), stores them as `bytea` in `face_reference`, and
matches them in Rust (`src/face_match.rs`: best exemplar per contact,
threshold + margin, same model only). With ADR 0010 the extraction moves to a
stateless worker that pulls tasks from core, and ADR 0019 makes `pgvector`
available. Who decides which person a face belongs to — and where its data
lives — must be fixed so the worker stays context-free.

## Decision

1. **Worker extracts, core decides.** The worker returns, per image, faces
   `{bbox, embedding, model_id, model_version, dim}` (plus colours and
   keywords for the same task). It never sees contacts, confirmations or
   other faces. Assigning a face to a person needs that context and therefore
   happens only in core.
2. **Typed results, no plugin blob.** Core validates the result and stores it
   in typed tables in one transaction: faces in `face_reference` (unique
   `(hash, face_index)`, upsert), keywords and colours in `meta`. A worker
   result is not written as opaque "plugin data"; a new op that core must not
   interpret gets its own ADR (and, if needed, a generic `analysis(hash, kind,
   model, data jsonb)` table then — not before).
3. **Embeddings are `halfvec`** (pgvector, half precision — half the size of
   `f32`, accuracy loss irrelevant for cosine matching). Each embedding
   carries `model_id`, `model_version`, `dim`; embeddings of different models
   are never compared. Search uses a partial HNSW index per model
   (`USING hnsw ((embedding::halfvec(N)) halfvec_cosine_ops) WHERE
   model_id = … AND model_version = …`), created by core when a model
   identity is first seen.
4. **Matching (core, SQL)**: for a new face, a kNN query over *confirmed*
   faces of the same model returns the nearest exemplars per contact; the
   existing rule decides — best similarity ≥ threshold and ≥ margin ahead of
   the best *different* contact (`FACE_MATCH_THRESHOLD`/`_MARGIN`). A match is
   a **suggestion** (`contact_id` set, `confirmed = false`).
5. **User feedback closes the loop**: confirming makes the face an exemplar;
   rejecting or assigning manually sets `pinned` (never re-suggested).
   Each confirmation enqueues a core `rematch` task (ADR 0010 decision 6) that
   re-matches unconfirmed, unpinned faces of that model in batches.
6. **Unknown-face clustering (core, SQL)**: a core task groups unconfirmed
   faces without a suggestion by kNN neighbours above the threshold
   (union-find over neighbour pairs, in batches); the UI offers a cluster as
   "who is this?" and naming it confirms all its faces at once.
7. **Model change** = new model identity: core re-enqueues `analyze` for all
   hashes; old-model faces stay until the new ones exist, then are deleted;
   exemplars must be re-confirmed (assisted by clustering), because vectors of
   two models are not comparable.

## To validate in code before accepting

- A face matched by SQL kNN gets the same decision as `face_match::match_embedding`
  on the same data (threshold, margin, cross-model exclusion).
- Rematch and clustering over 200 k faces finish in batches without loading
  all embeddings into core memory.
- A pinned face is never re-suggested; a revoked confirmation stops being an
  exemplar.

## Consequences

- The worker stays a pure function of the image; the face pipeline can be
  re-run (new model) without touching core logic.
- `face_match.rs` shrinks to the decision rule over SQL results; the
  in-memory exemplar scan disappears.
- Matching quality depends on confirmed exemplars; clustering makes building
  them cheap.
- Requires `pgvector` (ADR 0019).
