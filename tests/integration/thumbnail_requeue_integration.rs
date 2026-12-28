//! #119 review: a `thumbnails` task also follows content that gets an
//! image name by a rename or has image bytes under another name, and the force mode of the per-file hash
//! endpoint re-arms a failed one.

use crate::common;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use byteburrow::entity::task;
use byteburrow::job::queue;
use byteburrow::storage::Storage;
use common::image::bmp;
use common::*;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use sha2::{Digest, Sha256};

async fn thumbnails_task(db: &DatabaseConnection, hash: &[u8]) -> Option<task::Model> {
    task::Entity::find()
        .filter(task::Column::Hash.eq(hash.to_vec()))
        .filter(task::Column::Kind.eq(queue::KIND_THUMBNAILS))
        .one(db)
        .await
        .expect("query task")
}

fn unique_image() -> Vec<u8> {
    bmp(8, 8, &Sha256::digest(uniq().as_bytes()))
}

#[test]
fn renaming_queues_thumbnails_only_when_the_bytes_allow_an_image() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "thren", "pw").await;
        let (stor, root) = make_storage(db, &owner).await;
        let storage = Storage::new(stor);
        // Bytes with no image signature: no name makes them an image.
        let row = storage
            .put_bytes(db, "upload.bin", uniq().as_bytes())
            .await
            .expect("put");
        let hash = row.hash.expect("hashed");
        assert!(thumbnails_task(db, &hash).await.is_none(), "no image");
        storage
            .rename(db, "upload.bin", "photo.bmp", false)
            .await
            .expect("rename to an image name");
        assert!(thumbnails_task(db, &hash).await.is_none(), "still no image");

        // TIFF bytes under a RAW name are no thumbnailable TIFF until a
        // rename leaves the RAW family.
        let tiff = [&b"II*\0\x08\0\0\0"[..], uniq().as_bytes()].concat();
        let raw = storage
            .put_bytes(db, "raw.nef", &tiff)
            .await
            .expect("put raw");
        let raw = raw.hash.expect("hashed");
        assert!(thumbnails_task(db, &raw).await.is_none(), "a RAW");
        storage
            .rename(db, "raw.nef", "raw.dng", false)
            .await
            .expect("rename to another RAW");
        assert!(thumbnails_task(db, &raw).await.is_none(), "still a RAW");
        storage
            .rename(db, "raw.dng", "scan.tif", false)
            .await
            .expect("rename to a TIFF");
        assert!(thumbnails_task(db, &raw).await.is_some(), "a TIFF now");

        // Image bytes under a name that does not say so are queued too.
        let misnamed = storage
            .put_bytes(db, "scan.dat", &unique_image())
            .await
            .expect("put misnamed");
        let misnamed = misnamed.hash.expect("hashed");
        assert!(thumbnails_task(db, &misnamed).await.is_some(), "by bytes");
        std::fs::remove_dir_all(root).ok();
    });
}

#[test]
fn force_hash_rearms_a_failed_thumbnails_task() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "thforce", "pw").await;
        let mut admin: byteburrow::entity::user::ActiveModel = owner.clone().into();
        admin.admin = Set(true);
        admin.update(db).await.expect("make admin");
        let (stor, root) = make_storage(db, &owner).await;
        let row = Storage::new(stor.clone())
            .put_bytes(db, "pic.bmp", &unique_image())
            .await
            .expect("put");
        let hash = row.hash.expect("hashed");
        let queued = thumbnails_task(db, &hash).await.expect("queued");
        let mut failed: task::ActiveModel = queued.into();
        failed.status = Set("failed".into());
        failed.worker_id = Set(None);
        failed.update(db).await.expect("fail the task");

        let req = Request::builder()
            .method("POST")
            .uri(format!(
                "/api/storage/{}/hash?path=pic.bmp&mode=force",
                stor.id
            ))
            .header("Authorization", bearer(db, &owner).await)
            .body(Body::empty())
            .expect("request");
        let (status, _, body) = send(full_app(db), req).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let rearmed = thumbnails_task(db, &hash).await.expect("still there");
        assert_ne!(rearmed.status, "failed", "re-armed: {rearmed:?}");
        std::fs::remove_dir_all(root).ok();
    });
}
