//! Minimal OpenCode server client. Operations so far: `GET /api/info`, `GET /api/project`,
//! `GET /api/worktree`.

mod client;
mod error;
mod types;

pub use client::OpencodeClient;
pub use error::Error;
pub use types::{
    InfoResponse, InvalidRequestErrorEncoded, Project, ProjectCommands, ProjectIcon, ProjectTime,
    ServerCapabilities, ServerPaths, UnauthorizedErrorEncoded, Worktree,
};
