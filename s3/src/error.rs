//! The one error type of the client.

use std::io;

pub type Result<T> = std::result::Result<T, Error>;

/// An S3 request that failed. Never carries a credential: the message is
/// the server's (or the transport's) own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The server answered with an S3 error (`code` from its XML body, or
    /// the status text for a body-less answer such as a `HEAD`).
    Service {
        status: u16,
        code: String,
        message: String,
    },
    /// No (usable) answer: connection, TLS, timeout, malformed response.
    Transport(String),
}

impl Error {
    pub fn service(status: u16, code: &str, message: impl Into<String>) -> Self {
        Self::Service {
            status,
            code: code.to_string(),
            message: message.into(),
        }
    }

    pub fn transport(message: impl std::fmt::Display) -> Self {
        Self::Transport(message.to_string())
    }

    /// The HTTP status of a service error.
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Service { status, .. } => Some(*status),
            Self::Transport(_) => None,
        }
    }

    /// The S3 error code of a service error (`""` for a transport error).
    pub fn code(&self) -> &str {
        match self {
            Self::Service { code, .. } => code,
            Self::Transport(_) => "",
        }
    }

    /// 404: no such key, upload or bucket.
    pub fn is_not_found(&self) -> bool {
        self.status() == Some(404)
    }

    /// 412: a conditional write found an object at its key.
    pub fn is_precondition_failed(&self) -> bool {
        self.status() == Some(412)
    }

    /// 501: the server does not implement what the request asked for
    /// (e.g. `If-None-Match` on a write).
    pub fn is_not_implemented(&self) -> bool {
        self.status() == Some(501)
    }

    /// Worth another try: no answer, 429 or a 5xx other than 501 (which
    /// answers the same every time).
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Transport(_) => true,
            Self::Service { status, .. } => *status == 429 || (*status >= 500 && *status != 501),
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Service {
                status,
                code,
                message,
            } => write!(f, "S3 request failed: HTTP {status} {code}: {message}"),
            Self::Transport(message) => write!(f, "S3 request failed: {message}"),
        }
    }
}

impl std::error::Error for Error {}

/// `NotFound` for a 404, `AlreadyExists` for a 412, `Other` otherwise.
impl From<Error> for io::Error {
    fn from(e: Error) -> Self {
        let kind = match e.status() {
            Some(404) => io::ErrorKind::NotFound,
            Some(412) => io::ErrorKind::AlreadyExists,
            _ => io::ErrorKind::Other,
        };
        io::Error::new(kind, e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_map_to_io_kinds_and_retry_classes() {
        let nf = Error::service(404, "NoSuchKey", "gone");
        assert!(nf.is_not_found() && !nf.is_retryable());
        assert_eq!(io::Error::from(nf).kind(), io::ErrorKind::NotFound);
        let pf = Error::service(412, "PreconditionFailed", "exists");
        assert_eq!(io::Error::from(pf).kind(), io::ErrorKind::AlreadyExists);
        assert!(Error::service(503, "SlowDown", "").is_retryable());
        assert!(Error::service(429, "", "").is_retryable());
        assert!(Error::transport("reset").is_retryable());
        assert!(!Error::service(403, "AccessDenied", "").is_retryable());
        let ni = Error::service(501, "NotImplemented", "If-None-Match");
        assert!(ni.is_not_implemented() && !ni.is_retryable());
        assert_eq!(Error::transport("x").code(), "");
    }
}
