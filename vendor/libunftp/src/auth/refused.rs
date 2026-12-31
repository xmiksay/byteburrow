//! ByteBurrow patch (#129): refusing a login with `421` instead of `530`.

use unftp_core::auth::AuthenticationError;

/// An authentication or user-detail error whose source is a `LoginRefused`
/// (`AuthenticationError::with_source` / `UserDetailError::with_source`)
/// refuses the login with `421 Service not available` and closes the control
/// connection, instead of `530 Authentication failed`. It is not counted as
/// a failed login: the credentials were valid, the server only cannot serve
/// the session now (e.g. a per-user session limit).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginRefused(pub String);

impl std::fmt::Display for LoginRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LoginRefused {}

impl LoginRefused {
    /// The refusal carried by `err`, if any.
    pub(crate) fn of(err: &AuthenticationError) -> Option<&LoginRefused> {
        match err {
            AuthenticationError::ImplPropagated(_, Some(source)) => source.downcast_ref(),
            _ => None,
        }
    }
}
