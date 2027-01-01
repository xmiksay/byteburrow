//! #99: `audio_meta` — audio tags and the video container probe, stored in
//! the `audio` and `video` tables. Queued for audio and video content (and
//! cover-art `thumbnails` for audio), run by core itself while no worker
//! serving it is alive (also on an S3 storage), validated and fenced when a
//! worker sends it, garbage-collected with the content and backfilled for
//! content stored before it existed.

use crate::common;
use crate::common::s3::FakeS3;
use crate::worker_ws_integration::new_worker;

use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use byteburrow::config::Config;
use byteburrow::entity::{audio, task, video};
use byteburrow::job::{TaskRunner, queue};
use byteburrow::storage::Storage;
use byteburrow::web;
use byteburrow_worker::api::{AudioMetaResult, AudioTags, Envelope, TaskResult};
use byteburrow_worker::media::fixtures::{COVER_PNG, mp3, mp4};
use common::*;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use sha2::{Digest, Sha256};

async fn task_of(db: &DatabaseConnection, hash: &[u8], kind: &str) -> Option<task::Model> {
    task::Entity::find()
        .filter(task::Column::Hash.eq(hash.to_vec()))
        .filter(task::Column::Kind.eq(kind))
        .one(db)
        .await
        .expect("query task")
}

/// A tagged MP3 unique to this run (the title carries `uniq`).
fn song(title: &str) -> Vec<u8> {
    mp3(
        &[
            ("TIT2", title),
            ("TPE1", "Test Artist"),
            ("TALB", "Test Album"),
            ("TRCK", "2"),
            ("TCON", "Jazz"),
            ("TDRC", "2004"),
        ],
        Some(&COVER_PNG),
        40,
    )
}

/// A local storage of a fresh owner.
async fn local(db: &DatabaseConnection) -> (Storage, std::path::PathBuf) {
    let owner = make_user(db, "am", "pw").await;
    let (stor, root) = make_storage(db, &owner).await;
    (Storage::new(stor), root)
}

#[test]
fn audio_and_video_are_queued_and_probed_by_core() {
    runtime().block_on(async {
        let db = test_db().await;
        let (storage, root) = local(db).await;
        let title = format!("Song {}", uniq());
        let bytes = song(&title);
        let hash = Sha256::digest(&bytes).to_vec();
        storage
            .put_bytes(db, "music/a.mp3", &bytes)
            .await
            .expect("put mp3");

        assert!(
            task_of(db, &hash, queue::KIND_THUMBNAILS).await.is_some(),
            "cover art"
        );
        assert!(
            task_of(db, &hash, queue::KIND_ANALYZE).await.is_none(),
            "not an image"
        );
        let done = run_task(db, &hash, queue::KIND_AUDIO_META, "").await;
        assert_eq!(done.status, "done", "{done:?}");
        let row = audio::Entity::find_by_id(hash.clone())
            .one(db)
            .await
            .expect("query")
            .expect("audio row");
        assert_eq!(row.title.as_deref(), Some(title.as_str()));
        assert_eq!(row.artist.as_deref(), Some("Test Artist"));
        assert_eq!(row.album.as_deref(), Some("Test Album"));
        assert_eq!(
            (row.track, row.genre.as_deref(), row.year),
            (Some(2), Some("Jazz"), Some(2004))
        );
        assert!(
            row.has_cover && row.duration_ms.is_some_and(|ms| ms > 0),
            "{row:?}"
        );

        let created = (1_500_000_000i64 + 2_082_844_800) as u32;
        let mut movie = mp4(b"isom", 1000, 61_000, created, (1280, 720), 64);
        movie.extend_from_slice(uniq().as_bytes());
        let vhash = Sha256::digest(&movie).to_vec();
        storage
            .put_bytes(db, "movies/m.mp4", &movie)
            .await
            .expect("put mp4");
        assert!(task_of(db, &vhash, queue::KIND_THUMBNAILS).await.is_none());
        run_task(db, &vhash, queue::KIND_AUDIO_META, "").await;
        let v = video::Entity::find_by_id(vhash.clone())
            .one(db)
            .await
            .expect("query")
            .expect("video row");
        assert_eq!(v.container, "mp4");
        assert_eq!(
            (v.width, v.height, v.duration_ms),
            (Some(1280), Some(720), Some(61_000))
        );
        assert_eq!(v.recorded_at.map(|t| t.timestamp()), Some(1_500_000_000));

        // Garbage-collected with the content.
        storage.remove(db, "music/a.mp3").await.expect("remove");
        storage.remove(db, "movies/m.mp4").await.expect("remove");
        assert!(
            audio::Entity::find_by_id(hash)
                .one(db)
                .await
                .expect("q")
                .is_none()
        );
        assert!(
            video::Entity::find_by_id(vhash)
                .one(db)
                .await
                .expect("q")
                .is_none()
        );
        let _ = std::fs::remove_dir_all(root);
    });
}

#[test]
fn core_probes_an_s3_object_by_ranged_reads() {
    runtime().block_on(async {
        let db = test_db().await;
        let s3 = FakeS3::start().await;
        let owner = make_user(db, "am3", "pw").await;
        let storage = Storage::open(s3.make_storage(db, &owner, "media").await, db);
        let title = format!("S3 {}", uniq());
        let bytes = song(&title);
        let hash = Sha256::digest(&bytes).to_vec();
        storage.put_bytes(db, "s.mp3", &bytes).await.expect("put");
        assert_eq!(
            run_task(db, &hash, queue::KIND_AUDIO_META, "").await.status,
            "done"
        );
        let row = audio::Entity::find_by_id(hash)
            .one(db)
            .await
            .expect("q")
            .expect("row");
        assert_eq!(row.title.as_deref(), Some(title.as_str()));
    });
}

async fn post(
    db: &DatabaseConnection,
    task: &task::Model,
    token: &str,
    body: String,
) -> StatusCode {
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("/api/worker/tasks/{}/result", task.id))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .expect("request");
    send(web::routes().with_state(make_state(db.clone())), req)
        .await
        .0
}

fn wire(result: TaskResult) -> String {
    serde_json::to_string(&Envelope::new(result)).expect("encode")
}

#[test]
fn a_worker_result_is_validated_and_stored_once() {
    runtime().block_on(async {
        let db = test_db().await;
        let (storage, root) = local(db).await;
        let bytes = song(&format!("W {}", uniq()));
        let hash = Sha256::digest(&bytes).to_vec();
        storage.put_bytes(db, "w.mp3", &bytes).await.expect("put");
        let (w, token) = new_worker(db, &format!("am-{}", uniq())).await;
        let queued = task_of(db, &hash, queue::KIND_AUDIO_META)
            .await
            .expect("queued");
        let mut claimed = queue::claim(db, &[queue::KIND_AUDIO_META], Some(&[queued.id]), 1)
            .await
            .expect("claim");
        let mut am: task::ActiveModel = claimed.remove(0).into();
        am.worker_id = Set(Some(w.id));
        let leased = am.update(db).await.expect("lease");

        let tags = |title: &str| AudioMetaResult {
            audio: Some(AudioTags {
                title: Some(title.into()),
                ..Default::default()
            }),
            video: None,
        };
        let bad = wire(TaskResult::AudioMeta(Box::new(tags("line\nbreak"))));
        assert_eq!(
            post(db, &leased, &token, bad).await,
            StatusCode::BAD_REQUEST
        );
        let foreign = wire(TaskResult::Thumbnails { none: true });
        assert_eq!(
            post(db, &leased, &token, foreign).await,
            StatusCode::BAD_REQUEST
        );
        assert!(
            audio::Entity::find_by_id(hash.clone())
                .one(db)
                .await
                .expect("q")
                .is_none()
        );

        let good = wire(TaskResult::AudioMeta(Box::new(tags("From the worker"))));
        assert_eq!(
            post(db, &leased, &token, good.clone()).await,
            StatusCode::OK
        );
        let row = audio::Entity::find_by_id(hash)
            .one(db)
            .await
            .expect("q")
            .expect("row");
        assert_eq!(row.title.as_deref(), Some("From the worker"));
        assert_eq!(
            task_of(db, &leased.hash, queue::KIND_AUDIO_META)
                .await
                .unwrap()
                .status,
            "done"
        );
        assert_eq!(
            post(db, &leased, &token, good).await,
            StatusCode::NOT_FOUND,
            "fenced"
        );
        let _ = std::fs::remove_dir_all(root);
    });
}

#[test]
fn the_backfill_queues_audio_meta_and_cover_art_for_media_without_them() {
    runtime().block_on(async {
        let db = test_db().await;
        let (storage, root) = local(db).await;
        let bytes = song(&format!("B {}", uniq()));
        let hash = Sha256::digest(&bytes).to_vec();
        storage.put_bytes(db, "b.mp3", &bytes).await.expect("put");
        // As stored before #99: neither the tags nor the cover-art task.
        task::Entity::delete_many()
            .filter(task::Column::Hash.eq(hash.clone()))
            .filter(task::Column::Kind.is_in([queue::KIND_AUDIO_META, queue::KIND_THUMBNAILS]))
            .exec(db)
            .await
            .expect("forget the tasks");
        // A done backfill of an earlier run stays done; start it over.
        let kind = queue::KIND_AUDIO_META_BACKFILL;
        let rearm = queue::OnExisting::Rearm;
        queue::enqueue(db, &[], kind, serde_json::json!({}), "", rearm)
            .await
            .expect("arm");
        assert_eq!(run_task(db, &[], kind, "").await.status, "done");
        assert!(
            task_of(db, &hash, queue::KIND_AUDIO_META).await.is_some(),
            "re-queued"
        );
        assert!(
            task_of(db, &hash, queue::KIND_THUMBNAILS).await.is_some(),
            "cover art queued"
        );
        let _ = std::fs::remove_dir_all(root);
    });
}

async fn status(db: &DatabaseConnection, id: uuid::Uuid) -> String {
    task::Entity::find_by_id(id)
        .one(db)
        .await
        .expect("q")
        .expect("task")
        .status
}

/// Like `metadata` (ADR 0010): the runner leaves `audio_meta` to
/// a live worker serving it and runs it itself otherwise.
#[test]
fn core_runs_audio_meta_only_while_no_worker_serving_it_is_alive() {
    runtime().block_on(async {
        let db = test_db().await;
        let hash = format!("am-grace-{}", uniq()).into_bytes();
        queue::enqueue_thumbnails(db, &hash, "audio/mpeg", queue::OnExisting::Keep)
            .await
            .expect("enqueue");
        let id = task_of(db, &hash, queue::KIND_AUDIO_META)
            .await
            .expect("queued")
            .id;
        let (alive, _) = new_worker(db, &format!("am-grace-{}", uniq())).await;
        let runner = || {
            TaskRunner::new(Config::get().database_url.clone(), 2, 1)
                .only(vec![id])
                .worker_grace(Duration::from_secs(120))
                .spawn()
        };
        let serves = [queue::KIND_AUDIO_META];
        assert!(
            byteburrow::auth::worker::announce(db, alive.id, &serves, &[])
                .await
                .expect("announce")
        );
        let deferring = runner().await.expect("spawn");
        tokio::time::sleep(Duration::from_millis(1500)).await;
        deferring.stop().await;
        assert_eq!(status(db, id).await, "pending");

        assert!(
            byteburrow::auth::worker::announce(db, alive.id, &[], &[])
                .await
                .expect("announce")
        );
        let running = runner().await.expect("spawn");
        for _ in 0..100 {
            if status(db, id).await == "done" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        running.stop().await;
        assert_eq!(
            status(db, id).await,
            "done",
            "unreferenced content: a no-op"
        );
        byteburrow::entity::worker::Entity::delete_by_id(alive.id)
            .exec(db)
            .await
            .expect("delete worker");
    });
}
