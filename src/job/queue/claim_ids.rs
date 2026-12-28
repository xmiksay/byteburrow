//! [`super::claim`] restricted to given task ids — for tests and one-off
//! tooling ([`crate::job::run_until_idle`]) that share the queue with other
//! callers and must never claim (or fail) a task someone else watches. Kept
//! apart so the runner's hot-path `claim` SQL carries no id filter.

use sea_orm::{ConnectionTrait, DbBackend, DbErr, FromQueryResult, Statement, Value};

use super::{LEASE_SECS, MAX_ATTEMPTS};
use crate::entity::task;

/// Claim up to `max` due tasks of `kinds` among `ids`, with the same rules
/// as [`super::claim`].
pub async fn claim_ids<C: ConnectionTrait>(
    db: &C,
    kinds: &[&str],
    ids: &[i64],
    max: u64,
) -> Result<Vec<task::Model>, DbErr> {
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "UPDATE task SET status = 'failed', lease_until = NULL, \
         last_error = coalesce(last_error, 'lease expired') \
         WHERE status = 'leased' AND lease_until < now() AND attempts >= $1 \
           AND id = ANY($2)",
        [MAX_ATTEMPTS.into(), Value::from(ids.to_vec())],
    ))
    .await?;

    let kinds: Vec<String> = kinds.iter().map(|k| k.to_string()).collect();
    task::Model::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "UPDATE task t SET status = 'leased', attempts = t.attempts + 1, \
             lease_until = now() + make_interval(secs => $3::double precision) \
         FROM (SELECT id FROM task \
               WHERE kind = ANY($1) AND id = ANY($4) \
                 AND ((status = 'pending' AND next_attempt_at <= now()) \
                      OR (status = 'leased' AND lease_until < now())) \
               ORDER BY next_attempt_at, id \
               LIMIT $2 \
               FOR UPDATE SKIP LOCKED) due \
         WHERE t.id = due.id \
         RETURNING t.*",
        [
            Value::from(kinds),
            (max as i64).into(),
            LEASE_SECS.into(),
            Value::from(ids.to_vec()),
        ],
    ))
    .all(db)
    .await
}
