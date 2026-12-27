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
   in typed tables in one transaction: faces in `face` (unique
   `(hash, face_index)`, upsert) and `face_embedding` (decision 3), keywords and colours in `meta`. A worker
   result is not written as opaque "plugin data"; a new op that core must not
   interpret gets its own ADR (and, if needed, a generic `analysis(hash, kind,
   model, data jsonb)` table then — not before).
3. **A face and its embeddings are separate rows; several models coexist.**
   - `face(id, hash, face_index, bbox, contact_id, confirmed, pinned)` — the
     detected face and the user's decision about it. Model-independent.
   - `face_embedding(face_id, model_id, model_version, dim, embedding
     halfvec)`, unique `(face_id, model_id, model_version)` — one row per
     model that embedded the face. `halfvec` (half precision) halves the size;
     the accuracy loss is irrelevant for cosine matching.
   - Embeddings of different models are never compared. Search uses a
     partial HNSW index per model (`USING hnsw ((embedding::halfvec(N))
     halfvec_cosine_ops) WHERE model_id = … AND model_version = …`), created
     by core when a model identity is first seen.
   - Queue dedup is per model: `task(hash, kind, model)`, so adding a model
     enqueues only that model's work; detection and other ops are not
     repeated.
   - **One active model decides** (core config `FACE_MODEL`). Other models'
     embeddings are stored and indexed but only used once made active — e.g.
     to compare quality before switching. No voting across models.
   - The same pattern serves other embedding kinds later (e.g. whole-image
     embeddings for semantic search: `image_embedding(hash, model, …)`).
4. **Matching (core, SQL)**: for a new face, a kNN query over the active
   model's embeddings of *confirmed* faces returns the nearest exemplars per contact; the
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
7. **Model change** = a new model identity: core enqueues that model's
   embedding tasks for all images with faces; the claimed task carries the
   stored bboxes, so the worker only crops and embeds — detection is reused. Confirmations live on `face`, so
   every confirmed face automatically becomes an exemplar for the new model —
   **nothing has to be re-confirmed**. Once the new model covers the library
   it is made active; the old model's rows and index are dropped when no
   longer wanted. A change of the *detector* produces new `face` rows; core
   carries `contact_id`/`confirmed`/`pinned` over to the new face with the
   best bbox overlap (IoU ≥ 0.5) on the same image, the rest go to
   clustering.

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
  them cheap, and they survive model changes.
- Storage grows with every kept model (≈ 1 KB per face per 512-dim
  `halfvec` model); dropping a retired model is a single delete + index drop.
- Requires `pgvector` (ADR 0019).
