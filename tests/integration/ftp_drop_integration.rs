//! FTP drops over a real FTP client (#96, ADR 0018 decision 2; our own
//! server since #142): uploads go through the single write path, and a drop
//! can only add files to its folder — no download, no foreign
//! delete/rename, no overwrite, nothing outside the folder.

use crate::common::ftp::{
    MAX_FAILURES, code, login, login_eventually, make_drop, put, retr, start, start_with,
};
use crate::common::{make_storage, make_user, runtime, test_db};
use byteburrow::entity::{entry, task};
use byteburrow::storage::Storage;
use byteburrow::web::rate_limit::RateLimiter;
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWriteExt};

/// Wait (up to 5 s: the temp guard removes on the blocking pool) until `dir`
/// holds no in-flight temp file; whether it got there.
async fn no_temp_left(dir: &Path) -> bool {
    let has_temp = || {
        std::fs::read_dir(dir).expect("read dir").any(|e| {
            e.expect("dir entry")
                .file_name()
                .to_string_lossy()
                .starts_with(byteburrow::storage::TMP_PREFIX)
        })
    };
    for _ in 0..100 {
        if !has_temp() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[test]
fn uploads_are_stored_hashed_queued_and_listed_inside_the_folder_only() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ftp_up", "account-pass").await;
        let (stor, root) = make_storage(db, &owner).await;
        std::fs::create_dir_all(root.join("scans")).expect("mkdir");
        std::fs::write(root.join("outside.txt"), b"not for the drop").expect("write");
        let (user, pass) = make_drop(db, &owner, &stor, "scans").await;
        let addr = start(db).await;

        let mut ftp = login(addr, &user, &pass).await.expect("drop logs in");
        let pdf = b"%PDF-1.4\n% scanned page\n%%EOF\n";
        assert_eq!(
            put(&mut ftp, "scan1.pdf", pdf).await.expect("STOR"),
            pdf.len() as u64
        );
        ftp.mkdir("batch").await.expect("MKD");
        put(&mut ftp, "batch/p1.pdf", b"%PDF-1.4 one")
            .await
            .expect("STOR p1");
        ftp.cwd("batch").await.expect("CWD");
        put(&mut ftp, "p2.pdf", b"%PDF-1.4 two")
            .await
            .expect("STOR p2");
        ftp.cwd("/").await.expect("CWD /");
        assert_eq!(
            code(ftp.mkdir("batch").await),
            550,
            "MKD of an existing dir"
        );

        assert_eq!(
            std::fs::read(root.join("scans/scan1.pdf")).expect("on disk"),
            pdf
        );
        assert!(root.join("scans/batch/p1.pdf").is_file());
        assert!(root.join("scans/batch/p2.pdf").is_file());
        let row = entry::Entity::find()
            .filter(entry::Column::StorageId.eq(stor.id))
            .filter(entry::Column::Path.eq("scans/scan1.pdf"))
            .one(db)
            .await
            .expect("query entry")
            .expect("the write path recorded the upload");
        let hash = Sha256::digest(pdf).to_vec();
        assert_eq!(row.hash.as_deref(), Some(hash.as_slice()));
        assert_eq!(row.content_type.as_deref(), Some("application/pdf"));
        let queued = task::Entity::find()
            .filter(task::Column::Hash.eq(hash))
            .all(db)
            .await
            .expect("query tasks");
        assert!(!queued.is_empty(), "the upload's processing is queued");

        let mut names = ftp.nlst(None).await.expect("NLST");
        names.sort();
        assert_eq!(names, ["batch", "scan1.pdf"]);
        let listing = ftp.list(None).await.expect("LIST").join("\n");
        assert!(listing.contains("scan1.pdf") && !listing.contains("outside.txt"));
        assert!(
            listing.contains(&format!(" {} ", pdf.len())),
            "LIST carries the size: {listing}"
        );
        assert_eq!(code(ftp.size("scan1.pdf").await), 502, "no SIZE");
        assert_eq!(ftp.pwd().await.expect("PWD"), "/");
        ftp.quit().await.expect("QUIT");
        let _ = std::fs::remove_dir_all(root);
    });
}

#[test]
fn an_existing_name_is_never_overwritten() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ftp_dup", "account-pass").await;
        let (stor, root) = make_storage(db, &owner).await;
        std::fs::create_dir_all(root.join("in")).expect("mkdir");
        std::fs::write(root.join("in/old.pdf"), b"precious").expect("write");
        let (user, pass) = make_drop(db, &owner, &stor, "in").await;
        let mut ftp = login(start(db).await, &user, &pass).await.expect("login");

        assert_eq!(code(put(&mut ftp, "old.pdf", b"clobber").await), 550);
        assert_eq!(
            std::fs::read(root.join("in/old.pdf")).expect("read"),
            b"precious"
        );
        put(&mut ftp, "a.pdf", b"first").await.expect("STOR a");
        assert_eq!(code(put(&mut ftp, "a.pdf", b"second").await), 550);
        assert_eq!(
            std::fs::read(root.join("in/a.pdf")).expect("read"),
            b"first"
        );
        put(&mut ftp, "b.pdf", b"bee").await.expect("STOR b");
        assert_eq!(
            code(ftp.rename("b.pdf", "a.pdf").await),
            550,
            "RNTO onto a name"
        );
        assert_eq!(
            std::fs::read(root.join("in/a.pdf")).expect("read"),
            b"first"
        );
        assert!(root.join("in/b.pdf").is_file());
        // No `APPE` at all: it never extends a file, nor stores a new one.
        assert_eq!(
            code(ftp.append_file("a.pdf", &mut &b"more"[..]).await),
            502,
            "APPE to an existing file"
        );
        assert_eq!(
            std::fs::read(root.join("in/a.pdf")).expect("read"),
            b"first"
        );
        assert_eq!(
            code(ftp.append_file("appe.pdf", &mut &b"new"[..]).await),
            502,
            "APPE of a new name"
        );
        assert!(!root.join("in/appe.pdf").exists());

        // Two sessions racing for one new name: exactly one wins.
        let mut other = login(start(db).await, &user, &pass).await.expect("login");
        let (first, second) = tokio::join!(
            put(&mut ftp, "race.pdf", b"one"),
            put(&mut other, "race.pdf", b"two")
        );
        let won = [&first, &second].iter().filter(|r| r.is_ok()).count();
        assert_eq!(won, 1, "one STOR wins: {first:?} / {second:?}");
        let lost = if first.is_ok() { second } else { first };
        assert_eq!(code(lost), 550);
        let rows = entry::Entity::find()
            .filter(entry::Column::StorageId.eq(stor.id))
            .filter(entry::Column::Path.eq("in/race.pdf"))
            .count(db)
            .await
            .expect("count rows");
        assert_eq!(rows, 1);
        assert!(no_temp_left(&root.join("in")).await);
        let _ = std::fs::remove_dir_all(root);
    });
}

#[test]
fn an_oversized_or_cut_upload_leaves_nothing_behind() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ftp_cut", "account-pass").await;
        let (stor, root) = make_storage(db, &owner).await;
        let (user, pass) = make_drop(db, &owner, &stor, "").await;
        let limiter: &'static RateLimiter = Box::leak(Box::new(RateLimiter::new(
            MAX_FAILURES,
            Duration::from_secs(60),
        )));
        let mut ftp = login(start_with(db, limiter, 16).await, &user, &pass)
            .await
            .expect("login");

        assert_eq!(code(put(&mut ftp, "big.pdf", &[b'x'; 1024]).await), 552);
        assert!(!root.join("big.pdf").exists());
        put(&mut ftp, "small.pdf", b"fits").await.expect("STOR");

        // A data connection reset mid-transfer (RST, not FIN) fails the
        // upload: no file, no row, no temp file.
        let mut transfer = ftp.put_with_stream("cut.pdf").await.expect("STOR");
        transfer.write_all(b"partial").await.expect("write");
        transfer.flush().await.expect("flush");
        tokio::time::sleep(Duration::from_millis(200)).await;
        transfer
            .get_ref()
            .get_ref()
            .set_zero_linger()
            .expect("linger");
        drop(transfer);
        drop(ftp);
        assert!(no_temp_left(&root).await);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!root.join("cut.pdf").exists());
        let rows = entry::Entity::find()
            .filter(entry::Column::StorageId.eq(stor.id))
            .filter(entry::Column::Path.is_in(["big.pdf", "cut.pdf"]))
            .count(db)
            .await
            .expect("count rows");
        assert_eq!(rows, 0);
        let _ = std::fs::remove_dir_all(root);
    });
}

#[test]
fn no_download_and_only_this_sessions_uploads_may_be_deleted_or_renamed() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ftp_own", "account-pass").await;
        let (stor, root) = make_storage(db, &owner).await;
        std::fs::create_dir_all(root.join("in/sub")).expect("mkdir");
        std::fs::write(root.join("in/old.pdf"), b"precious").expect("write");
        let (user, pass) = make_drop(db, &owner, &stor, "in").await;
        let addr = start(db).await;
        let mut ftp = login(addr, &user, &pass).await.expect("login");

        assert_eq!(code(retr(&mut ftp, "old.pdf").await), 502, "RETR");
        assert_eq!(
            code(ftp.rm("old.pdf").await),
            550,
            "DELE of a pre-existing file"
        );
        assert_eq!(
            code(ftp.rename("old.pdf", "x.pdf").await),
            550,
            "RNFR of it"
        );
        assert_eq!(code(ftp.rmdir("sub").await), 502, "RMD");
        assert!(root.join("in/old.pdf").is_file() && root.join("in/sub").is_dir());

        put(&mut ftp, "new.pdf", b"fresh").await.expect("STOR");
        assert_eq!(code(retr(&mut ftp, "new.pdf").await), 502, "RETR own");
        ftp.rename("new.pdf", "renamed.pdf")
            .await
            .expect("rename own upload");
        assert!(root.join("in/renamed.pdf").is_file() && !root.join("in/new.pdf").exists());
        put(&mut ftp, "gone.pdf", b"oops").await.expect("STOR");
        ftp.rm("gone.pdf").await.expect("DELE own upload");
        assert!(!root.join("in/gone.pdf").exists());

        // An upload replaced since — by the owner through the write path or
        // by a directory outside ByteBurrow — is no longer this session's.
        put(&mut ftp, "over.pdf", b"mine").await.expect("STOR");
        Storage::new(stor.clone())
            .put_bytes(db, "in/over.pdf", b"owner")
            .await
            .expect("owner replaces it");
        assert_eq!(code(ftp.rm("over.pdf").await), 550, "DELE replaced");
        assert_eq!(
            code(ftp.rename("over.pdf", "o.pdf").await),
            550,
            "RNFR replaced"
        );
        assert_eq!(
            std::fs::read(root.join("in/over.pdf")).expect("read"),
            b"owner"
        );
        put(&mut ftp, "swap.pdf", b"mine").await.expect("STOR");
        std::fs::remove_file(root.join("in/swap.pdf")).expect("rm");
        std::fs::create_dir_all(root.join("in/swap.pdf/keep")).expect("mkdir");
        assert_eq!(code(ftp.rm("swap.pdf").await), 550, "DELE of a dir");
        assert!(root.join("in/swap.pdf/keep").is_dir());

        // A later session of the same drop did not upload it.
        ftp.quit().await.expect("QUIT");
        let mut other = login_eventually(addr, &user, &pass).await;
        assert_eq!(code(other.rm("renamed.pdf").await), 550);
        assert!(root.join("in/renamed.pdf").is_file());
        let _ = std::fs::remove_dir_all(root);
    });
}

#[test]
fn nothing_outside_the_folder_is_reachable() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ftp_jail", "account-pass").await;
        let (stor, root) = make_storage(db, &owner).await;
        std::fs::create_dir_all(root.join("in")).expect("mkdir");
        std::fs::write(root.join("secret.txt"), b"secret").expect("write");
        std::os::unix::fs::symlink(&root, root.join("in/up")).expect("symlink dir");
        std::os::unix::fs::symlink(root.join("secret.txt"), root.join("in/s.txt"))
            .expect("symlink file");
        let (user, pass) = make_drop(db, &owner, &stor, "in").await;
        let mut ftp = login(start(db).await, &user, &pass).await.expect("login");

        assert_eq!(code(ftp.cwd("..").await), 550);
        assert_eq!(code(ftp.cwd("/../..").await), 550);
        assert_eq!(code(ftp.list(Some("../secret.txt")).await), 550);
        assert_eq!(code(ftp.list(Some("/../secret.txt")).await), 550);
        assert_eq!(code(ftp.list(Some("..")).await), 550);
        assert_eq!(code(put(&mut ftp, "../escape.txt", b"x").await), 550);
        assert_eq!(code(put(&mut ftp, "/../escape.txt", b"x").await), 550);
        assert!(!root.join("escape.txt").exists());
        assert_eq!(code(ftp.mkdir("../x").await), 550);
        assert_eq!(code(ftp.mkdir("/../x").await), 550);
        assert!(!root.join("x").exists());
        put(&mut ftp, "own.pdf", b"mine").await.expect("STOR own");
        assert_eq!(code(ftp.rename("own.pdf", "../x").await), 550);
        assert_eq!(code(ftp.rename("own.pdf", "/../x").await), 550);
        assert!(!root.join("x").exists() && root.join("in/own.pdf").is_file());
        // Symlinks are neither followed nor listed.
        assert_eq!(code(ftp.cwd("up").await), 550);
        assert_eq!(code(ftp.list(Some("s.txt")).await), 550);
        assert_eq!(code(ftp.nlst(Some("up")).await), 550);
        assert_eq!(code(put(&mut ftp, "up/escape.txt", b"x").await), 550);
        assert!(!root.join("escape.txt").exists());
        assert_eq!(ftp.nlst(None).await.expect("NLST"), ["own.pdf"]);
        // An absolute path is rooted at the folder.
        put(&mut ftp, "/abs.pdf", b"abs")
            .await
            .expect("STOR /abs.pdf");
        assert!(root.join("in/abs.pdf").is_file());
        let _ = std::fs::remove_dir_all(root);
    });
}

/// A reader yielding `left` pseudo-random bytes without holding them.
struct Generated {
    left: u64,
    state: u64,
}

impl Generated {
    fn next_byte(&mut self) -> u8 {
        self.state = self.state.wrapping_mul(6364136223846793005).wrapping_add(1);
        (self.state >> 56) as u8
    }
}

impl AsyncRead for Generated {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let n = buf
            .remaining()
            .min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let chunk: Vec<u8> = (0..n).map(|_| self.next_byte()).collect();
        buf.put_slice(&chunk);
        self.left -= n as u64;
        std::task::Poll::Ready(Ok(()))
    }
}

/// The upload is streamed through the write path (one chunk in memory at a
/// time: `ReaderStream` -> `Storage::put_new` -> `write_hashed`); here a
/// 32 MiB upload must arrive whole with the hash of the bytes sent.
#[test]
fn a_large_upload_is_streamed_and_hashed() {
    runtime().block_on(async {
        let db = test_db().await;
        let owner = make_user(db, "ftp_big", "account-pass").await;
        let (stor, root) = make_storage(db, &owner).await;
        let (user, pass) = make_drop(db, &owner, &stor, "").await;
        let mut ftp = login(start(db).await, &user, &pass).await.expect("login");

        const LEN: u64 = 32 << 20;
        let mut expected = Sha256::new();
        let mut twin = Generated {
            left: LEN,
            state: 7,
        };
        let mut left = LEN;
        while left > 0 {
            let n = left.min(1 << 16);
            let chunk: Vec<u8> = (0..n).map(|_| twin.next_byte()).collect();
            expected.update(&chunk);
            left -= n;
        }
        let mut body = Generated {
            left: LEN,
            state: 7,
        };
        assert_eq!(ftp.put_file("big.bin", &mut body).await.expect("STOR"), LEN);

        let row = entry::Entity::find()
            .filter(entry::Column::StorageId.eq(stor.id))
            .filter(entry::Column::Path.eq("big.bin"))
            .one(db)
            .await
            .expect("query entry")
            .expect("row");
        assert_eq!(row.size as u64, LEN);
        assert_eq!(row.hash.as_deref(), Some(expected.finalize().as_slice()));
        let _ = std::fs::remove_dir_all(root);
    });
}
