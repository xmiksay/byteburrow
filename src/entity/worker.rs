use sea_orm::entity::prelude::*;

/// A processing worker's credential (ADR 0010 decision 7, #118). Only the
/// keyed hash of its token is stored. Not `Serialize` and no derived
/// `Debug`: the hash never reaches a response or a log.
#[derive(Clone, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "worker")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    #[sea_orm(unique)]
    pub name: String,
    #[sea_orm(unique)]
    pub token_hash: String,
    pub created_at: DateTimeUtc,
    /// Refreshed while the worker is connected and when it disconnects:
    /// core's runner leaves `metadata` to workers seen within
    /// `BYTEBURROW__WORKER_GRACE_SECS`.
    pub last_seen_at: Option<DateTimeUtc>,
    /// The admin who created it (`None` from the CLI).
    pub created_by: Option<Uuid>,
    /// The worker kinds it announced in its last hello (those core hands
    /// to workers); the runner defers only these to it.
    pub ops: Vec<String>,
    /// The content types (patterns) its `thumbnails` op announced in its
    /// last hello (#124); their union over the workers seen within
    /// `ANNOUNCEMENT_DAYS` is what core queues `thumbnails` for
    /// (`job::thumbnail_types`).
    pub thumbnail_types: Vec<String>,
}

impl std::fmt::Debug for Model {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("worker::Model")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("token_hash", &"[REDACTED]")
            .field("created_at", &self.created_at)
            .field("last_seen_at", &self.last_seen_at)
            .field("created_by", &self.created_by)
            .field("ops", &self.ops)
            .field("thumbnail_types", &self.thumbnail_types)
            .finish()
    }
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

super::uuid_pk_behavior!();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_token_hash() {
        let m = Model {
            id: Uuid::from_u128(1),
            name: "gpu-box".into(),
            token_hash: "deadbeefsecret".into(),
            created_at: chrono::Utc::now(),
            last_seen_at: None,
            created_by: None,
            ops: vec![],
            thumbnail_types: vec![],
        };
        let out = format!("{m:?}");
        assert!(!out.contains("deadbeefsecret"));
        assert!(out.contains("gpu-box"));
    }
}
