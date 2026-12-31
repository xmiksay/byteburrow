//! #99 (ADR 0022): the UPnP/DLNA server's HTTP side against a fixture
//! library in a scratch database — the descriptions, `Browse` of every
//! root container and library level with paging, `BrowseMetadata`, unknown
//! ids, a storage that is not flagged invisible everywhere, media streaming
//! with `Range` and the DLNA headers, and no write action anywhere.

use crate::common;

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use byteburrow::dlna::{DlnaServer, router};
use byteburrow::entity::{entry, storage, thumbnail};
use byteburrow::migration::Migrator;
use byteburrow_worker::media::fixtures::{COVER_PNG, flac, mp3, mp4};
use common::dlna::{
    self, HOST, browse, children, fault_code, metadata, settle, soap, storage_of, try_browse,
};
use common::image::{bmp, jpeg_with_exif};
use common::scratch::scratch_db_with;
use common::*;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use sea_orm_migration::MigratorTrait;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn tagged(title: &str, artist: &str, album: &str, track: &str, genre: &str) -> Vec<u8> {
    mp3(
        &[
            ("TIT2", title),
            ("TPE1", artist),
            ("TALB", album),
            ("TRCK", track),
            ("TCON", genre),
        ],
        Some(&COVER_PNG),
        20,
    )
}

struct Library {
    app: Router,
    db: DatabaseConnection,
    exported: storage::Model,
    hidden: storage::Model,
    roots: Vec<PathBuf>,
}

impl Library {
    async fn entry(&self, stor: &storage::Model, path: &str) -> entry::Model {
        entry::Entity::find()
            .filter(entry::Column::StorageId.eq(stor.id))
            .filter(entry::Column::Path.eq(path))
            .one(&self.db)
            .await
            .expect("query")
            .unwrap_or_else(|| panic!("no entry {path}"))
    }

    async fn request(
        &self,
        method: Method,
        uri: &str,
        range: Option<&str>,
    ) -> axum::response::Response {
        use tower::ServiceExt;
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, HOST);
        if let Some(r) = range {
            req = req.header(header::RANGE, r);
        }
        self.app
            .clone()
            .oneshot(req.body(Body::empty()).expect("request"))
            .await
            .expect("response")
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        for root in &self.roots {
            let _ = std::fs::remove_dir_all(root);
        }
    }
}

/// The fixture: an exported storage with music, photos and a movie (and a
/// text file, which is no media), and a storage that is not flagged.
async fn library(db: DatabaseConnection) -> Library {
    let (shown, shown_root) = storage_of(&db, true).await;
    let (hidden, hidden_root) = storage_of(&db, false).await;
    let b = tagged("Bee", "Artist A", "Album X", "1", "Jazz");
    let files: Vec<(&str, Vec<u8>)> = vec![
        (
            "Music/a.mp3",
            tagged("Ay", "Artist A", "Album X", "2", "Jazz"),
        ),
        ("Music/b.mp3", b.clone()),
        ("Music/b copy.mp3", b.clone()),
        (
            "Music/c.flac",
            flac(
                &[
                    "TITLE=Cee",
                    "ARTIST=Artist B",
                    "ALBUM=Album Y",
                    "GENRE=Rock",
                ],
                8000,
                8000,
                None,
            ),
        ),
        ("untagged.mp3", mp3(&[], None, 10)),
        ("Photos/p.jpg", jpeg_with_exif()),
        ("Photos/q.bmp", bmp(4, 4, b"dlna")),
        // Created 2017-07-14 02:40:00 UTC.
        (
            "Movies/m.mp4",
            mp4(
                b"isom",
                1000,
                90_500,
                (1_500_000_000i64 + 2_082_844_800) as u32,
                (1920, 1080),
                32,
            ),
        ),
        ("notes.txt", b"not media".to_vec()),
    ];
    for (path, bytes) in &files {
        shown.put_bytes(&db, path, bytes).await.expect("put");
    }
    hidden
        .put_bytes(
            &db,
            "secret.mp3",
            &tagged("Secret", "Hidden", "H", "1", "Noise"),
        )
        .await
        .expect("put");
    hidden.put_bytes(&db, "b.mp3", &b).await.expect("put");

    settle(&db).await;

    Library {
        app: dlna::server(&db),
        db,
        exported: shown.model.clone(),
        hidden: hidden.model.clone(),
        roots: vec![shown_root, hidden_root],
    }
}

#[test]
fn browsing_the_root_folders_and_every_library() {
    runtime().block_on(async {
        let (_scratch, db) = scratch_db_with(test_db().await, 4).await;
        Migrator::up(&db, None).await.expect("migrate");
        let lib = library(db).await;
        let app = &lib.app;

        let root = children(app, "0").await;
        assert_eq!(
            root.titles(),
            ["Photos", "Music", "Movies", lib.exported.name.as_str()]
        );
        assert_eq!(
            root.total, 4,
            "the storage that is not flagged is not listed"
        );
        let shown = root.by_title(&lib.exported.name);
        assert_eq!(shown.id, format!("s:{}", lib.exported.id));
        assert_eq!(
            shown.child_count,
            Some(4),
            "three folders and one media file"
        );

        // The folder tree: folders first, then media files, by name.
        let top = children(app, &shown.id).await;
        assert_eq!(top.titles(), ["Movies", "Music", "Photos", "untagged.mp3"]);
        let music = children(app, &top.by_title("Music").id).await;
        assert_eq!(
            music.titles(),
            ["Ay", "Bee", "Bee", "Cee"],
            "duplicates stay in folders"
        );
        let ay = music.by_title("Ay");
        let a_entry = lib.entry(&lib.exported, "Music/a.mp3").await;
        assert_eq!(ay.id, format!("i:{}", a_entry.id));
        assert_eq!(ay.class, "object.item.audioItem.musicTrack");
        assert_eq!(
            ay.url.as_deref(),
            Some(format!("http://{HOST}/media/{}", a_entry.id).as_str())
        );
        assert!(
            ay.protocol
                .as_deref()
                .unwrap()
                .starts_with("http-get:*:audio/mpeg:DLNA.ORG_OP=01")
        );
        assert_eq!(ay.size.as_deref(), Some(a_entry.size.to_string().as_str()));
        assert!(ay.duration.is_some() && ay.art.is_none(), "{ay:?}");

        // Photos by year and month, the image without EXIF undated.
        let photos = children(app, "photos").await;
        assert_eq!(photos.titles(), ["2021", "Undated"]);
        assert_eq!(children(app, "photos/2021").await.titles(), ["2021-06"]);
        let june = children(app, "photos/2021/06").await;
        assert_eq!(june.titles(), ["p.jpg"]);
        assert_eq!(june.objects[0].class, "object.item.imageItem.photo");
        assert_eq!(children(app, "photos/undated").await.titles(), ["q.bmp"]);

        // Music: artists → albums → tracks in track order.
        let lib_music = children(app, "music").await;
        assert_eq!(
            lib_music.titles(),
            ["Artists", "Albums", "Genres", "All tracks"]
        );
        let artists = children(app, "music/artists").await;
        assert_eq!(artists.titles(), ["Artist A", "Artist B", "Unknown artist"]);
        assert_eq!(artists.by_title("Artist A").child_count, Some(1));
        let albums_of_a = children(app, &artists.by_title("Artist A").id).await;
        assert_eq!(albums_of_a.titles(), ["Album X"]);
        let x = children(app, &albums_of_a.objects[0].id).await;
        assert_eq!(
            x.titles(),
            ["Bee", "Ay"],
            "by track number; one copy of Bee"
        );
        assert_eq!(x.objects[0].track.as_deref(), Some("1"));
        assert_eq!(x.objects[0].parent, albums_of_a.objects[0].id);
        assert_eq!(
            children(app, "music/albums").await.titles(),
            ["Album X", "Album Y", "Unknown album"]
        );
        let genres = children(app, "music/genres").await;
        assert_eq!(genres.titles(), ["Jazz", "Rock", "Unknown genre"]);
        assert_eq!(
            children(app, &genres.by_title("Rock").id).await.titles(),
            ["Cee"]
        );
        let tracks = children(app, "music/tracks").await;
        assert_eq!(tracks.titles(), ["Ay", "Bee", "Cee", "untagged.mp3"]);
        let bee = lib.entry(&lib.exported, "Music/b.mp3").await;
        assert_eq!(
            tracks.by_title("Bee").id,
            format!("i:{}", bee.id),
            "the oldest exported copy"
        );

        // Movies by name and by date.
        assert_eq!(
            children(app, "movies").await.titles(),
            ["All movies", "By date"]
        );
        let all = children(app, "movies/all").await;
        assert_eq!(all.titles(), ["m.mp4"]);
        let m = &all.objects[0];
        assert_eq!(m.class, "object.item.videoItem");
        assert_eq!(m.resolution.as_deref(), Some("1920x1080"));
        assert_eq!(m.duration.as_deref(), Some("0:01:30.500"));
        assert_eq!(children(app, "movies/date").await.titles(), ["2017"]);
        assert_eq!(children(app, "movies/date/2017").await.titles(), ["m.mp4"]);

        // Paging.
        let page = browse(app, "music/tracks", "BrowseDirectChildren", 1, 2).await;
        assert_eq!((page.returned, page.total), (2, 4));
        assert_eq!(page.titles(), ["Bee", "Cee"]);
        let past = browse(app, "music/tracks", "BrowseDirectChildren", 9, 2).await;
        assert_eq!((past.returned, past.total), (0, 4));
        let across = browse(app, &shown.id, "BrowseDirectChildren", 2, 2).await;
        assert_eq!(
            across.titles(),
            ["Photos", "untagged.mp3"],
            "folders then files"
        );

        // BrowseMetadata.
        let meta = metadata(app, "0").await;
        assert_eq!(
            (meta.parent.as_str(), meta.title.as_str(), meta.child_count),
            ("-1", "Test Server", Some(4))
        );
        let meta = metadata(app, &shown.id).await;
        assert_eq!((meta.parent.as_str(), meta.child_count), ("0", Some(4)));
        let dir = metadata(app, &top.by_title("Music").id).await;
        assert_eq!(
            (dir.parent.as_str(), dir.title.as_str()),
            (shown.id.as_str(), "Music")
        );
        let item = metadata(app, &ay.id).await;
        assert_eq!(item.parent, top.by_title("Music").id);
        assert_eq!(item.url, ay.url);
        let artist = metadata(app, &artists.by_title("Artist A").id).await;
        assert_eq!(
            (artist.parent.as_str(), artist.class.as_str()),
            ("music/artists", "object.container.person.musicArtist")
        );
        assert_eq!(
            metadata(app, "music/artists/-").await.title,
            "Unknown artist"
        );

        // The fixed grouping containers are listed without childCount (no
        // aggregation just to list them); their own metadata counts.
        for lib_child in &root.objects[..3] {
            assert_eq!(lib_child.child_count, None, "{lib_child:?}");
        }
        assert!(lib_music.objects.iter().all(|o| o.child_count.is_none()));
        let movies = children(app, "movies").await;
        assert!(movies.objects.iter().all(|o| o.child_count.is_none()));
        for (id, n) in [
            ("photos", 2),
            ("music", 4),
            ("movies", 2),
            ("music/artists", 3),
            ("music/tracks", 4),
            ("movies/date", 1),
        ] {
            assert_eq!(metadata(app, id).await.child_count, Some(n), "{id}");
        }
        let artists_page = browse(app, "music/artists", "BrowseDirectChildren", 0, 1).await;
        assert_eq!((artists_page.returned, artists_page.total), (1, 3));

        // Album art once the content has thumbnails.
        thumbnail::ActiveModel {
            hash: Set(a_entry.hash.clone().expect("hashed")),
            created_at: Set(chrono::Utc::now()),
        }
        .insert(&lib.db)
        .await
        .expect("thumbnail row");
        let art = metadata(app, &ay.id).await.art.expect("album art");
        let hex = hex::encode(a_entry.hash.as_ref().unwrap());
        assert_eq!(art, format!("http://{HOST}/thumbnail/{hex}/small"));
        let res = lib
            .request(Method::GET, &format!("/thumbnail/{hex}/small"), None)
            .await;
        assert_eq!(
            res.status(),
            StatusCode::NOT_FOUND,
            "the route answers; no file here"
        );
    });
}

#[test]
fn nothing_outside_flagged_storages_is_reachable_and_nothing_writes() {
    runtime().block_on(async {
        let (_scratch, db) = scratch_db_with(test_db().await, 4).await;
        Migrator::up(&db, None).await.expect("migrate");
        let lib = library(db).await;
        let app = &lib.app;
        let secret = lib.entry(&lib.hidden, "secret.mp3").await;
        let notes = lib.entry(&lib.exported, "notes.txt").await;

        for id in [
            "nope".to_string(),
            "photos/2020".into(),
            "music/artists/Hidden".into(),
            "music/genres/Noise".into(),
            format!("s:{}", lib.hidden.id),
            format!("i:{}", secret.id),
            format!("i:{}", notes.id),
            format!("d:{}", uuid::Uuid::new_v4()),
            "../../etc/passwd".into(),
        ] {
            for flag in ["BrowseMetadata", "BrowseDirectChildren"] {
                let (status, body) = try_browse(app, &id, flag, 0, 0).await;
                assert_eq!(
                    status,
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "{id} {flag}: {body}"
                );
                assert_eq!(fault_code(&body), 701, "{id} {flag}: {body}");
            }
        }
        let (status, body) = try_browse(app, "0", "BrowseEverything", 0, 0).await;
        assert_eq!(
            (status, fault_code(&body)),
            (StatusCode::INTERNAL_SERVER_ERROR, 402)
        );

        // Read-only: no write action exists, on either service.
        for (service, action) in [
            ("ContentDirectory", "CreateObject"),
            ("ContentDirectory", "DestroyObject"),
            ("ContentDirectory", "UpdateObject"),
            ("ContentDirectory", "ImportResource"),
            ("ContentDirectory", "Search"),
            ("ConnectionManager", "PrepareForConnection"),
        ] {
            let req = soap(service, action, &[("ObjectID", "0"), ("ContainerID", "0")]);
            let (status, _, body) = send(app.clone(), req).await;
            assert_eq!(
                (status, fault_code(&body)),
                (StatusCode::INTERNAL_SERVER_ERROR, 401),
                "{action}"
            );
        }

        // Media: only media files of flagged storages, by id.
        let a = lib.entry(&lib.exported, "Music/a.mp3").await;
        let bytes = std::fs::read(lib.roots[0].join("Music/a.mp3")).expect("file");
        let res = lib
            .request(Method::GET, &format!("/media/{}", a.id), Some("bytes=0-9"))
            .await;
        assert_eq!(res.status(), StatusCode::PARTIAL_CONTENT);
        let h = res.headers().clone();
        assert_eq!(h[header::CONTENT_TYPE], "audio/mpeg");
        assert_eq!(
            h[header::CONTENT_RANGE],
            format!("bytes 0-9/{}", bytes.len()).as_str()
        );
        assert_eq!(h["transferMode.dlna.org"], "Streaming");
        assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(h[header::X_FRAME_OPTIONS], "DENY");
        assert!(
            h["contentFeatures.dlna.org"]
                .to_str()
                .unwrap()
                .starts_with("DLNA.ORG_OP=01")
        );
        assert_eq!(body_string(res).await.as_bytes(), &bytes[..10]);
        let head = lib
            .request(Method::HEAD, &format!("/media/{}", a.id), None)
            .await;
        assert_eq!(head.status(), StatusCode::OK);
        assert_eq!(
            head.headers()[header::CONTENT_LENGTH],
            bytes.len().to_string().as_str()
        );
        let photo = lib.entry(&lib.exported, "Photos/p.jpg").await;
        let res = lib
            .request(Method::GET, &format!("/media/{}", photo.id), None)
            .await;
        assert_eq!(res.headers()["transferMode.dlna.org"], "Interactive");
        for uri in [
            format!("/media/{}", secret.id),
            format!("/media/{}", notes.id),
            format!("/media/{}", uuid::Uuid::new_v4()),
            "/media/..%2F..%2Fetc%2Fpasswd".into(),
            "/media/Music/a.mp3".into(),
        ] {
            let res = lib.request(Method::GET, &uri, None).await;
            assert_eq!(res.status(), StatusCode::NOT_FOUND, "{uri}");
        }
        for method in [Method::PUT, Method::DELETE, Method::POST] {
            let res = lib
                .request(method.clone(), &format!("/media/{}", a.id), None)
                .await;
            assert_eq!(res.status(), StatusCode::METHOD_NOT_ALLOWED, "{method}");
        }
        assert!(bytes == std::fs::read(lib.roots[0].join("Music/a.mp3")).expect("file"));

        // Unflagging a storage hides it at once.
        let mut row: storage::ActiveModel = lib.exported.clone().into();
        row.dlna = Set(false);
        row.update(&lib.db).await.expect("unflag");
        assert_eq!(
            children(app, "0").await.titles(),
            ["Photos", "Music", "Movies"]
        );
        assert_eq!(children(app, "music/tracks").await.total, 0);
        let res = lib
            .request(Method::GET, &format!("/media/{}", a.id), None)
            .await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    });
}

#[test]
fn descriptions_connection_manager_and_a_real_listener() {
    runtime().block_on(async {
        let (_scratch, db) = scratch_db_with(test_db().await, 2).await;
        Migrator::up(&db, None).await.expect("migrate");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = DlnaServer::new(db, "Living Room", PathBuf::from(thumbnail_dir()), addr);
        let uuid = server.uuid;
        let app = router(Arc::new(server));
        let served = app
            .clone()
            .into_make_service_with_connect_info::<std::net::SocketAddr>();
        tokio::spawn(async move { axum::serve(listener, served).await });

        let mut tcp = tokio::net::TcpStream::connect(addr).await.expect("connect");
        tcp.write_all(b"GET /description.xml HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .await
            .expect("write");
        let mut answer = String::new();
        tcp.read_to_string(&mut answer).await.expect("read");
        assert!(answer.starts_with("HTTP/1.1 200 OK"), "{answer}");
        assert!(
            answer.contains("<deviceType>urn:schemas-upnp-org:device:MediaServer:1</deviceType>")
        );
        assert!(answer.contains("<friendlyName>Living Room</friendlyName>"));
        assert!(answer.contains(&format!("<UDN>uuid:{uuid}</UDN>")));

        for (uri, needle) in [
            ("/scpd/ContentDirectory.xml", "<name>Browse</name>"),
            (
                "/scpd/ConnectionManager.xml",
                "<name>GetProtocolInfo</name>",
            ),
        ] {
            let req = Request::builder()
                .uri(uri)
                .body(Body::empty())
                .expect("req");
            let (status, headers, body) = send(app.clone(), req).await;
            assert_eq!(status, StatusCode::OK);
            assert!(
                headers[header::CONTENT_TYPE]
                    .to_str()
                    .unwrap()
                    .starts_with("text/xml")
            );
            assert!(body.contains(needle), "{body}");
        }
        let outs = |body: &str| common::dlna::outputs(body);
        let (status, _, body) = send(
            app.clone(),
            soap("ConnectionManager", "GetProtocolInfo", &[]),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            outs(&body)
                .iter()
                .any(|(n, v)| n == "Source" && v.contains("http-get:*:video/mp4:*"))
        );
        let (_, _, body) = send(
            app.clone(),
            soap("ConnectionManager", "GetCurrentConnectionIDs", &[]),
        )
        .await;
        assert!(outs(&body).contains(&("ConnectionIDs".into(), "0".into())));
        let info = soap(
            "ConnectionManager",
            "GetCurrentConnectionInfo",
            &[("ConnectionID", "0")],
        );
        let (status, _, body) = send(app.clone(), info).await;
        assert_eq!(status, StatusCode::OK);
        assert!(outs(&body).contains(&("Status".into(), "OK".into())));
        let bad = soap(
            "ConnectionManager",
            "GetCurrentConnectionInfo",
            &[("ConnectionID", "7")],
        );
        assert_eq!(fault_code(&send(app.clone(), bad).await.2), 402);
        for (action, out) in [
            ("GetSearchCapabilities", "SearchCaps"),
            ("GetSortCapabilities", "SortCaps"),
            ("GetSystemUpdateID", "Id"),
        ] {
            let (status, _, body) = send(app.clone(), soap("ContentDirectory", action, &[])).await;
            assert_eq!(status, StatusCode::OK, "{action}");
            assert!(
                outs(&body).iter().any(|(n, _)| n == out),
                "{action}: {body}"
            );
        }
        let subscribe = Request::builder()
            .method("SUBSCRIBE")
            .uri("/evt/ContentDirectory")
            .body(Body::empty())
            .expect("req");
        let (status, headers, _) = send(app.clone(), subscribe).await;
        assert_eq!(status, StatusCode::OK);
        assert!(headers["SID"].to_str().unwrap().starts_with("uuid:"));
        let garbage = Request::builder()
            .method(Method::POST)
            .uri("/ctl/ContentDirectory")
            .body(Body::from("not soap"))
            .expect("req");
        assert_eq!(fault_code(&send(app.clone(), garbage).await.2), 401);
        let req = Request::builder()
            .uri("/anything")
            .body(Body::empty())
            .expect("req");
        assert_eq!(send(app.clone(), req).await.0, StatusCode::NOT_FOUND);
        // Peers outside the LAN are refused like on SSDP; LAN peers served.
        for (peer, expected) in [
            ("8.8.8.8:5000", StatusCode::FORBIDDEN),
            ("[2001:db8::1]:5000", StatusCode::FORBIDDEN),
            ("192.168.1.20:5000", StatusCode::OK),
            ("[fd00::20]:5000", StatusCode::OK),
        ] {
            let mut req = Request::builder()
                .uri("/description.xml")
                .body(Body::empty())
                .expect("req");
            let peer: std::net::SocketAddr = peer.parse().expect("peer");
            req.extensions_mut()
                .insert(axum::extract::ConnectInfo(peer));
            assert_eq!(send(app.clone(), req).await.0, expected, "{peer}");
        }
    });
}
