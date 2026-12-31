//! A worker's hello as core takes it: the kinds both sides run, capacity,
//! wait budget, face models and (#124) the content types its `thumbnails`
//! op renders.

use anyhow::bail;
use byteburrow_worker::api::{
    KIND_THUMBNAILS, MAX_TYPE_PATTERNS, WorkerMessage, announced_face_models, is_type_pattern,
};

use super::MAX_CAPACITY;
use crate::job::queue;

/// What a worker's hello offers, as core uses it.
pub(super) struct Offer {
    /// The kinds both core hands to workers and this worker runs (`faces`
    /// only with at least one known model, `thumbnails` only with at least
    /// one announced content type).
    pub(super) kinds: Vec<&'static str>,
    pub(super) capacity: u32,
    pub(super) version: String,
    /// Keys of the known face models it serves.
    pub(super) face_models: Vec<String>,
    /// Its tasks that may wait outside `capacity` (0 unless it runs
    /// `analyze`).
    pub(super) waits: u32,
    /// The content types (patterns) its `thumbnails` op renders, sorted;
    /// empty unless it runs `thumbnails`.
    pub(super) thumbnail_types: Vec<String>,
}

pub(super) fn accept_hello(msg: WorkerMessage) -> anyhow::Result<Offer> {
    let WorkerMessage::Hello {
        ops,
        capacity,
        worker_version,
        models,
        waits,
        content_types,
    } = msg
    else {
        bail!("the first message must be a hello");
    };
    if !(1..=MAX_CAPACITY).contains(&capacity) {
        bail!("capacity must be 1–{MAX_CAPACITY}");
    }
    if waits > MAX_CAPACITY {
        bail!("waits must be at most {MAX_CAPACITY}");
    }
    let face_models: Vec<String> = announced_face_models(models.as_ref())
        .iter()
        .map(|m| m.key())
        .collect();
    // `thumbnails` only with announced types: a worker announcing none
    // would never be assigned one, yet hold the effective set at nothing.
    let announces_types = content_types
        .get(KIND_THUMBNAILS)
        .is_some_and(|types| !types.is_empty());
    let kinds = queue::WORKER_KINDS
        .into_iter()
        .filter(|kind| ops.iter().any(|op| op == kind))
        .filter(|kind| *kind != queue::KIND_FACES || !face_models.is_empty())
        .filter(|kind| *kind != KIND_THUMBNAILS || announces_types)
        .collect::<Vec<_>>();
    let waits = if kinds.contains(&queue::KIND_ANALYZE) {
        waits
    } else {
        0
    };
    let mut thumbnail_types = match kinds.contains(&KIND_THUMBNAILS) {
        true => content_types
            .get(KIND_THUMBNAILS)
            .cloned()
            .unwrap_or_default(),
        false => Vec::new(),
    };
    if thumbnail_types.len() > MAX_TYPE_PATTERNS {
        bail!("at most {MAX_TYPE_PATTERNS} thumbnail content types");
    }
    if let Some(bad) = thumbnail_types.iter().find(|t| !is_type_pattern(t)) {
        bail!("not a content-type pattern: {bad:?}");
    }
    thumbnail_types.sort();
    thumbnail_types.dedup();
    Ok(Offer {
        kinds,
        capacity,
        version: worker_version,
        face_models,
        waits,
        thumbnail_types,
    })
}
