//! An in-process fake S3 server (`s3s` + `s3s-fs`, ADR 0021) for the S3
//! backend suites: one per test, on a free local port, rooted in a fresh
//! directory next to the test binary (never `/tmp`), with SigV4 checked
//! against one access key. `s3s-fs` keeps each object as a file under
//! `<root>/<bucket>/` and in-flight multipart uploads as `.upload_id-*`
//! files in `<root>`, which the tests inspect.

use byteburrow::entity::{storage, user};
use byteburrow::storage::s3::S3Settings;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder as ConnBuilder;
use s3s::auth::SimpleAuth;
use s3s::service::S3ServiceBuilder;
use sea_orm::{ActiveModelTrait, DatabaseConnection, Set};
use secrecy::SecretString;
use std::path::{Path, PathBuf};

use super::{make_group, uniq};

pub const ACCESS_KEY: &str = "GKtestaccesskey";
pub const SECRET_KEY: &str = "fake-s3-secret-access-key";

pub struct FakeS3 {
    pub endpoint: String,
    /// Unique per server: the shared test DB keeps every suite's storages,
    /// and two S3 storages may not overlap in one bucket name (whatever
    /// the endpoint).
    pub bucket: String,
    pub root: PathBuf,
    server: tokio::task::JoinHandle<()>,
}

/// Also deletes the server's storages (rows cascade) from the shared test
/// DB: left behind, every run would add S3 storages no server answers for,
/// and the lookups walking every storage would slow down run after run.
impl Drop for FakeS3 {
    fn drop(&mut self) {
        self.server.abort();
        let _ = std::fs::remove_dir_all(&self.root);
        // The bucket name is `[a-z0-9-]` only.
        let sql = format!("DELETE FROM storage WHERE s3_bucket = '{}'", self.bucket);
        if let Err(e) = super::scratch::execute_blocking(sql) {
            eprintln!("could not delete the storages of {}: {e}", self.bucket);
        }
    }
}

impl FakeS3 {
    /// Start a server with one bucket, [`FakeS3::bucket`].
    pub async fn start() -> Self {
        let id = uniq().replace('_', "-");
        let root = std::env::current_exe()
            .expect("test binary path")
            .with_file_name(format!("integration-s3-{id}"));
        let bucket = format!("photos-{id}");
        std::fs::create_dir_all(root.join(&bucket)).expect("bucket dir");
        let fs = s3s_fs::FileSystem::new(&root).expect("s3s-fs root");
        let mut builder = S3ServiceBuilder::new(fs);
        builder.set_auth(SimpleAuth::from_single(ACCESS_KEY, SECRET_KEY));
        let service = builder.build();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake S3");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    continue;
                };
                let service = service.clone();
                tokio::spawn(async move {
                    let _ = ConnBuilder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(socket), service)
                        .await;
                });
            }
        });
        Self {
            endpoint: format!("http://{addr}"),
            bucket,
            root,
            server,
        }
    }

    /// Settings for this server under `prefix`.
    pub fn settings(&self, prefix: &str) -> S3Settings {
        S3Settings {
            endpoint: self.endpoint.clone(),
            bucket: self.bucket.clone(),
            prefix: prefix.into(),
            region: "garage".into(),
            access_key_id: ACCESS_KEY.into(),
            secret_access_key: SecretString::from(SECRET_KEY),
        }
    }

    /// The same settings as an API request body.
    pub fn request_json(&self, prefix: &str) -> serde_json::Value {
        serde_json::json!({
            "endpoint": self.endpoint,
            "bucket": self.bucket,
            "prefix": prefix,
            "access_key_id": ACCESS_KEY,
            "secret_access_key": SECRET_KEY,
        })
    }

    /// An S3 storage on this server (prefix `prefix`) owned by `owner`,
    /// inserted directly — the API route is tested on its own.
    pub async fn make_storage(
        &self,
        db: &DatabaseConnection,
        owner: &user::Model,
        prefix: &str,
    ) -> storage::Model {
        let grp = make_group(db).await;
        let id = byteburrow::entity::new_id();
        let mut row = storage::ActiveModel {
            id: Set(id),
            name: Set(format!("s3_storage_{}", uniq())),
            description: Set(None),
            path: Set(String::new()),
            default_user: Set(owner.id),
            default_group: Set(grp.id),
            ignore_patterns: Set(String::new()),
            ..Default::default()
        };
        let keys = &byteburrow::config::Config::get().secret_key;
        byteburrow::web::storage::s3::apply(&mut row, id, &self.settings(prefix), keys)
            .expect("apply S3 settings");
        row.insert(db).await.expect("insert S3 storage")
    }

    /// The bucket's directory on disk.
    pub fn bucket_dir(&self) -> PathBuf {
        self.root.join(&self.bucket)
    }

    /// The object (file) at `key` of the bucket, if any.
    pub fn object(&self, key: &str) -> Option<Vec<u8>> {
        let path = self.bucket_dir().join(key);
        path.is_file()
            .then(|| std::fs::read(&path).expect("read object"))
    }

    /// Whether a directory (a marker object, for `s3s-fs`) exists at `key`.
    pub fn is_dir(&self, key: &str) -> bool {
        self.bucket_dir().join(key).is_dir()
    }

    /// Every object key of the bucket (files, sorted; `s3s-fs` keeps its
    /// own metadata elsewhere).
    pub fn keys(&self) -> Vec<String> {
        let mut out = Vec::new();
        walk(&self.bucket_dir(), &self.bucket_dir(), &mut out);
        out.sort();
        out
    }

    /// Part files of in-flight (not completed, not aborted) multipart
    /// uploads.
    pub fn pending_parts(&self) -> usize {
        self.root_files(".upload_id-")
    }

    /// Multipart uploads neither completed nor aborted.
    pub fn open_uploads(&self) -> usize {
        self.root_files(".upload-")
    }

    fn root_files(&self, prefix: &str) -> usize {
        std::fs::read_dir(&self.root)
            .expect("read root")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
            .count()
    }

    /// Wait (up to 5 s: an abort runs in the background) until no multipart
    /// upload is open; whether it got there.
    pub async fn no_open_uploads(&self) -> bool {
        for _ in 0..100 {
            if self.open_uploads() == 0 && self.pending_parts() == 0 {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        false
    }
}

fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) {
    for e in std::fs::read_dir(dir)
        .expect("read dir")
        .filter_map(Result::ok)
    {
        let path = e.path();
        if path.is_dir() {
            walk(base, &path, out);
        } else {
            let rel = path.strip_prefix(base).expect("under base");
            out.push(rel.to_string_lossy().into_owned());
        }
    }
}
