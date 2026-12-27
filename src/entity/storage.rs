use sea_orm::entity::prelude::*;
use secrecy::SecretString;

use crate::crypto::Keys;

/// Not `Serialize` and no derived `Debug`: `remote_password` is a secret
/// (encrypted at rest, ADR 0009). Responses go through `StorageResponse`.
#[derive(Clone, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "storage")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = true)]
    pub id: i32,
    pub name: String,
    pub description: Option<String>,
    pub path: String,
    pub default_user: i32,
    pub default_group: i32,
    pub ignore_patterns: String,
    /// Backend discriminator: `"local"` (filesystem) or `"nextcloud"`.
    /// Defaults to `"local"` (DB default) — see migration 000024.
    pub backend: String,
    /// Nextcloud server base URL (remote storages only).
    pub remote_url: Option<String>,
    /// Nextcloud login name (remote storages only).
    pub remote_username: Option<String>,
    /// Nextcloud app password (remote storages only), encrypted at rest as
    /// `v1:` + base64(nonce || ciphertext) — read it via
    /// [`Model::decrypt_remote_password`], write it via [`encrypt_remote_password`].
    /// Never part of an API response.
    pub remote_password: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::user::Entity",
        from = "Column::DefaultUser",
        to = "super::user::Column::Id"
    )]
    DefaultUser,
    #[sea_orm(
        belongs_to = "super::group::Entity",
        from = "Column::DefaultGroup",
        to = "super::group::Column::Id"
    )]
    DefaultGroup,
    #[sea_orm(has_many = "super::entry::Entity")]
    Path,
}

impl Related<super::entry::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Path.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}

impl Model {
    /// Decrypt the stored app password. `Ok(None)` when none is stored.
    pub fn decrypt_remote_password(&self, keys: &Keys) -> anyhow::Result<Option<SecretString>> {
        self.remote_password
            .as_deref()
            .map(|stored| keys.decrypt(stored))
            .transpose()
    }
}

/// Encrypt an app password for the `remote_password` column.
pub fn encrypt_remote_password(keys: &Keys, password: &SecretString) -> anyhow::Result<String> {
    keys.encrypt(password)
}

impl std::fmt::Debug for Model {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Model")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("description", &self.description)
            .field("path", &self.path)
            .field("default_user", &self.default_user)
            .field("default_group", &self.default_group)
            .field("ignore_patterns", &self.ignore_patterns)
            .field("backend", &self.backend)
            .field("remote_url", &self.remote_url)
            .field("remote_username", &self.remote_username)
            .field(
                "remote_password",
                &self.remote_password.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use secrecy::ExposeSecret;

    fn model(remote_password: Option<String>) -> Model {
        Model {
            id: 1,
            name: "nc".into(),
            description: None,
            path: "https://cloud.example.org/remote.php/dav/files/u".into(),
            default_user: 1,
            default_group: 1,
            ignore_patterns: String::new(),
            backend: "nextcloud".into(),
            remote_url: Some("https://cloud.example.org".into()),
            remote_username: Some("u".into()),
            remote_password,
        }
    }

    #[test]
    fn remote_password_roundtrips_through_encryption() {
        let keys = Keys::from_master(&[9; 32]);
        let stored = encrypt_remote_password(&keys, &SecretString::from("app-pw")).unwrap();
        assert!(!stored.contains("app-pw"));
        let m = model(Some(stored));
        let pw = m.decrypt_remote_password(&keys).unwrap().unwrap();
        assert_eq!(pw.expose_secret(), "app-pw");
        assert!(
            model(None)
                .decrypt_remote_password(&keys)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn plaintext_column_value_is_rejected() {
        let keys = Keys::from_master(&[9; 32]);
        assert!(
            model(Some("app-pw".into()))
                .decrypt_remote_password(&keys)
                .is_err()
        );
    }

    #[test]
    fn debug_redacts_remote_password() {
        let debug = format!("{:?}", model(Some("v1:cipher-secret".into())));
        assert!(!debug.contains("cipher-secret"), "{debug}");
        assert!(debug.contains("[REDACTED]"));
    }
}
