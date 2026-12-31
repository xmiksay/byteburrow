//! A storage full of photos with faces, for the share-scoped content suites
//! (#109): `share_content_scope_integration.rs` and
//! `share_content_write_integration.rs`.
//!
//! Layout (content key in brackets; each content has a photo row, a meta row,
//! one face labeled with [`Content::contact`] and one unknown face in
//! [`Content::cluster`]):
//!
//! ```text
//! docs/a.jpg [a]          photos/b.jpg [b]       photos/sub/c.jpg [c]
//! docs/dup.jpg [dup]      private/dup.jpg [dup]  private/secret.jpg [secret]
//! docs/link.jpg -> ../private/secret.jpg (row carries [secret])
//! p%_/d.jpg [d]           pXY/e.jpg [e]          (LIKE wildcards in a root)
//! ```

use super::*;
use byteburrow::entity::{contact, group_user, meta, photo};
use std::collections::{BTreeSet, HashMap};
use uuid::Uuid;

/// Content key per file path.
pub const FILES: [(&str, &str); 9] = [
    ("docs/a.jpg", "a"),
    ("docs/dup.jpg", "dup"),
    ("docs/link.jpg", "secret"),
    ("photos/b.jpg", "b"),
    ("photos/sub/c.jpg", "c"),
    ("private/dup.jpg", "dup"),
    ("private/secret.jpg", "secret"),
    ("p%_/d.jpg", "d"),
    ("pXY/e.jpg", "e"),
];

pub const ALL: [&str; 7] = ["a", "b", "c", "d", "dup", "e", "secret"];

pub struct Content {
    pub db: DatabaseConnection,
    pub stor: storage::Model,
    pub root: std::path::PathBuf,
    pub owner: user::Model,
    pub contact: contact::Model,
    /// Content key → hash.
    pub hashes: HashMap<&'static str, Vec<u8>>,
    /// Content key → face id.
    pub faces: HashMap<&'static str, Uuid>,
    /// The one unknown-face cluster every content's second face is in.
    pub cluster: Uuid,
    /// Content key → that second (clustered) face.
    pub clustered: HashMap<&'static str, Uuid>,
}

pub async fn content() -> Content {
    let db = test_db().await.clone();
    let owner = make_user(&db, "cs_owner", "pw").await;
    let (stor, root) = make_storage(&db, &owner).await;
    let contact = contact::ActiveModel {
        name: Set(format!("Contact {}", uniq())),
        ..Default::default()
    }
    .insert(&db)
    .await
    .expect("contact");

    let hashes: HashMap<&'static str, Vec<u8>> = ALL
        .iter()
        .map(|k| (*k, uuid::Uuid::new_v4().as_bytes().to_vec()))
        .collect();
    for dir in ["docs", "photos", "photos/sub", "private", "p%_", "pXY"] {
        std::fs::create_dir_all(root.join(dir)).expect("mkdir");
        dir_entry(&db, &stor, dir).await;
    }
    for (path, key) in FILES {
        if path == "docs/link.jpg" {
            std::os::unix::fs::symlink("../private/secret.jpg", root.join(path)).expect("symlink");
        } else {
            std::fs::write(root.join(path), key).expect("write");
        }
        file_entry(&db, &stor, path, hashes[key].clone()).await;
    }
    let mut faces = HashMap::new();
    let mut clustered = HashMap::new();
    let cluster = Uuid::now_v7();
    for (key, hash) in &hashes {
        photo::ActiveModel {
            hash: Set(hash.clone()),
            latitude: Set(Some(50.0)),
            longitude: Set(Some(14.0)),
            date: Set(None),
            place: Set(Some("Prague".into())),
        }
        .insert(&db)
        .await
        .expect("photo");
        meta::ActiveModel {
            hash: Set(hash.clone()),
            tags: Set(vec![]),
            keywords: Set(vec![]),
            custom: Set(serde_json::json!({ "face_embeddings": [contact.id] })),
        }
        .insert(&db)
        .await
        .expect("meta");
        let labeled = super::face::State {
            contact_id: Some(contact.id),
            ..Default::default()
        };
        let face = super::face::insert(&db, hash, 0, labeled).await;
        let unknown = super::face::State {
            cluster_id: Some(cluster),
            ..Default::default()
        };
        clustered.insert(*key, super::face::insert(&db, hash, 1, unknown).await.id);
        faces.insert(*key, face.id);
    }
    Content {
        db,
        stor,
        root,
        owner,
        contact,
        hashes,
        faces,
        cluster,
        clustered,
    }
}

async fn file_entry(db: &DatabaseConnection, stor: &storage::Model, path: &str, hash: Vec<u8>) {
    let now = Utc::now();
    entry::ActiveModel {
        storage_id: Set(stor.id),
        user_id: Set(stor.default_user),
        group_id: Set(stor.default_group),
        parent_id: Set(None),
        path: Set(path.to_string()),
        hash: Set(Some(hash)),
        entry_type: Set(EntryType::File),
        notify: Set(false),
        size: Set(1),
        modified_at: Set(now),
        created_at: Set(now),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("file entry");
}

pub async fn add_to_group(db: &DatabaseConnection, user: &user::Model, group_id: Uuid) {
    group_user::ActiveModel {
        user_id: Set(user.id),
        group_id: Set(group_id),
        admin: Set(false),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("group member");
}

impl Content {
    /// Share the entry at `path` with `users` / `groups`.
    pub async fn share(
        &self,
        path: &str,
        users: &[Uuid],
        groups: &[Uuid],
        can_write: bool,
        expires_at: Option<chrono::DateTime<chrono::Utc>>,
    ) {
        let recipients = (users.to_vec(), groups.to_vec());
        self.insert_share(path, recipients, can_write, expires_at, None)
            .await;
    }

    /// A read-only public link on the entry at `path`; returns its token.
    pub async fn token_share(&self, path: &str) -> String {
        let token = format!("tok{}", uniq()).replace('_', "");
        let recipients = (vec![], vec![]);
        self.insert_share(path, recipients, false, None, Some(token.clone()))
            .await;
        token
    }

    async fn insert_share(
        &self,
        path: &str,
        (users, groups): (Vec<Uuid>, Vec<Uuid>),
        can_write: bool,
        expires_at: Option<chrono::DateTime<chrono::Utc>>,
        token: Option<String>,
    ) {
        let e = entry::Entity::find()
            .filter(entry::Column::StorageId.eq(self.stor.id))
            .filter(entry::Column::Path.eq(path))
            .one(&self.db)
            .await
            .expect("find entry")
            .expect("entry exists");
        shared::ActiveModel {
            path_id: Set(e.id),
            owner_id: Set(self.owner.id),
            token: Set(token),
            can_write: Set(can_write),
            user_ids: Set(users),
            group_ids: Set(groups),
            expires_at: Set(expires_at),
            created_at: Set(Utc::now()),
            ..Default::default()
        }
        .insert(&self.db)
        .await
        .expect("share");
    }

    pub async fn call(
        &self,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<serde_json::Value>,
    ) -> (StatusCode, String) {
        let mut req = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let body = match body {
            Some(v) => {
                req = req.header("content-type", "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let (s, _, text) = send(full_app(&self.db), req.body(body).expect("req")).await;
        (s, text)
    }

    pub async fn get(&self, auth: &str, uri: &str) -> (StatusCode, String) {
        self.call("GET", uri, &[("authorization", auth)], None)
            .await
    }

    fn key_of(&self, hex_hash: &str) -> Option<&'static str> {
        self.hashes
            .iter()
            .find(|(_, h)| hex::encode(h) == hex_hash)
            .map(|(k, _)| *k)
    }

    /// Fixture contents among the caller's undated photos, with the path
    /// each one is shown at.
    pub async fn photos(&self, auth: &str) -> HashMap<&'static str, String> {
        self.photo_rows(auth)
            .await
            .into_iter()
            .map(|(key, (path, _))| (key, path))
            .collect()
    }

    /// [`Self::photos`] with each photo's `can_write`.
    pub async fn photo_rows(&self, auth: &str) -> HashMap<&'static str, (String, bool)> {
        let (s, body) = self.get(auth, "/api/photo").await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).expect("json");
        v.as_array()
            .expect("array")
            .iter()
            .filter_map(|p| {
                let key = self.key_of(p["hash"].as_str()?)?;
                let path = p["path"].as_str().unwrap_or_default().to_string();
                Some((key, (path, p["can_write"].as_bool().expect("can_write"))))
            })
            .collect()
    }

    /// Fixture contents whose face the caller lists (every page).
    pub async fn face_keys(&self, auth: &str) -> BTreeSet<&'static str> {
        let mut keys = BTreeSet::new();
        for page in 1.. {
            let uri = format!("/api/face/refs?per_page=200&page={page}");
            let (s, body) = self.get(auth, &uri).await;
            assert_eq!(s, StatusCode::OK, "{body}");
            let v: serde_json::Value = serde_json::from_str(&body).expect("json");
            let items = v["items"].as_array().expect("items");
            keys.extend(
                items
                    .iter()
                    .filter_map(|r| self.key_of(r["hash"].as_str()?)),
            );
            if items.is_empty() || page >= v["total_pages"].as_u64().expect("pages") {
                break;
            }
        }
        keys
    }

    /// Fixture contents whose face [`Self::cluster`] samples for the caller
    /// (`None`: the cluster is not listed).
    pub async fn cluster_keys(&self, auth: &str) -> Option<BTreeSet<&'static str>> {
        let (s, body) = self
            .get(auth, "/api/face/clusters?per_page=200&sample=12")
            .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).expect("json");
        let cluster = v["items"]
            .as_array()
            .expect("items")
            .iter()
            .find(|c| c["id"].as_str() == Some(self.cluster.to_string().as_str()))?;
        let faces = cluster["faces"].as_array().expect("faces");
        Some(
            faces
                .iter()
                .filter_map(|f| self.key_of(f["hash"].as_str()?))
                .collect(),
        )
    }

    /// Status of the meta of content `key`.
    pub async fn meta_status(&self, auth: &str, key: &str) -> StatusCode {
        let uri = format!("/api/storage/meta/{}", hex::encode(&self.hashes[key]));
        self.get(auth, &uri).await.0
    }

    pub fn cleanup(&self) {
        std::fs::remove_dir_all(&self.root).ok();
    }
}

/// Keys as a set, for comparisons.
pub fn keys(k: &[&'static str]) -> BTreeSet<&'static str> {
    k.iter().copied().collect()
}
