//! `meta.custom["face_embeddings"]`: the per-file contact array the UI
//! reads (one entry per `face_index`, the contact id or `null`), rebuilt
//! from the `face` rows after every assignment change.

use sea_orm::{ConnectionTrait, DbBackend, DbErr, FromQueryResult, Statement};
use uuid::Uuid;

/// Rebuild `hash`'s contact array. With `create`, a missing `meta` row is
/// created — only under the hash lock (`storage::lock_referenced`), like
/// every other per-content write; otherwise a hash without one is left
/// alone. `true` when a row was written.
pub async fn sync_face_meta<C: ConnectionTrait>(
    db: &C,
    hash: &[u8],
    create: bool,
) -> Result<bool, DbErr> {
    #[derive(FromQueryResult)]
    struct Row {
        face_index: i16,
        contact_id: Option<Uuid>,
    }
    let faces = Row::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT face_index, contact_id FROM face WHERE hash = $1 ORDER BY face_index",
        [hash.to_vec().into()],
    ))
    .all(db)
    .await?;
    let len = faces
        .iter()
        .map(|f| f.face_index.max(0) as usize + 1)
        .max()
        .unwrap_or(0);
    let mut contacts = vec![serde_json::Value::Null; len];
    for f in &faces {
        if let Some(slot) = contacts.get_mut(f.face_index.max(0) as usize) {
            *slot = f
                .contact_id
                .map_or(serde_json::Value::Null, |c| c.to_string().into());
        }
    }
    let patch = serde_json::json!({ "face_embeddings": contacts });
    // `custom` must be an object; a corrupt non-object is replaced.
    let merge = "CASE WHEN jsonb_typeof(meta.custom) = 'object' \
                 THEN meta.custom ELSE '{}'::jsonb END || $2";
    let sql = if create {
        format!(
            "INSERT INTO meta (hash, tags, keywords, custom) VALUES ($1, '{{}}', '{{}}', $2) \
             ON CONFLICT (hash) DO UPDATE SET custom = {merge}"
        )
    } else {
        format!("UPDATE meta SET custom = {merge} WHERE hash = $1")
    };
    let res = db
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            [hash.to_vec().into(), patch.into()],
        ))
        .await?;
    Ok(res.rows_affected() > 0)
}
