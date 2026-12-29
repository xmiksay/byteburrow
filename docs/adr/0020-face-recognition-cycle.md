# 0020. Face recognition cycle: worker extracts, core decides, pgvector searches

Status: Validated
Validated by: `tests/integration/face_matching_integration.rs`
(`the_sql_decision_equals_the_reference_rule` — the SQL decision, run
through the model's HNSW index (asserted with `EXPLAIN`) past more nearer
unconfirmed faces than exemplars, equals `face_match::match_embedding` on
the same data: threshold, margin, another model's exemplar ignored;
`a_runner_up_the_walk_misses_leaves_the_face_undecided` — the margin fails
closed; `rematch_walks_batches_never_touches_pinned_and_drops_revoked_exemplars`
— keyset batches smaller than the candidate set, a pinned face never
re-suggested, a revoked confirmation no longer an exemplar;
`clustering_links_unknown_neighbours_in_batches` — clustering in keyset
batches, only face ids held in core),
`tests/integration/face_worker_integration.rs` (worker result validated,
stored, matched; one HNSW index per model identity; a second model's task
carries the stored faces; GC; core never runs `faces`),
`tests/integration/face_cluster_scope_integration.rs` (ContentAccess on the
cluster API), `worker/src/ops/faces/` unit tests (alignment, YuNet decoding,
model cache digests)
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
   *Note (2026-12-29, #121):* colours and keywords are not part of the
   `faces` task; they come from the separate worker-only `analyze` task
   (ADR 0010 amendment, #121).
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

## Implementation (#120)

- **Models**: detection YuNet (`yunet/2023mar`, OpenCV Zoo, MIT); active
  embedder SFace (`sface/2021dec`, 128-dim, Apache-2.0) on a 112×112 crop
  aligned by a 5-point similarity transform; optional FaceONNX ResNet-27
  (`faceonnx-recognition-resnet27/1`, 512-dim, local file only — unverified
  provenance). All on tract (pure Rust, CPU) in the worker; YuNet and SFace
  are downloaded from pinned Hugging Face revisions and SHA-256-checked
  (`worker/README.md`). `services/face-embed` is gone.
- **Task**: worker-only `faces`, one per (image, model) — params key
  `model_id/model_version`, queued for the thumbnail image types, for the
  active model and `FACE_MODELS`; a model queued for the first time gets
  `face_backfill`, which queues it for every stored image except those
  another model's done task found no faces in (detection is
  model-independent — decision 7's "all images with faces", plus the
  images no model has looked at yet). Core assigns a
  task only to a worker that announced the model (`hello.models`); when the
  image has `face` rows the assignment carries them (decision 7), and a
  result whose faces do not pair one-to-one with the stored ones is
  refused (409) so the retry embeds the stored ones — by position when the
  result echoes the stored boxes, otherwise (a result of the worker's own
  detection, raced by another model's stored faces) by bbox IoU ≥ 0.5, the
  overlap decision 7 uses. Results are validated (`FacesResult::validate`: model and
  dimension, finite, unit norm, coordinates 0..1, ≤ 100 faces).
- **Schema**: `face` (normalised bbox, 5 landmarks, score, detector
  identity, decision columns, `cluster_id`) and `face_embedding` as in
  decision 3; the index is `idx_face_embedding_hnsw_<hash of the identity>`,
  created on first store with literals from the known-model table only.
  The detector-change carry-over of decision 7 (IoU ≥ 0.5) is not built:
  there is one detector so far.
- **Matching**: per candidate, two kNN lookups through the active model's
  partial HNSW index (`hnsw.iterative_scan = strict_order`, walking past
  unconfirmed rows): the nearest confirmed exemplar, and the nearest
  confirmed exemplar of a different contact — exactly the two inputs
  `face_match::decide` needs, at O(log exemplars) per candidate instead of
  a scan of every exemplar (naming a cluster confirms many at once).
  Approximate like any HNSW search: an exemplar the graph walk misses (or
  beyond `hnsw.max_scan_tuples`) does not count. A missed best contact only
  loses a match, but a missed runner-up would skip the margin guard, so the
  margin fails closed: when the second lookup finds nothing while the
  model's exemplars name more than one contact, the face stays undecided
  (no suggestion) rather than suggested unguarded. Thresholds default per
  model (SFace 0.363 — OpenCV's —, FaceONNX 0.8; margin 0.05);
  `FACE_MATCH_THRESHOLD`/`_MARGIN` override them for the active model. New
  faces are matched in the transaction that stores them.
- **Clustering**: the `face_cluster` core task links each unknown face to its 10 nearest unknown
  neighbours above the threshold through the HNSW index
  (`hnsw.iterative_scan`), union-find over ids, clusters ≥ 2 stored as
  `face.cluster_id` — an opaque id derived (SHA-256) from the oldest face's
  id, stable while it roots the cluster, never a face id a share recipient
  could not see otherwise. Memory: the embeddings are read in keyset
  batches and never held in core, but the union-find keeps every linked
  unknown face's id for the whole pass — an O(unknown faces) id footprint,
  about 10 MB at 200 k faces; accepted (ids only, freed when the pass
  ends). Debounced: a stored result queues it due in
  `CLUSTER_DEBOUNCE_SECS` (60 s) and never postpones a pending run, a user
  decision brings it forward to now. API: list clusters (with a `revision`,
  a digest of the member ids the caller sees), name one (confirms every
  face the caller may write; 409 unless the `revision` still matches, so a
  cluster that grew or merged since it was shown is never confirmed
  unseen; the check and the update run in one transaction over the
  members locked `FOR UPDATE`, the revision recomputed from exactly those
  rows; a clustering run that moved every face out in between is a 409
  too), remove a face (pinned with no contact). `hnsw.iterative_scan`
  needs pgvector ≥ 0.8 (ADR 0019). Trade-off accepted: linkage is single
  over the 10-NN pairs at the *match* threshold, so a chain of borderline
  pairs can join two people into one cluster, and naming it confirms every
  face (as pinned exemplars) although the screen shows at most 12 samples.
  The user removes faces that do not belong before naming; a wrongly
  confirmed face is undone by unconfirming it (it stops being an exemplar
  and the re-match withdraws what it caused). A stricter cluster threshold
  or mutual-kNN linkage is the lever if mixed clusters show up in practice.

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
