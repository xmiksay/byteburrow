//! FTP drops over a real FTP client (#96, ADR 0018 decision 2): uploads go
//! through the single write path, and a drop can only add files to its
//! folder — no download, no foreign delete/rename, no overwrite, nothing
//! outside the folder.

use crate::common::ftp::{code, login, make_drop, put, retr, start};
use crate::common::{make_storage, make_user, runtime, test_db};
use byteburrow::entity::{entry, task};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use sha2::{Digest, Sha256};
use tokio::io::AsyncRead;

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
        assert_eq!(ftp.size("scan1.pdf").await.expect("SIZE"), pdf.len());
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

        assert_eq!(code(retr(&mut ftp, "old.pdf").await), 550, "RETR");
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
        assert_eq!(code(ftp.rmdir("sub").await), 550, "RMD");
        assert!(root.join("in/old.pdf").is_file() && root.join("in/sub").is_dir());

        put(&mut ftp, "new.pdf", b"fresh").await.expect("STOR");
        assert_eq!(code(retr(&mut ftp, "new.pdf").await), 550, "RETR own");
        ftp.rename("new.pdf", "renamed.pdf")
            .await
            .expect("rename own upload");
        assert!(root.join("in/renamed.pdf").is_file() && !root.join("in/new.pdf").exists());
        put(&mut ftp, "gone.pdf", b"oops").await.expect("STOR");
        ftp.rm("gone.pdf").await.expect("DELE own upload");
        assert!(!root.join("in/gone.pdf").exists());

        // Another session of the same drop did not upload it.
        let mut other = login(addr, &user, &pass).await.expect("login");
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
        assert_eq!(code(ftp.size("../secret.txt").await), 550);
        assert_eq!(code(ftp.size("/../secret.txt").await), 550);
        assert_eq!(code(ftp.list(Some("..")).await), 550);
        assert_eq!(code(put(&mut ftp, "../escape.txt", b"x").await), 550);
        assert_eq!(code(put(&mut ftp, "/../escape.txt", b"x").await), 550);
        assert!(!root.join("escape.txt").exists());
        // Symlinks are neither followed nor listed.
        assert_eq!(code(ftp.cwd("up").await), 550);
        assert_eq!(code(ftp.size("s.txt").await), 550);
        assert_eq!(code(put(&mut ftp, "up/escape.txt", b"x").await), 550);
        assert!(!root.join("escape.txt").exists());
        assert!(ftp.nlst(None).await.expect("NLST").is_empty());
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
