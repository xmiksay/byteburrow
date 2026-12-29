//! ADR 0020 "To validate" (#120), each on a scratch database: the SQL
//! nearest-exemplar decision equals `face_match`'s rule on the same data
//! (threshold, margin, other models ignored); the re-match and the
//! clustering walk the faces in keyset batches; a pinned face is never
//! re-suggested and a revoked confirmation stops being an exemplar. Every
//! suite builds the model's partial HNSW index first, as storing a result
//! does, and the matching suites make the planner use it (asserted with
//! `EXPLAIN`), so the approximate path production takes is the one tested.

use crate::common;

use byteburrow::face::cluster::{cluster, cluster_key};
use byteburrow::face::index::{ensure, index_name};
use byteburrow::face::matching::{Selection, candidates_sql, decisions, rematch};
use byteburrow::face::{FACEONNX, SFACE};
use byteburrow::face_match::{Exemplar, MatchParams, match_embedding};
use common::face::{State, contact, embed, insert, reload, scratch, scratch_with, vector};
use common::runtime;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, FromQueryResult, Statement};
use uuid::Uuid;

/// Deterministic pseudo-random floats in -1..1.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 40) as f32 / (1u64 << 24) as f32) * 2.0 - 1.0
    }

    fn around(&mut self, centre: &[f32], spread: f32) -> Vec<f32> {
        centre.iter().map(|c| c + spread * self.next()).collect()
    }
}

fn hash(n: usize) -> Vec<u8> {
    let mut h = Uuid::now_v7().as_bytes().to_vec();
    h.extend_from_slice(&n.to_le_bytes());
    h
}

/// Every confirmed exemplar as stored (half precision), any model.
async fn exemplars(db: &DatabaseConnection) -> Vec<(Uuid, String, String, Vec<f32>)> {
    #[derive(FromQueryResult)]
    struct Row {
        contact_id: Uuid,
        model_id: String,
        model_version: String,
        v: String,
    }
    Row::find_by_statement(Statement::from_string(
        DbBackend::Postgres,
        "SELECT f.contact_id, e.model_id, e.model_version, e.embedding::text AS v \
         FROM face_embedding e JOIN face f ON f.id = e.face_id \
         WHERE f.confirmed AND f.contact_id IS NOT NULL",
    ))
    .all(db)
    .await
    .expect("exemplars")
    .into_iter()
    .map(|r| {
        let v =
            r.v.trim_matches(['[', ']'])
                .split(',')
                .map(|x| x.parse().expect("float"))
                .collect();
        (r.contact_id, r.model_id, r.model_version, v)
    })
    .collect()
}

/// The stored (half precision) embedding of `face_id` for `model`.
async fn stored(db: &DatabaseConnection, face_id: Uuid) -> Vec<f32> {
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT embedding::text AS v FROM face_embedding WHERE face_id = $1 AND model_id = $2",
            [face_id.into(), SFACE.id.into()],
        ))
        .await
        .expect("query")
        .expect("embedding");
    let v: String = row.try_get("", "v").expect("v");
    v.trim_matches(['[', ']'])
        .split(',')
        .map(|x| x.parse().expect("float"))
        .collect()
}

/// Make the planner take the model's HNSW index for the candidate lookups
/// of `ids` and assert it does. With few exemplars it would rather sort
/// them exactly; production libraries are large enough for the index, so
/// the session (`db` must be a one-connection pool) rules out sorting.
async fn force_index(db: &DatabaseConnection, ids: &[Uuid]) {
    db.execute_unprepared("SET enable_sort = off")
        .await
        .expect("no sorting");
    let sql = format!("EXPLAIN {}", candidates_sql(&SFACE).expect("sql"));
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            &sql,
            [
                Some(ids.to_vec()).into(),
                Option::<Uuid>::None.into(),
                i64::MAX.into(),
            ],
        ))
        .await
        .expect("explain");
    let plan: Vec<String> = rows
        .iter()
        .map(|r| r.try_get_by_index(0).expect("plan line"))
        .collect();
    let index = index_name(&SFACE);
    assert_eq!(
        plan.iter().filter(|l| l.contains(&index)).count(),
        2,
        "both lookups use {index}:\n{}",
        plan.join("\n")
    );
}

#[test]
fn the_sql_decision_equals_the_reference_rule() {
    runtime().block_on(async {
        let (_scratch, db) = scratch_with(1).await;
        ensure(&db, &SFACE).await.expect("index");
        let mut rng = Lcg(42);
        let dim = SFACE.dim;
        // Four people, three exemplars each, around their own centre; two of
        // them close to each other so the margin has work to do.
        let base: Vec<f32> = (0..dim).map(|_| rng.next()).collect();
        let mut centres: Vec<Vec<f32>> = (0..3)
            .map(|_| (0..dim).map(|_| rng.next()).collect())
            .collect();
        centres.push(rng.around(&base, 0.0));
        centres[2] = rng.around(&centres[3], 0.25);
        let mut contacts = Vec::new();
        for (i, centre) in centres.iter().enumerate() {
            let c = contact(&db, &format!("p{i}")).await;
            for j in 0..3 {
                let f = insert(
                    &db,
                    &hash(i * 10 + j),
                    0,
                    State {
                        contact_id: Some(c.id),
                        confirmed: true,
                        pinned: true,
                        ..Default::default()
                    },
                )
                .await;
                embed(&db, f.id, &SFACE, &rng.around(centre, 0.3)).await;
            }
            contacts.push(c);
        }
        // Another model's exemplar of a fifth contact sits exactly on every
        // query's centre: it must never count.
        let other = contact(&db, "other model").await;
        let o = insert(
            &db,
            &hash(99),
            0,
            State {
                contact_id: Some(other.id),
                confirmed: true,
                pinned: true,
                ..Default::default()
            },
        )
        .await;
        embed(&db, o.id, &FACEONNX, &vector(FACEONNX.dim, 0, 0.0)).await;

        // Unconfirmed faces outnumber the exemplars and sit nearer every
        // person's centre: the index walk has to pass them all.
        for (i, centre) in centres.iter().enumerate() {
            for j in 0..100 {
                let f = insert(&db, &hash(10_000 + i * 1000 + j), 0, State::default()).await;
                embed(&db, f.id, &SFACE, &rng.around(centre, 0.1)).await;
            }
        }

        // Candidates: near each person, between people, and nowhere.
        let mut ids = Vec::new();
        for n in 0..60 {
            let q = match n % 3 {
                0 => rng.around(&centres[n % 4], 0.4),
                1 => rng.around(&centres[2], 0.5),
                _ => (0..dim).map(|_| rng.next()).collect(),
            };
            let f = insert(&db, &hash(1000 + n), 0, State::default()).await;
            embed(&db, f.id, &SFACE, &q).await;
            ids.push(f.id);
        }

        let pool = exemplars(&db).await;
        let reference: Vec<Exemplar> = pool
            .iter()
            .map(|(c, m, v, e)| Exemplar {
                contact_id: *c,
                model_id: m,
                model_version: v,
                embedding: e,
            })
            .collect();
        let mut compared = 0;
        let mut matched = 0;
        // The planner's own choice (an exact sort of these few exemplars),
        // then the HNSW walk past the unconfirmed faces.
        for (indexed, params) in [false, true].into_iter().flat_map(|i| {
            [
                MatchParams {
                    threshold: 0.363,
                    margin: 0.05,
                },
                MatchParams {
                    threshold: 0.6,
                    margin: 0.0,
                },
                MatchParams {
                    threshold: 0.2,
                    margin: 0.2,
                },
            ]
            .map(|p| (i, p))
        }) {
            if indexed && params.threshold == 0.363 {
                force_index(&db, &ids).await;
            }
            let sql = decisions(&db, &SFACE, params, Selection::Ids(&ids))
                .await
                .expect("sql");
            assert_eq!(sql.len(), ids.len());
            for d in sql {
                let q = stored(&db, d.face_id).await;
                let want = match_embedding(&q, SFACE.id, SFACE.version, &reference, params);
                // Half-precision rounding may flip a case sitting on a
                // boundary; every other one must agree exactly.
                let edge = |m: &byteburrow::face_match::FaceMatch| {
                    (m.similarity - params.threshold).abs() < 1e-3
                        || m.runner_up
                            .is_some_and(|r| (m.similarity - r - params.margin).abs() < 1e-3)
                };
                if d.decided.as_ref().is_some_and(edge) || want.as_ref().is_some_and(edge) {
                    continue;
                }
                assert_eq!(
                    d.decided.map(|m| m.contact_id),
                    want.map(|m| m.contact_id),
                    "face {} under {params:?}, indexed {indexed}",
                    d.face_id
                );
                if let (Some(a), Some(b)) = (d.decided, want) {
                    assert!(
                        (a.similarity - b.similarity).abs() < 1e-3,
                        "{a:?} {b:?} indexed {indexed} {params:?}"
                    );
                    assert_ne!(a.contact_id, other.id, "another model's exemplar");
                    matched += 1;
                }
                compared += 1;
            }
        }
        assert!(compared > 300, "few comparable cases: {compared}");
        assert!(
            matched > 20 && matched < compared,
            "the data exercises both outcomes: {matched}/{compared}"
        );
    });
}

#[test]
fn a_runner_up_the_walk_misses_leaves_the_face_undecided() {
    runtime().block_on(async {
        // One connection, so the session's HNSW limits reach `decisions`.
        let (_scratch, db) = scratch_with(1).await;
        ensure(&db, &SFACE).await.expect("index");
        let (alice, bob) = (contact(&db, "alice").await, contact(&db, "bob").await);
        let exemplar = |c: Uuid| State {
            contact_id: Some(c),
            confirmed: true,
            pinned: true,
            ..Default::default()
        };
        // Alice's exemplars crowd the query beyond the walk's candidate
        // list; Bob's one is far but present.
        let crowd = 3 * byteburrow::face::matching::EF_SEARCH as usize;
        for n in 0..crowd {
            let f = insert(&db, &hash(n), 0, exemplar(alice.id)).await;
            embed(&db, f.id, &SFACE, &vector(128, 0, 0.001 * n as f32)).await;
        }
        let b = insert(&db, &hash(10_000), 0, exemplar(bob.id)).await;
        embed(&db, b.id, &SFACE, &vector(128, 0, 1.5)).await;
        let q = insert(&db, &hash(20_000), 0, State::default()).await;
        embed(&db, q.id, &SFACE, &vector(128, 0, 0.0)).await;
        force_index(&db, &[q.id]).await;
        let params = byteburrow::face::default_params(&SFACE);
        let decide = || async {
            decisions(&db, &SFACE, params, Selection::Ids(&[q.id]))
                .await
                .expect("decisions")
                .pop()
                .expect("candidate")
                .decided
        };

        let full = decide().await.expect("Alice, well clear of Bob");
        assert_eq!(full.contact_id, alice.id);
        assert!(full.runner_up.is_some(), "Bob found");

        // A walk cut short finds Alice but never reaches Bob: the margin
        // cannot be checked, so no suggestion rather than an unguarded one.
        db.execute_unprepared("SET hnsw.max_scan_tuples = 1")
            .await
            .expect("limit the walk");
        assert_eq!(decide().await, None);
    });
}

#[test]
fn rematch_walks_batches_never_touches_pinned_and_drops_revoked_exemplars() {
    runtime().block_on(async {
        let (_scratch, db) = scratch_with(1).await;
        ensure(&db, &SFACE).await.expect("index");
        force_index(&db, &[]).await;
        let alice = contact(&db, "alice").await;
        let exemplar = insert(
            &db,
            &hash(0),
            0,
            State {
                contact_id: Some(alice.id),
                confirmed: true,
                pinned: true,
                ..Default::default()
            },
        )
        .await;
        embed(&db, exemplar.id, &SFACE, &vector(128, 0, 0.0)).await;
        let mut candidates = Vec::new();
        for n in 1..=7 {
            let f = insert(&db, &hash(n), 0, State::default()).await;
            embed(&db, f.id, &SFACE, &vector(128, 0, 0.05 * n as f32)).await;
            candidates.push(f.id);
        }
        // A human said "nobody": never re-suggested however close.
        let pinned = insert(
            &db,
            &hash(50),
            0,
            State {
                pinned: true,
                ..Default::default()
            },
        )
        .await;
        embed(&db, pinned.id, &SFACE, &vector(128, 0, 0.0)).await;
        let params = byteburrow::face::default_params(&SFACE);

        let first = rematch(&db, &SFACE, params, 3).await.expect("rematch");
        assert_eq!(
            (first.considered, first.batches, first.assigned),
            (7, 3, 7),
            "{first}"
        );
        for id in &candidates {
            let f = reload(&db, *id).await;
            assert_eq!(f.contact_id, Some(alice.id));
            assert!(!f.confirmed && !f.pinned, "a suggestion");
        }
        assert_eq!(reload(&db, pinned.id).await.contact_id, None);

        let again = rematch(&db, &SFACE, params, 3).await.expect("rematch");
        assert_eq!((again.assigned, again.unchanged), (0, 7), "{again}");

        // Revoking the confirmation (the unconfirm endpoint's write) takes
        // the exemplar out of the pool: every suggestion is withdrawn.
        db.execute_unprepared(&format!(
            "UPDATE face SET confirmed = false WHERE id = '{}'",
            exemplar.id
        ))
        .await
        .expect("revoke");
        let revoked = rematch(&db, &SFACE, params, 4).await.expect("rematch");
        assert_eq!((revoked.cleared, revoked.batches), (7, 2), "{revoked}");
        assert_eq!(reload(&db, candidates[0]).await.contact_id, None);
        assert_eq!(
            reload(&db, exemplar.id).await.contact_id,
            Some(alice.id),
            "the label stays"
        );
        let queued = db
            .query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                "SELECT count(*) AS n FROM task WHERE kind = 'face_cluster' AND status = 'pending'",
            ))
            .await
            .expect("query")
            .expect("row");
        assert_eq!(
            queued.try_get::<i64>("", "n").expect("n"),
            1,
            "unknown faces get clustered"
        );
    });
}

/// `n` unknown faces almost along axis `axis`.
async fn group(db: &DatabaseConnection, axis: usize, n: usize) -> Vec<Uuid> {
    let mut ids = Vec::new();
    for i in 0..n {
        let f = insert(db, &hash(axis * 100 + i), 0, State::default()).await;
        embed(db, f.id, &SFACE, &vector(128, axis, 0.02 * i as f32)).await;
        ids.push(f.id);
    }
    ids
}

#[test]
fn clustering_links_unknown_neighbours_in_batches() {
    runtime().block_on(async {
        let (_scratch, db) = scratch().await;
        ensure(&db, &SFACE).await.expect("index");
        let a = group(&db, 0, 4).await;
        let b = group(&db, 10, 4).await;
        let lone = group(&db, 20, 1).await;
        let lone2 = group(&db, 30, 1).await;
        // Close to group a, but already suggested: not unknown.
        let alice = contact(&db, "alice").await;
        let suggested = insert(
            &db,
            &hash(9999),
            0,
            State {
                contact_id: Some(alice.id),
                ..Default::default()
            },
        )
        .await;
        embed(&db, suggested.id, &SFACE, &vector(128, 0, 0.01)).await;

        let out = cluster(&db, &SFACE, 0.363, 3).await.expect("cluster");
        assert_eq!(
            (out.faces, out.batches, out.clusters, out.clustered),
            (10, 4, 2, 8),
            "{out}"
        );
        for ids in [&a, &b] {
            for id in ids.iter() {
                assert_eq!(
                    reload(&db, *id).await.cluster_id,
                    Some(cluster_key(ids[0])),
                    "named after its oldest face"
                );
            }
        }
        for id in lone.iter().chain(&lone2).chain([&suggested.id]) {
            assert_eq!(reload(&db, *id).await.cluster_id, None);
        }

        // Naming one face of group b takes it out; the rest keep the id.
        db.execute_unprepared(&format!(
            "UPDATE face SET contact_id = '{}', confirmed = true, pinned = true WHERE id = '{}'",
            alice.id, b[3]
        ))
        .await
        .expect("name");
        let out = cluster(&db, &SFACE, 0.363, 100).await.expect("cluster");
        assert_eq!(
            (out.batches, out.clusters, out.clustered),
            (1, 2, 7),
            "{out}"
        );
        assert_eq!(reload(&db, b[0]).await.cluster_id, Some(cluster_key(b[0])));
        assert_eq!(reload(&db, b[3]).await.cluster_id, None);
    });
}

/// Seconds until the `face_cluster` task is due, and its status.
async fn cluster_due(db: &DatabaseConnection) -> (f64, String) {
    let row = db
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT extract(epoch FROM next_attempt_at - now())::float8 AS secs, status \
             FROM task WHERE kind = 'face_cluster'",
        ))
        .await
        .expect("query")
        .expect("task");
    (
        row.try_get("", "secs").expect("secs"),
        row.try_get("", "status").expect("status"),
    )
}

#[test]
fn stored_results_debounce_the_clustering_and_decisions_bring_it_forward() {
    use byteburrow::job::queue::{
        CLUSTER_DEBOUNCE_SECS, KIND_FACE_CLUSTER, claim, complete, enqueue_face_cluster,
    };
    runtime().block_on(async {
        let (_scratch, db) = scratch().await;
        let debounce = CLUSTER_DEBOUNCE_SECS as f64;
        enqueue_face_cluster(&db, CLUSTER_DEBOUNCE_SECS)
            .await
            .expect("enqueue");
        let (first, _) = cluster_due(&db).await;
        assert!(first > debounce - 5.0, "due after the burst: {first}");
        assert!(
            claim(&db, &[KIND_FACE_CLUSTER], None, 10)
                .await
                .expect("claim")
                .is_empty(),
            "not due yet"
        );
        // More results while it is pending never postpone it.
        enqueue_face_cluster(&db, CLUSTER_DEBOUNCE_SECS * 10)
            .await
            .expect("enqueue");
        let (again, _) = cluster_due(&db).await;
        assert!(again <= first, "{again} > {first}");
        // A user decision brings it forward.
        enqueue_face_cluster(&db, 0).await.expect("enqueue");
        let (now, _) = cluster_due(&db).await;
        assert!(now <= 0.5, "{now}");
        let task = claim(&db, &[KIND_FACE_CLUSTER], None, 10)
            .await
            .expect("claim")
            .pop()
            .expect("due");
        // A result arriving while it runs re-arms it after the debounce.
        enqueue_face_cluster(&db, CLUSTER_DEBOUNCE_SECS)
            .await
            .expect("enqueue");
        assert!(complete(&db, &task).await.expect("complete"));
        let (after, status) = cluster_due(&db).await;
        assert_eq!(status, "pending");
        assert!(after > debounce - 5.0, "the re-run waits: {after}");
    });
}
