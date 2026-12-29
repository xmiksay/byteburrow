use sea_orm::entity::prelude::*;

/// A detected face and the user's decision about it (#120, ADR 0020) —
/// model-independent; its embeddings live in `face_embedding` (raw SQL
/// only: SeaORM has no `halfvec` type, see `crate::face`).
///
/// - `confirmed`: an exemplar of `contact_id` — the matching pool.
/// - `pinned`: a human decision the matcher never overrides (a manual
///   label, or "not a known person" with no contact).
/// - neither: a machine suggestion (`contact_id` set) or an unknown face
///   (`contact_id` null), which clustering groups by `cluster_id`.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "face")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub hash: Vec<u8>,
    /// 0-based index in the image's detection list.
    pub face_index: i16,
    /// The box, normalised to the EXIF-oriented image (0..1).
    pub bbox_x: f32,
    pub bbox_y: f32,
    pub bbox_w: f32,
    pub bbox_h: f32,
    /// Five landmarks as `x0, y0, … x4, y4`, normalised like the box.
    pub landmarks: Vec<f32>,
    pub score: f32,
    pub detector_id: String,
    pub detector_version: String,
    pub contact_id: Option<Uuid>,
    pub confirmed: bool,
    pub pinned: bool,
    /// The unknown-face cluster: an opaque id derived from the cluster's
    /// oldest face (`face::cluster::cluster_key`), set by `face_cluster`.
    pub cluster_id: Option<Uuid>,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

super::uuid_pk_behavior!();
