//! Failures: the server's typed errors (400/401) plus the cases where no usable answer arrived.

use std::fmt;

use crate::types::{
    InvalidRequestErrorEncoded, LocationNotFoundErrorEncoded, MessageNotFoundErrorEncoded,
    ProjectNotFoundErrorEncoded, SessionNotFoundErrorEncoded, UnauthorizedErrorEncoded,
    WorktreeErrorEncoded,
};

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
    /// 404 on a session operation: no session with that ID.
    SessionNotFound(SessionNotFoundErrorEncoded),
    /// 404 on a session message operation: no message with that ID.
    MessageNotFound(MessageNotFoundErrorEncoded),
    /// 409: the session is running and cannot be changed right now.
    SessionBusy(String),
    /// 409: the requested operation conflicts with an existing one.
    Conflict(String),
    /// 404 on a worktree operation: no project with that ID.
    ProjectNotFound(ProjectNotFoundErrorEncoded),
    /// 404 on a filesystem operation: no directory at that location.
    LocationNotFound(LocationNotFoundErrorEncoded),
    /// 400 on a worktree operation: the worktree could not be created or removed.
    Worktree(WorktreeErrorEncoded),
    /// A status this crate doesn't model (e.g. 500).
    UnexpectedStatus { status: u16, body: String },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(e) => write!(f, "transport error: {e}"),
            Self::Decode(e) => write!(f, "could not decode response: {e}"),
            Self::InvalidRequestError(e) => write!(f, "invalid request: {}", e.message),
            Self::UnauthorizedError(e) => write!(f, "unauthorized: {}", e.message),
            Self::SessionNotFound(e) => write!(f, "session not found: {}", e.message),
            Self::MessageNotFound(e) => write!(f, "message not found: {}", e.message),
            Self::SessionBusy(message) => write!(f, "session busy: {message}"),
            Self::Conflict(message) => write!(f, "conflict: {message}"),
            Self::ProjectNotFound(e) => write!(f, "project not found: {}", e.message),
            Self::LocationNotFound(e) => write!(f, "location not found: {}", e.message),
            Self::Worktree(e) => write!(f, "worktree error: {}", e.data.message),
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
            | Self::SessionNotFound(_)
            | Self::MessageNotFound(_)
            | Self::SessionBusy(_)
            | Self::Conflict(_)
            | Self::ProjectNotFound(_)
            | Self::LocationNotFound(_)
            | Self::Worktree(_)
            | Self::UnexpectedStatus { .. } => None,
        }
    }
}
