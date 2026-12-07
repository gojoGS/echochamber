//! Failures: the server's typed errors (400/401) plus the cases where no usable answer arrived.

use std::fmt;

use crate::types::{InvalidRequestErrorEncoded, UnauthorizedErrorEncoded};

#[derive(Debug)]
pub enum Error {
    /// DNS, connection, timeout, or a broken response body.
    Transport(ureq::Error),
    /// The server answered, but the body didn't match the expected schema.
    Decode(serde_json::Error),
    /// 400: the request was malformed.
    InvalidRequestError(InvalidRequestErrorEncoded),
    /// 401: the server wanted credentials.
    UnauthorizedError(UnauthorizedErrorEncoded),
    /// A status this crate doesn't model (e.g. 404, 500).
    UnexpectedStatus { status: u16, body: String },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(e) => write!(f, "transport error: {e}"),
            Self::Decode(e) => write!(f, "could not decode response: {e}"),
            Self::InvalidRequestError(e) => write!(f, "invalid request: {}", e.message),
            Self::UnauthorizedError(e) => write!(f, "unauthorized: {}", e.message),
            Self::UnexpectedStatus { status, body } => {
                write!(f, "unexpected status {status}: {body}")
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Transport(e) => Some(e),
            Self::Decode(e) => Some(e),
            Self::InvalidRequestError(_)
            | Self::UnauthorizedError(_)
            | Self::UnexpectedStatus { .. } => None,
        }
    }
}
