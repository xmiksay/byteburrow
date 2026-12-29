//! The single "is this a known person?" decision (ADR 0020 decision 4).
//!
//! Core finds, in SQL, each contact's best (nearest) confirmed exemplar of
//! the active embedding model (`crate::face::matching`); [`decide`] applies
//! the rule to the two best contacts: a **similarity threshold**, and a
//! **margin** between the best contact and the best *different* contact,
//! which rejects ambiguous matches where two people are almost equally
//! close. [`match_embedding`] is the same rule over in-memory exemplars —
//! the reference the SQL path is tested against.

use std::collections::HashMap;
use uuid::Uuid;

/// Tunables for the match decision, per active model (`Config`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MatchParams {
    /// Minimum cosine similarity of the best contact for a positive match.
    pub threshold: f32,
    /// Minimum gap between the best contact's similarity and the best
    /// *different* contact's. `0.0` disables the guard.
    pub margin: f32,
}

/// A positive, unambiguous match.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FaceMatch {
    pub contact_id: Uuid,
    /// Best cosine similarity between the query and the matched contact.
    pub similarity: f32,
    /// Best similarity to any *other* contact, or `None` when only one
    /// contact had an exemplar.
    pub runner_up: Option<f32>,
}

/// Decide from contacts ranked by their best similarity, best first (only
/// the first two matter): the winner, or `None` below the threshold or
/// within the margin of the runner-up.
pub fn decide(ranked: &[(Uuid, f32)], params: MatchParams) -> Option<FaceMatch> {
    let &(contact_id, similarity) = ranked.first()?;
    if similarity < params.threshold {
        return None;
    }
    let runner_up = ranked.get(1).map(|(_, s)| *s);
    if let Some(second) = runner_up
        && similarity - second < params.margin
    {
        return None;
    }
    Some(FaceMatch {
        contact_id,
        similarity,
        runner_up,
    })
}

/// A confirmed exemplar embedding of a known contact.
pub struct Exemplar<'a> {
    pub contact_id: Uuid,
    pub model_id: &'a str,
    pub model_version: &'a str,
    pub embedding: &'a [f32],
}

/// [`decide`] over in-memory exemplars: each contact scored by its nearest
/// exemplar of the query's model; other models' exemplars are skipped
/// (never compared across models).
pub fn match_embedding(
    query: &[f32],
    model_id: &str,
    model_version: &str,
    exemplars: &[Exemplar],
    params: MatchParams,
) -> Option<FaceMatch> {
    let mut per_contact: HashMap<Uuid, f32> = HashMap::new();
    for ex in exemplars {
        if ex.model_id != model_id || ex.model_version != model_version {
            continue;
        }
        let Some(sim) = cosine_similarity(query, ex.embedding) else {
            continue;
        };
        let slot = per_contact
            .entry(ex.contact_id)
            .or_insert(f32::NEG_INFINITY);
        *slot = slot.max(sim);
    }
    let mut ranked: Vec<(Uuid, f32)> = per_contact.into_iter().collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    decide(&ranked, params)
}

/// Cosine similarity, or `None` when the vectors are incomparable
/// (differing dimensions or empty).
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> Option<f32> {
    if a.is_empty() || a.len() != b.len() {
        return None;
    }
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let norm_a = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let norm_b = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm_a > 0.0 && norm_b > 0.0 {
        Some(dot / (norm_a * norm_b))
    } else {
        Some(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODEL: &str = "test-model";
    const VER: &str = "1";

    fn ex(contact: u128, embedding: &[f32]) -> Exemplar<'_> {
        Exemplar {
            contact_id: Uuid::from_u128(contact),
            model_id: MODEL,
            model_version: VER,
            embedding,
        }
    }

    fn params(threshold: f32, margin: f32) -> MatchParams {
        MatchParams { threshold, margin }
    }

    #[test]
    fn cosine_basics() {
        let v = [0.5f32, 0.5, 0.5, 0.5];
        assert!((cosine_similarity(&v, &v).unwrap() - 1.0).abs() < 1e-6);
        assert!(cosine_similarity(&[1.0, 0.0], &[0.0, 1.0]).unwrap().abs() < 1e-6);
        assert_eq!(cosine_similarity(&[1.0, 2.0, 3.0], &[1.0, 2.0]), None);
        assert_eq!(cosine_similarity(&[], &[]), None);
    }

    #[test]
    fn decide_applies_threshold_and_margin() {
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let p = params(0.5, 0.1);
        assert_eq!(decide(&[], p), None);
        assert_eq!(decide(&[(a, 0.4)], p), None, "below the threshold");
        assert_eq!(decide(&[(a, 0.9), (b, 0.85)], p), None, "ambiguous");
        let m = decide(&[(a, 0.9), (b, 0.7)], p).expect("clear winner");
        assert_eq!((m.contact_id, m.runner_up), (a, Some(0.7)));
        let single = decide(&[(a, 0.6)], params(0.5, 0.9)).expect("no runner-up");
        assert_eq!(single.runner_up, None);
    }

    #[test]
    fn matches_nearest_contact_above_threshold() {
        let (alice, bob) = ([1.0f32, 0.0, 0.0], [0.0f32, 1.0, 0.0]);
        let exemplars = [ex(1, &alice), ex(2, &bob)];
        let m = match_embedding(
            &[0.98, 0.02, 0.0],
            MODEL,
            VER,
            &exemplars,
            params(0.8, 0.05),
        )
        .expect("match");
        assert_eq!(m.contact_id, Uuid::from_u128(1));
    }

    #[test]
    fn margin_rejects_an_ambiguous_match() {
        let (alice, bob) = ([1.0f32, 0.0], [0.9998f32, 0.02]);
        let exemplars = [ex(1, &alice), ex(2, &bob)];
        let q = [0.999f32, 0.01];
        assert!(match_embedding(&q, MODEL, VER, &exemplars, params(0.8, 0.0)).is_some());
        assert!(match_embedding(&q, MODEL, VER, &exemplars, params(0.8, 0.05)).is_none());
    }

    #[test]
    fn best_exemplar_wins_within_a_contact() {
        let (far, near) = ([0.0f32, 1.0], [1.0f32, 0.0]);
        let exemplars = [ex(1, &far), ex(1, &near)];
        let m = match_embedding(&[0.99, 0.01], MODEL, VER, &exemplars, params(0.8, 0.5))
            .expect("same-person second exemplar must not block");
        assert_eq!(m.runner_up, None);
    }

    #[test]
    fn other_models_are_never_compared() {
        let v = [1.0f32, 0.0];
        let exemplars = [
            Exemplar {
                contact_id: Uuid::from_u128(1),
                model_id: "other",
                model_version: VER,
                embedding: &v,
            },
            ex(2, &v),
        ];
        let m = match_embedding(&[0.99, 0.01], MODEL, VER, &exemplars, params(0.8, 0.0));
        assert_eq!(m.unwrap().contact_id, Uuid::from_u128(2));
    }
}
