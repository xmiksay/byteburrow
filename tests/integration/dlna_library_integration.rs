//! #99 (ADR 0022), beyond the main fixture of `dlna_integration`: Music
//! grouped by the album artist (a compilation stays one album, two artists'
//! albums of one name stay two) and an S3 storage browsed and streamed
//! with `Range` through the read API; playlists are no media.

use crate::common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use byteburrow::entity::{entry, task};
use byteburrow::migration::Migrator;
use byteburrow::storage::Storage;
use byteburrow_worker::media::fixtures::mp3;
use common::dlna::{HOST, children, server, settle, storage_of};
use common::s3::FakeS3;
use common::scratch::scratch_db_with;
use common::*;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, Set};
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

/// Playlists are typed audio or video by extension but hold no media: no
/// track, no folder item, no media URL, no `audio_meta` or cover-art task.
#[test]
fn playlists_are_no_media() {
    runtime().block_on(async {
        let (_scratch, db) = scratch_db_with(test_db().await, 4).await;
        Migrator::up(&db, None).await.expect("migrate");
        let (shown, root) = storage_of(&db, true).await;
        let playlists = [
            ("a.m3u", "#EXTM3U\nsong.mp3\n", "audio/x-mpegurl"),
            ("b.m3u8", "#EXTM3U\nsong.mp3\n", "audio/x-mpegurl"),
            ("c.pls", "[playlist]\nFile1=song.mp3\n", "audio/scpls"),
        ];
        for (path, text, _) in &playlists {
            shown
                .put_bytes(&db, path, text.as_bytes())
                .await
                .expect("put");
        }
        shown
            .put_bytes(&db, "song.mp3", &song(&[("TIT2", "Song")]))
            .await
            .expect("put");
        settle(&db).await;
        let app = &server(&db);

        for (path, _, content_type) in &playlists {
            let row = entry::Entity::find()
                .filter(entry::Column::StorageId.eq(shown.model.id))
                .filter(entry::Column::Path.eq(*path))
                .one(&db)
                .await
                .expect("query")
                .expect("entry");
            assert_eq!(row.content_type.as_deref(), Some(*content_type), "{path}");
            let queued = task::Entity::find()
                .filter(task::Column::Hash.eq(row.hash.clone().expect("hashed")))
                .filter(task::Column::Kind.is_in(["audio_meta", "thumbnails"]))
                .all(&db)
                .await
                .expect("tasks");
            assert!(queued.is_empty(), "{path}: {queued:?}");
            let req = Request::builder()
                .uri(format!("/media/{}", row.id))
                .header(header::HOST, HOST)
                .body(Body::empty())
                .expect("request");
            assert_eq!(send(app.clone(), req).await.0, StatusCode::NOT_FOUND);
        }
        assert_eq!(children(app, "music/tracks").await.titles(), ["Song"]);
        let folder = children(app, &format!("s:{}", shown.model.id)).await;
        assert_eq!(folder.titles(), ["Song"]);

        // Nor does the backfill queue them.
        let kind = byteburrow::job::queue::KIND_AUDIO_META_BACKFILL;
        let rearm = byteburrow::job::queue::OnExisting::Rearm;
        byteburrow::job::queue::enqueue(&db, &[], kind, serde_json::json!({}), "", rearm)
            .await
            .expect("arm");
        assert_eq!(run_task(&db, &[], kind, "").await.status, "done");
        let media_tasks = task::Entity::find()
            .filter(task::Column::Kind.is_in(["audio_meta", "thumbnails"]))
            .count(&db)
            .await
            .expect("count");
        assert_eq!(media_tasks, 2, "the song's audio_meta and cover art only");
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
