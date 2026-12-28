use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use std::collections::HashSet;
use tracing::{info, warn};
use uuid::Uuid;

use crate::entity::{face_reference, meta};
use crate::face_match::{Exemplar, MatchParams, bytes_to_floats, match_embedding};

/// Candidates compared between two yields to the runtime in
/// [`rematch_unconfirmed_faces`].
const REMATCH_YIELD_EVERY: usize = 64;

/// Rebuild `meta.custom["face_embeddings"]` for one file hash from the
/// current `face_reference` rows, so the per-face contact array the UI reads
/// stays in sync after any assignment change (manual assignment or
/// re-match). Shared by the re-match pass, the face-management
/// API (#26/#27), and the CLI face tools.
///
/// Returns `true` when a `meta` row was rewritten. A hash with no `meta` row
/// (deleted file meta) is skipped with a warning — nothing to sync.
pub async fn sync_face_meta(db: &DatabaseConnection, hash: &[u8]) -> anyhow::Result<bool> {
    let Some(meta_row) = meta::Entity::find_by_id(hash.to_vec()).one(db).await? else {
        warn!(hash = %hex::encode(hash), "face_reference has no meta row; skipping meta sync");
        return Ok(false);
    };

    // Re-read every face of this hash so unchanged faces keep their current
    // assignment in the rebuilt array.
    let faces_for_hash = face_reference::Entity::find()
        .filter(face_reference::Column::Hash.eq(hash.to_vec()))
        .all(db)
        .await?;
    let face_count = faces_for_hash
        .iter()
        .map(|f| f.face_index as usize + 1)
        .max()
        .unwrap_or(0);
    let mut contact_matches: Vec<serde_json::Value> = vec![serde_json::Value::Null; face_count];
    for f in &faces_for_hash {
        let idx = f.face_index as usize;
        if idx < contact_matches.len() {
            contact_matches[idx] = match f.contact_id {
                Some(cid) => serde_json::Value::String(cid.to_string()),
                None => serde_json::Value::Null,
            };
        }
    }

    // `custom` must be an object; a non-object (legacy/corrupt) row gets a
    // fresh object rather than failing the whole pass.
    let mut custom = meta_row.custom.as_object().cloned().unwrap_or_default();
    custom.insert(
        "face_embeddings".to_string(),
        serde_json::Value::Array(contact_matches),
    );

    let mut active: meta::ActiveModel = meta_row.into();
    active.custom = Set(serde_json::Value::Object(custom));
    active.update(db).await?;
    Ok(true)
}

/// Summary of one backfill run, returned to the confirmation API so the UI
/// can tell the user what naming this person just changed.
#[derive(Debug, Default, Clone, Copy)]
pub struct RematchOutcome {
    /// Machine-suggested faces newly assigned to a contact.
    pub assigned: usize,
    /// Machine-suggested faces whose previous suggestion was withdrawn (no
    /// contact clears the threshold/margin any more).
    pub cleared: usize,
    /// Suggestions left exactly as they were.
    pub unchanged: usize,
    /// Faces skipped because their exemplar pool contains no embedding from
    /// their (model_id, model_version) — nothing comparable to match against,
    /// so no new decision can be made and the row keeps its assignment.
    pub skipped: usize,
    /// Distinct `meta` rows whose `custom["face_embeddings"]` was rewritten.
    pub metas_updated: usize,
    /// Machine-suggested faces examined this run.
    pub considered: usize,
}

impl std::fmt::Display for RematchOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} considered, {} assigned, {} cleared, {} unchanged, {} skipped, {} file metas updated",
            self.considered,
            self.assigned,
            self.cleared,
            self.unchanged,
            self.skipped,
            self.metas_updated
        )
    }
}

/// Restricts a re-match pass to one embedding model. `None` re-decides every
/// machine-suggested face; `Some((model_id, model_version))` only faces from
/// that model — the exact slice a single confirmation can change, since
/// [`match_embedding`] refuses cross-model comparisons.
pub type RematchScope = Option<(String, String)>;

/// Recompute contact assignments for every **machine-suggested** face
/// (`confirmed = false AND pinned = false`) against the current confirmed
/// exemplar pool, and rewrite each affected file's `meta.custom.face_embeddings`
/// contact array.
///
/// This is the backfill half of the confirmation flow (#26/#27): without it,
/// naming a person only affects files processed *after* the confirmation.
/// It deliberately does **not** re-extract faces — the embeddings are
/// already stored in `face_reference`; re-matching is pure vector math plus
/// two writes per changed face.
///
/// Invariants:
/// - Confirmed exemplars are never touched (they define the pool).
/// - Human assignments (`pinned`) are never touched — only suggestions are
///   recomputed.
/// - A `meta` row is only rewritten when at least one of its faces changed,
///   so steady-state confirms (which change nothing outside the exemplar)
///   cost no writes.
pub async fn rematch_unconfirmed_faces(
    db: &DatabaseConnection,
    params: MatchParams,
    scope: RematchScope,
) -> anyhow::Result<RematchOutcome> {
    // The exemplar pool: every confirmed row with a contact. Decoded once.
    let confirmed = face_reference::Entity::find()
        .filter(face_reference::Column::Confirmed.eq(true))
        .all(db)
        .await?;
    let decoded_pool: Vec<(Uuid, String, String, Vec<f32>)> = confirmed
        .iter()
        .filter_map(|r| {
            r.contact_id.map(|cid| {
                (
                    cid,
                    r.model_id.clone(),
                    r.model_version.clone(),
                    bytes_to_floats(&r.embedding),
                )
            })
        })
        .collect();
    let exemplars: Vec<Exemplar> = decoded_pool
        .iter()
        .map(|(cid, mid, mv, emb)| Exemplar {
            contact_id: *cid,
            model_id: mid,
            model_version: mv,
            embedding: emb,
        })
        .collect();

    // Which model identities actually have comparable exemplars. A candidate
    // whose model has none can't be re-decided at all.
    let pool_models: HashSet<(String, String)> = decoded_pool
        .iter()
        .map(|(_, mid, mv, _)| (mid.clone(), mv.clone()))
        .collect();

    // Faces to re-decide: machine suggestions only.
    let mut candidate_query = face_reference::Entity::find()
        .filter(face_reference::Column::Confirmed.eq(false))
        .filter(face_reference::Column::Pinned.eq(false));
    if let Some((model_id, model_version)) = &scope {
        candidate_query = candidate_query
            .filter(face_reference::Column::ModelId.eq(model_id.clone()))
            .filter(face_reference::Column::ModelVersion.eq(model_version.clone()));
    }
    let candidates = candidate_query.all(db).await?;

    let mut outcome = RematchOutcome {
        considered: candidates.len(),
        ..Default::default()
    };
    // Hashes whose faces changed, so each affected file's meta row is
    // rewritten exactly once.
    let mut changed_hashes: HashSet<Vec<u8>> = HashSet::new();

    for (i, face) in candidates.iter().enumerate() {
        // The comparisons are CPU-bound with no `.await`; on the task
        // runner's current-thread runtime that would also starve the I/O
        // driver its pooled connections are registered with (see
        // `TaskRunner`), so give it a turn every so often.
        if i % REMATCH_YIELD_EVERY == 0 {
            tokio::task::yield_now().await;
        }
        // No comparable exemplar for this face's model ⇒ no new decision is
        // possible; leave the row as-is rather than clearing on a technicality.
        if !pool_models.contains(&(face.model_id.clone(), face.model_version.clone())) {
            outcome.skipped += 1;
            continue;
        }

        let query = bytes_to_floats(&face.embedding);
        let result = match_embedding(
            &query,
            &face.model_id,
            &face.model_version,
            &exemplars,
            params,
        );

        let new_contact = result.best.map(|m| m.contact_id);
        let old_contact = face.contact_id;

        if new_contact == old_contact {
            outcome.unchanged += 1;
            continue;
        }

        match new_contact {
            Some(_) => outcome.assigned += 1,
            None => outcome.cleared += 1,
        }

        let mut active: face_reference::ActiveModel = face.clone().into();
        active.contact_id = Set(new_contact);
        active.update(db).await?;

        changed_hashes.insert(face.hash.clone());
    }

    // Rewrite meta.custom.face_embeddings for every touched file.
    for hash in &changed_hashes {
        if sync_face_meta(db, hash).await? {
            outcome.metas_updated += 1;
        }
    }

    if outcome.assigned + outcome.cleared > 0 {
        info!(%outcome, "Face backfill re-match complete");
    }

    Ok(outcome)
}

#[cfg(test)]
mod tests;
