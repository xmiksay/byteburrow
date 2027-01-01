//! Worker tokens (ADR 0010 decision 7, #118): a credential kind of its own,
//! `bbwrk_` + 32 random bytes (base64url), stored as its keyed hash
//! (`Auth::hash_token`, ADR 0009) like an app password (ADR 0014). It is
//! valid only on `/api/worker/…` (`web::worker::WorkerAuth`); the `Auth`
//! extractor rejects it everywhere else. Revocation deletes the row and takes
//! effect on the next request (no cache).

use axum::RequestPartsExt;
use axum::http::request::Parts;
use axum_extra::TypedHeader;
use axum_extra::headers::Authorization;
use axum_extra::headers::authorization::Bearer;
use byteburrow_worker::api::TOKEN_PREFIX;
use chrono::Utc;
use sea_orm::{ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, Set};
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;

use super::{Auth, AuthError, app_password};
use crate::entity::worker;
use crate::web::rate_limit::{RateLimiter, auth_failure_limiter};

/// Whether `credential` has the worker-token shape (by prefix only).
pub fn is_worker_token(credential: &str) -> bool {
    credential.starts_with(TOKEN_PREFIX)
}

/// Store a new worker `name` (created by `created_by`, `None` from the CLI);
/// returns the row and the plaintext token — the only time it exists
/// outside the worker.
pub async fn create<C: ConnectionTrait>(
    db: &C,
    name: String,
    created_by: Option<Uuid>,
) -> Result<(worker::Model, SecretString), AuthError> {
    let token = app_password::generate_with_prefix(TOKEN_PREFIX)?;
    let row = worker::ActiveModel {
        name: Set(name),
        token_hash: Set(Auth::hash_token(token.expose_secret())),
        created_at: Set(Utc::now()),
        last_seen_at: Set(None),
        created_by: Set(created_by),
        ..Default::default()
    }
    .insert(db)
    .await?;
    Ok((row, token))
}

/// The worker behind the `Authorization: Bearer` header. Anything else —
/// no header, a session token, an app password, Basic credentials, an
/// unknown or revoked worker token — is rejected and counted in the per-IP
/// failure bucket (ADR 0013): 401, or 429 once it is full.
pub async fn authenticate_header<C: ConnectionTrait>(
    parts: &mut Parts,
    db: &C,
    client_ip: Option<&str>,
) -> Result<worker::Model, AuthError> {
    let limiter = auth_failure_limiter();
    let Ok(TypedHeader(Authorization(bearer))) =
        parts.extract::<TypedHeader<Authorization<Bearer>>>().await
    else {
        return Err(reject_missing(limiter, client_ip, parts));
    };
    authenticate_with(db, limiter, bearer.token(), client_ip).await
}

/// A request without a Bearer header: plain 401 when it carries no
/// credentials at all, a counted failure when it carries other ones.
fn reject_missing(limiter: &RateLimiter, client_ip: Option<&str>, parts: &Parts) -> AuthError {
    let has_credentials = parts
        .headers
        .contains_key(axum::http::header::AUTHORIZATION)
        || parts.headers.contains_key(axum::http::header::COOKIE);
    if has_credentials {
        app_password::reject(limiter, client_ip, None)
    } else {
        AuthError::MissingCredentials
    }
}

/// Resolve a worker `token`; failures are counted like [`authenticate_header`]'s.
pub(crate) async fn authenticate_with<C: ConnectionTrait>(
    db: &C,
    limiter: &RateLimiter,
    token: &str,
    client_ip: Option<&str>,
) -> Result<worker::Model, AuthError> {
    if is_worker_token(token)
        && let Some(found) = worker::Entity::find()
            .filter(worker::Column::TokenHash.eq(Auth::hash_token(token)))
            .one(db)
            .await?
    {
        return Ok(found);
    }
    Err(app_password::reject(limiter, client_ip, None))
}

/// Record that `worker_id` is alive now. Returns `false` when the worker no
/// longer exists (revoked).
pub async fn touch<C: ConnectionTrait>(db: &C, worker_id: Uuid) -> Result<bool, sea_orm::DbErr> {
    let res = worker::Entity::update_many()
        .col_expr(
            worker::Column::LastSeenAt,
            sea_orm::sea_query::Expr::current_timestamp(),
        )
        .filter(worker::Column::Id.eq(worker_id))
        .exec(db)
        .await?;
    Ok(res.rows_affected > 0)
}

/// [`touch`] plus record the worker kinds `worker_id` runs and the content
/// types its `thumbnails` op renders (its hello).
pub async fn announce<C: ConnectionTrait>(
    db: &C,
    worker_id: Uuid,
    ops: &[&str],
    thumbnail_types: &[String],
) -> Result<bool, sea_orm::DbErr> {
    let ops: Vec<String> = ops.iter().map(|op| op.to_string()).collect();
    let res = worker::Entity::update_many()
        .col_expr(
            worker::Column::LastSeenAt,
            sea_orm::sea_query::Expr::current_timestamp(),
        )
        .col_expr(worker::Column::Ops, sea_orm::sea_query::Expr::value(ops))
        .col_expr(
            worker::Column::ThumbnailTypes,
            sea_orm::sea_query::Expr::value(thumbnail_types.to_vec()),
        )
        .filter(worker::Column::Id.eq(worker_id))
        .exec(db)
        .await?;
    Ok(res.rows_affected > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{runtime, test_db};

    fn test_limiter() -> RateLimiter {
        RateLimiter::new(2, std::time::Duration::from_secs(60))
    }

    #[test]
    fn tokens_have_the_worker_prefix_and_are_unique() {
        let a = app_password::generate_with_prefix(TOKEN_PREFIX).unwrap();
        let b = app_password::generate_with_prefix(TOKEN_PREFIX).unwrap();
        assert!(is_worker_token(a.expose_secret()));
        assert_eq!(a.expose_secret().len(), TOKEN_PREFIX.len() + 43);
        assert_ne!(a.expose_secret(), b.expose_secret());
        assert!(!is_worker_token("bbapp_x"));
    }

    #[test]
    fn a_created_token_authenticates_until_revoked_and_failures_are_limited() {
        runtime().block_on(async {
            let db = test_db().await;
            let name = format!("auth-worker-{}", Uuid::new_v4());
            let (row, token) = create(db, name, None).await.expect("create");
            let limiter = test_limiter();
            let ip = format!("ip-{}", Uuid::new_v4());
            let found = authenticate_with(db, &limiter, token.expose_secret(), Some(&ip))
                .await
                .expect("valid token");
            assert_eq!(found.id, row.id);
            assert!(touch(db, row.id).await.expect("touch"));
            assert!(
                announce(db, row.id, &["metadata"], &[])
                    .await
                    .expect("announce")
            );
            let stored = worker::Entity::find_by_id(row.id)
                .one(db)
                .await
                .expect("query")
                .expect("row");
            assert_eq!(stored.ops, ["metadata"]);

            // An app-password-shaped or unknown token fails, and a full
            // bucket turns the failure into 429.
            for bad in ["bbapp_whatever", "bbwrk_unknown"] {
                let err = authenticate_with(db, &limiter, bad, Some(&ip)).await;
                assert!(matches!(err, Err(AuthError::InvalidCredentials)));
            }
            let err = authenticate_with(db, &limiter, "bbwrk_unknown", Some(&ip)).await;
            assert!(matches!(err, Err(AuthError::RateLimited { .. })));
            // A valid token still passes with the bucket full.
            assert!(
                authenticate_with(db, &limiter, token.expose_secret(), Some(&ip))
                    .await
                    .is_ok()
            );

            worker::Entity::delete_by_id(row.id)
                .exec(db)
                .await
                .expect("revoke");
            let fresh = test_limiter();
            assert!(
                authenticate_with(db, &fresh, token.expose_secret(), Some(&ip))
                    .await
                    .is_err()
            );
            assert!(!touch(db, row.id).await.expect("touch revoked"));
        });
    }
}
