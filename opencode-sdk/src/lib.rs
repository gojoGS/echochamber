//! Minimal OpenCode server client. Operations so far: `GET /api/info`, `GET /api/project`,
//! `GET /api/worktree`, `GET /api/session` (including `/active` and `/{sessionID}`), plus `POST`
//! and `DELETE` for sessions and worktrees.

mod client;
mod error;
mod types;

pub use client::{OpencodeClient, SessionQuery};
pub use error::Error;
pub use types::{
    CreateSessionInput, CreateWorktreeInput, InfoResponse, InvalidRequestErrorEncoded, ModelRef,
    Project, ProjectCommands, ProjectIcon, ProjectNotFoundErrorEncoded, ProjectTime,
    ServerCapabilities, ServerPaths, Session, SessionActive, SessionLocation,
    SessionNotFoundErrorEncoded, SessionOutcome, SessionTime, SessionsCursor, SessionsPage,
    TokenCache, TokenUsage, UnauthorizedErrorEncoded, Worktree, WorktreeErrorData,
    WorktreeErrorEncoded,
};
