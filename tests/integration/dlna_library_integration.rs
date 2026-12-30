//! #99 (ADR 0022), beyond the main fixture of `dlna_integration`: Music
//! grouped by the album artist (a compilation stays one album, two artists'
//! albums of one name stay two) and an S3 storage browsed and streamed
//! with `Range` through the read API.

use crate::common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use byteburrow::migration::Migrator;
use byteburrow::storage::Storage;
use byteburrow_worker::media::fixtures::mp3;
use common::dlna::{HOST, children, server, settle, storage_of};
use common::s3::FakeS3;
use common::scratch::scratch_db_with;
use common::*;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use sea_orm_migration::MigratorTrait;

fn song(tags: &[(&str, &str)]) -> Vec<u8> {
    mp3(tags, None, 10)
}

#[test]
fn music_goes_by_the_album_artist() {
    runtime().block_on(async {
        let (_scratch, db) = scratch_db_with(test_db().await, 4).await;
        Migrator::up(&db, None).await.expect("migrate");
        let (shown, root) = storage_of(&db, true).await;
        let files = [
            (
                "c1.mp3",
                song(&[
                    ("TIT2", "One"),
                    ("TPE1", "X"),
                    ("TPE2", "Various"),
                    ("TALB", "Comp"),
                    ("TRCK", "1"),
                ]),
            ),
            (
                "c2.mp3",
                song(&[
                    ("TIT2", "Two"),
                    ("TPE1", "Y"),
                    ("TPE2", "Various"),
                    ("TALB", "Comp"),
                    ("TRCK", "2"),
                ]),
            ),
            (
                "h1.mp3",
                song(&[("TIT2", "H1"), ("TPE1", "P"), ("TALB", "Hits")]),
            ),
            (
                "h2.mp3",
                song(&[("TIT2", "H2"), ("TPE1", "Q"), ("TALB", "Hits")]),
            ),
            ("u.mp3", song(&[("TIT2", "U"), ("TPE1", "P")])),
            ("v.mp3", song(&[("TIT2", "V"), ("TPE1", "Q")])),
        ];
        for (path, bytes) in &files {
            shown.put_bytes(&db, path, bytes).await.expect("put");
        }
        settle(&db).await;
        let app = &server(&db);

        let artists = children(app, "music/artists").await;
        assert_eq!(artists.titles(), ["P", "Q", "Various"]);
        assert_eq!(artists.by_title("P").child_count, Some(2), "Hits, unknown");
        let various = children(app, &artists.by_title("Various").id).await;
        assert_eq!(various.titles(), ["Comp"]);
        assert_eq!(
            children(app, &various.objects[0].id).await.titles(),
            ["One", "Two"],
            "one album, by track"
        );

        let albums = children(app, "music/albums").await;
        assert_eq!(albums.titles(), ["Comp", "Hits", "Hits", "Unknown album"]);
        assert_eq!(
            albums.ids(),
            [
                "music/albums/Various/Comp",
                "music/albums/P/Hits",
                "music/albums/Q/Hits",
                "music/albums/-/-",
            ]
        );
        assert_eq!(children(app, "music/albums/Q/Hits").await.titles(), ["H2"]);
        assert_eq!(
            children(app, "music/albums/-/-").await.titles(),
            ["U", "V"],
            "one unknown album, whoever the artist"
        );
        let _ = std::fs::remove_dir_all(root);
    });
}

#[test]
fn an_s3_storage_is_browsed_and_streamed_with_range() {
    runtime().block_on(async {
        let (_scratch, db) = scratch_db_with(test_db().await, 4).await;
        Migrator::up(&db, None).await.expect("migrate");
        let s3 = FakeS3::start().await;
        let owner = make_user(&db, "dlna_s3", "pw").await;
        let mut row: byteburrow::entity::storage::ActiveModel =
            s3.make_storage(&db, &owner, "media").await.into();
        row.dlna = Set(true);
        let model = row.update(&db).await.expect("flag");
        let storage = Storage::open(model.clone(), &db);
        let bytes = song(&[("TIT2", "Cloud"), ("TPE1", "S3")]);
        storage
            .put_bytes(&db, "cloud.mp3", &bytes)
            .await
            .expect("put");
        settle(&db).await;
        let app = server(&db);

        let root = children(&app, "0").await;
        let shown = root.by_title(&model.name);
        let listed = children(&app, &shown.id).await;
        assert_eq!(listed.titles(), ["Cloud"]);
        assert_eq!(children(&app, "music/tracks").await.titles(), ["Cloud"]);

        let entry = byteburrow::entity::entry::Entity::find()
            .filter(byteburrow::entity::entry::Column::StorageId.eq(model.id))
            .filter(byteburrow::entity::entry::Column::Path.eq("cloud.mp3"))
            .one(&db)
            .await
            .expect("query")
            .expect("entry");
        let req = Request::builder()
            .uri(format!("/media/{}", entry.id))
            .header(header::HOST, HOST)
            .header(header::RANGE, "bytes=0-9")
            .body(Body::empty())
            .expect("request");
        let (status, headers, body) = send(app, req).await;
        assert_eq!(status, StatusCode::PARTIAL_CONTENT);
        assert_eq!(headers[header::CONTENT_TYPE], "audio/mpeg");
        assert_eq!(
            headers[header::CONTENT_RANGE],
            format!("bytes 0-9/{}", bytes.len()).as_str()
        );
        assert_eq!(headers["transferMode.dlna.org"], "Streaming");
        assert!(
            headers["contentFeatures.dlna.org"]
                .to_str()
                .expect("ascii")
                .starts_with("DLNA.ORG_OP=01")
        );
        assert_eq!(body.as_bytes(), &bytes[..10]);
    });
}
