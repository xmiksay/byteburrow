//! The S3 backend of a storage (ADR 0021). The `entry` rows are the tree —
//! stat, listings and existence read them — and the bucket holds only the
//! files' bytes (`<prefix>/<path>`). A directory is a row, never an object:
//! in the bucket a folder exists only through its files' keys, and a
//! `<prefix>/<dir>/` marker someone else wrote is ignored.
//! The `Storage` methods dispatch here when the storage's backend is S3.

mod aside;
mod client;
mod moves;
mod read;
mod recover;
mod settings;
mod upload;
mod write;

pub use client::CheckError;
pub use client::forget_client;
pub(crate) use client::{Client, client_for};
pub(crate) use read::lexical;
pub use recover::spawn_recover;
pub use settings::{DEFAULT_REGION, S3Settings, secret_aad};
pub(crate) use upload::{MAX_OBJECT, Staged, delete_all, stage};

use sea_orm::DatabaseConnection;
use std::io;
use std::sync::Arc;

use super::Storage;

/// What an S3 storage carries besides its row: the (cached) client and the
/// database the tree is read from.
#[derive(Clone)]
pub(crate) struct Handle {
    client: Result<Arc<Client>, String>,
    db: Option<DatabaseConnection>,
}

impl std::fmt::Debug for Handle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3")
            .field("client", &self.client.as_ref().map(|_| "…"))
            .finish_non_exhaustive()
    }
}

impl Handle {
    pub(crate) fn new(
        model: &crate::entity::storage::Model,
        db: Option<DatabaseConnection>,
    ) -> Self {
        Self {
            client: client_for(model).map_err(|e| e.to_string()),
            db,
        }
    }
}

/// Check that `settings` reach an existing bucket with working credentials
/// (one `ListObjectsV2`, `max-keys=1`, under the prefix).
pub async fn check_connection(settings: &S3Settings) -> Result<(), CheckError> {
    let client = Client::new(settings).map_err(|e| {
        tracing::warn!(error = %e, "S3 check: building the client failed");
        CheckError::Unreachable
    })?;
    client.check().await
}

impl Storage {
    /// The S3 client; an error when the storage's settings cannot be read
    /// (e.g. the secret does not decrypt under this `SECRET_KEY`).
    pub(crate) fn s3_client(&self) -> io::Result<&Client> {
        match self.s3.as_ref().map(|h| &h.client) {
            Some(Ok(client)) => Ok(client),
            Some(Err(e)) => Err(io::Error::other(format!("S3 storage unusable: {e}"))),
            None => Err(io::Error::other("not an S3 storage")),
        }
    }

    /// The database an S3 storage reads its tree from (set by
    /// [`Storage::open`]).
    pub(crate) fn s3_db(&self) -> io::Result<&DatabaseConnection> {
        self.s3.as_ref().and_then(|h| h.db.as_ref()).ok_or_else(|| {
            io::Error::other("S3 storage opened without a database (use Storage::open)")
        })
    }
}
