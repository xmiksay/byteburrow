use sea_orm::entity::prelude::*;

/// One unit of durable processing work (ADR 0010 decisions 2 and 9). Dedup
/// key is `(hash, kind, params_key)`; the row doubles as the completion
/// record (`status = 'done'`), so re-enqueueing processed content is free.
/// Tasks that are not about one piece of content (re-hashing an entry, a face
/// re-match) use an empty `hash`. Written only through `crate::job::queue`.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "task")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub hash: Vec<u8>,
    pub kind: String,
    pub params: Json,
    pub params_key: String,
    /// `pending` | `leased` | `done` | `failed`.
    pub status: String,
    pub lease_until: Option<DateTimeUtc>,
    pub attempts: i32,
    pub next_attempt_at: DateTimeUtc,
    pub last_error: Option<String>,
    pub created_at: DateTimeUtc,
    /// The worker holding the lease (`None` while core's runner holds it
    /// or nobody does); the worker's data requests are authorized by it.
    pub worker_id: Option<Uuid>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

super::uuid_pk_behavior!();
