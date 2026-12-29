//! Faces on pgvector (#120, ADR 0020): the worker extracts, core decides.
//!
//! - [`store`]: a worker's `faces` result → `face` + `face_embedding` rows in
//!   one fenced transaction; new faces are matched at once (active model).
//! - [`matching`]: the SQL nearest-exemplar query per contact and the
//!   batched re-match (`face_rematch`), decided by [`crate::face_match`].
//! - [`cluster`]: unknown faces grouped by their kNN neighbours
//!   (`face_cluster`).
//! - [`index`]: the partial HNSW index per model identity.
//!
//! Embeddings are `halfvec` and never cross SeaORM: they are written as a
//! text literal cast in SQL and compared only inside Postgres.

pub mod backfill;
pub mod cluster;
pub mod index;
pub mod matching;
mod meta;
pub mod store;

pub use byteburrow_worker::api::{FACE_MODELS, FACEONNX, FaceModel, SFACE, face_model};
pub use meta::sync_face_meta;

use std::sync::OnceLock;

use crate::face_match::MatchParams;

/// Faces processed per batch by the re-match and clustering passes.
pub const BATCH: u64 = 500;

/// The match threshold and margin a model is used with unless
/// `FACE_MATCH_THRESHOLD`/`_MARGIN` override them: SFace's cosine
/// threshold is OpenCV's 0.363; FaceONNX keeps the 0.8 it always had.
pub fn default_params(model: &FaceModel) -> MatchParams {
    let threshold = if *model == SFACE { 0.363 } else { 0.8 };
    MatchParams {
        threshold,
        margin: 0.05,
    }
}

/// How core runs face recognition (`Config::face`).
#[derive(Debug, Clone, PartialEq)]
pub struct FaceSettings {
    /// The model whose embeddings decide (`FACE_MODEL`).
    pub active: FaceModel,
    /// Its threshold and margin.
    pub params: MatchParams,
    /// The models `faces` tasks are queued for: the active one first, then
    /// `FACE_MODELS` (for comparison).
    pub queued: Vec<FaceModel>,
}

impl Default for FaceSettings {
    fn default() -> Self {
        Self {
            active: SFACE,
            params: default_params(&SFACE),
            queued: vec![SFACE],
        }
    }
}

impl FaceSettings {
    /// Resolve the settings from the config values.
    pub fn resolve(
        active: &str,
        extra: &str,
        threshold: Option<f32>,
        margin: Option<f32>,
    ) -> anyhow::Result<Self> {
        let known = || {
            FACE_MODELS
                .iter()
                .map(|m| m.id)
                .collect::<Vec<_>>()
                .join(", ")
        };
        let model = |id: &str| {
            face_model(id)
                .ok_or_else(|| anyhow::anyhow!("unknown face model {id:?} (known: {})", known()))
        };
        let active = model(active.trim())?;
        let mut queued = vec![active];
        for id in extra.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let m = model(id)?;
            if !queued.contains(&m) {
                queued.push(m);
            }
        }
        let defaults = default_params(&active);
        let params = MatchParams {
            threshold: threshold.unwrap_or(defaults.threshold),
            margin: margin.unwrap_or(defaults.margin),
        };
        if !(-1.0..=1.0).contains(&params.threshold) || !(0.0..=2.0).contains(&params.margin) {
            anyhow::bail!("face_match_threshold must be -1..1 and face_match_margin 0..2");
        }
        Ok(Self {
            active,
            params,
            queued,
        })
    }
}

static QUEUED: OnceLock<Vec<FaceModel>> = OnceLock::new();

/// Set the models new images get `faces` tasks for (once, at `serve`).
pub fn set_queued_models(models: Vec<FaceModel>) {
    let _ = QUEUED.set(models);
}

/// The models new images get `faces` tasks for: what `serve` set, else
/// the default (SFace).
pub fn queued_models() -> &'static [FaceModel] {
    QUEUED.get().map_or(&[SFACE], Vec::as_slice)
}

/// A pgvector literal of `v` (`[0.1,0.2,…]`), bound as text and cast in SQL.
pub fn vector_literal(v: &[f32]) -> String {
    let parts: Vec<String> = v.iter().map(f32::to_string).collect();
    format!("[{}]", parts.join(","))
}

/// `model`'s id and version as SQL string literals, for the statements
/// that must name them literally (a partial index predicate is matched only
/// against constants). Only known, [`identity_ok`] identities get here.
///
/// [`identity_ok`]: byteburrow_worker::api::identity_ok
pub(crate) fn model_literals(model: &FaceModel) -> anyhow::Result<(String, String)> {
    use byteburrow_worker::api::identity_ok;
    anyhow::ensure!(
        FACE_MODELS.contains(model) && identity_ok(model.id) && identity_ok(model.version),
        "not a known face model: {model:?}"
    );
    Ok((format!("'{}'", model.id), format!("'{}'", model.version)))
}

#[cfg(test)]
mod tests;
