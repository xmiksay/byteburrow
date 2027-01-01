//! The web layer's error type and its JSON response bodies.

use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::IntoResponse,
};
use serde::Serialize;
use uuid::Uuid;

/// Error response
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ErrorResponse {
    pub error: String,
}

/// A generic `{ "message": "..." }` acknowledgement body.
///
/// The single envelope for endpoints whose only useful response is a
/// human-readable confirmation (deletes, queued jobs, tag updates, …).
/// Replaces the scattered ad-hoc `Json(json!({ "message": ... }))` so every
/// such endpoint shares one typed, OpenAPI-documented shape.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct MessageResponse {
    pub message: String,
}

/// Build a `Json(MessageResponse { .. })` from anything string-like.
pub fn message<S: Into<String>>(msg: S) -> Json<MessageResponse> {
    Json(MessageResponse {
        message: msg.into(),
    })
}

/// Unified error type for the web layer.
///
/// Every variant logs internally (in [`IntoResponse`]) and renders as a JSON
/// `ErrorResponse` body, so handlers can simply use `?` and `.map_err(...)`
/// without repeating the boilerplate tuple `(StatusCode, Json<ErrorResponse>)`.
#[derive(Debug)]
pub enum ApiError {
    /// A database error (logged, maps to 500 Internal Server Error).
    Db(sea_orm::DbErr),
    /// An entity lookup returned no row (404 Not Found).
    NotFound { entity: &'static str, id: Uuid },
    /// A 404 with a fully custom message (e.g. "Photo not found").
    NotFoundMsg { msg: String },
    /// A conflicting resource already exists (409 Conflict).
    Conflict { msg: String },
    /// The request was malformed / invalid (400 Bad Request).
    BadRequest { msg: String },
    /// The caller is not permitted to perform the action (403 Forbidden).
    Forbidden { msg: String },
    /// The caller must authenticate to perform the action (401 Unauthorized).
    Unauthorized,
    /// The caller must authenticate; carries a specific message body
    /// (401 Unauthorized + WWW-Authenticate header).
    UnauthorizedMsg { msg: String },
    /// The requested share has expired (410 Gone).
    Gone { msg: String },
    /// The resource is locked by another user (423 Locked). Carries the
    /// conflicting lock so the body can include its token per RFC 4918 §10.6.
    /// (C4 Part B.)
    Locked { lock_token: String },
    /// The caller has sent too many requests and is being throttled
    /// (429 Too Many Requests). Carries the window length so the response can
    /// advise the client how long to wait via `Retry-After`. (M1 + H16.)
    RateLimited { retry_after_secs: u64 },
    /// The request body exceeds the configured limit (413 Content Too Large).
    TooLarge { msg: String },
    /// Well-formed but cannot be acted on, e.g. S3 settings that do not
    /// reach a bucket (422 Unprocessable Content).
    Unprocessable { msg: String },
    /// A WebDAV MOVE the storage cannot carry out, e.g. across filesystems
    /// (502 Bad Gateway, RFC 4918 §9.9.4).
    BadGateway { msg: String },
    /// Any other internal failure (500 Internal Server Error).
    Internal { msg: String },
}

/// The only body a 500 response ever carries.
pub const INTERNAL_BODY: &str = "Internal server error";

impl IntoResponse for ApiError {
    fn into_response(self) -> axum::response::Response {
        let (status, message) = match &self {
            // 5xx bodies are generic: the detail (DB/IO error text, paths)
            // goes only to the log, inside the request's span so it carries
            // the `x-request-id` the client got back.
            ApiError::Db(e) => {
                tracing::error!("Database error: {e}");
                (StatusCode::INTERNAL_SERVER_ERROR, INTERNAL_BODY.to_string())
            }
            ApiError::NotFound { entity, id } => {
                (StatusCode::NOT_FOUND, format!("{entity} {id} not found"))
            }
            ApiError::NotFoundMsg { msg } => (StatusCode::NOT_FOUND, msg.clone()),
            ApiError::Conflict { msg } => (StatusCode::CONFLICT, msg.clone()),
            ApiError::BadRequest { msg } => (StatusCode::BAD_REQUEST, msg.clone()),
            ApiError::Forbidden { msg } => (StatusCode::FORBIDDEN, msg.clone()),
            ApiError::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                "Authentication required".to_string(),
            ),
            ApiError::UnauthorizedMsg { msg } => (StatusCode::UNAUTHORIZED, msg.clone()),
            ApiError::Gone { msg } => (StatusCode::GONE, msg.clone()),
            ApiError::TooLarge { msg } => (StatusCode::PAYLOAD_TOO_LARGE, msg.clone()),
            ApiError::Unprocessable { msg } => (StatusCode::UNPROCESSABLE_ENTITY, msg.clone()),
            ApiError::BadGateway { msg } => (StatusCode::BAD_GATEWAY, msg.clone()),
            ApiError::Locked { lock_token } => {
                // RFC 4918 §10.6: a 423 response carries an XML error body
                // naming the lock that blocked the request.
                let body = format!(
                    "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
                     <D:error xmlns:D=\"DAV:\">\
                     <D:lock-token-submitted>\
                     <D:locktoken><D:href>{token}</D:href></D:locktoken>\
                     </D:lock-token-submitted>\
                     </D:error>",
                    token = lock_token
                        .replace('&', "&amp;")
                        .replace('<', "&lt;")
                        .replace('>', "&gt;")
                );
                let mut resp = (
                    StatusCode::LOCKED,
                    [(header::CONTENT_TYPE, "application/xml; charset=utf-8")],
                )
                    .into_response();
                *resp.body_mut() = axum::body::Body::from(body);
                return resp;
            }
            ApiError::RateLimited { retry_after_secs } => {
                // 429 Too Many Requests with a `Retry-After` hint (RFC 9110
                // §15.6.4) so well-behaved clients back off for the configured
                // window before retrying.
                let body = Json(ErrorResponse {
                    error: "Too many requests".to_string(),
                });
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    [(header::RETRY_AFTER, HeaderValue::from(*retry_after_secs))],
                    body,
                )
                    .into_response();
            }
            ApiError::Internal { msg } => {
                tracing::error!("Internal error: {msg}");
                (StatusCode::INTERNAL_SERVER_ERROR, INTERNAL_BODY.to_string())
            }
        };

        if matches!(self, ApiError::Unauthorized) {
            (
                status,
                [(header::WWW_AUTHENTICATE, "Basic realm=\"Cloud\"")],
                Json(ErrorResponse { error: message }),
            )
                .into_response()
        } else {
            (status, Json(ErrorResponse { error: message })).into_response()
        }
    }
}

impl From<sea_orm::DbErr> for ApiError {
    fn from(e: sea_orm::DbErr) -> Self {
        if matches!(e, sea_orm::DbErr::RecordNotFound(_)) {
            ApiError::NotFoundMsg { msg: e.to_string() }
        } else {
            ApiError::Db(e)
        }
    }
}

/// Construct a database error (used as `.map_err(db_err)?` for readability).
pub fn db_err(e: sea_orm::DbErr) -> ApiError {
    ApiError::Db(e)
}

/// Construct a forbidden error with a specific message.
pub fn forbidden<S: Into<String>>(msg: S) -> ApiError {
    ApiError::Forbidden { msg: msg.into() }
}

/// Construct a not-found error for a given entity and id.
pub fn not_found(entity: &'static str, id: Uuid) -> ApiError {
    ApiError::NotFound { entity, id }
}

/// Construct a not-found error with a custom message body.
pub fn not_found_msg<S: Into<String>>(msg: S) -> ApiError {
    ApiError::NotFoundMsg { msg: msg.into() }
}

/// Construct a 422 Unprocessable Content error with a message.
pub fn unprocessable<S: Into<String>>(msg: S) -> ApiError {
    ApiError::Unprocessable { msg: msg.into() }
}

/// Construct a conflict error with a message.
pub fn conflict<S: Into<String>>(msg: S) -> ApiError {
    ApiError::Conflict { msg: msg.into() }
}

/// Construct a bad-request error with a message.
pub fn bad_request<S: Into<String>>(msg: S) -> ApiError {
    ApiError::BadRequest { msg: msg.into() }
}

/// Construct an internal-error with a message.
pub fn internal<S: Into<String>>(msg: S) -> ApiError {
    ApiError::Internal { msg: msg.into() }
}

/// Construct an unauthorized error (401 + WWW-Authenticate) with a message.
pub fn unauthorized_msg<S: Into<String>>(msg: S) -> ApiError {
    ApiError::UnauthorizedMsg { msg: msg.into() }
}

/// Construct a rate-limited error (429 + `Retry-After`). `retry_after_secs`
/// should be the limiter's window length, so well-behaved clients know how long
/// to back off before retrying.
pub fn rate_limited(retry_after_secs: u64) -> ApiError {
    ApiError::RateLimited { retry_after_secs }
}
