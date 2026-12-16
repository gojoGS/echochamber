//! Minimal OpenCode server client. Operations so far: `GET /api/info`, `GET /api/project`,
//! `GET /api/worktree`, `GET /api/session` (including `/active`, `/{sessionID}` and
//! `/{sessionID}/message`), plus `POST` for prompts and `DELETE` for sessions and worktrees.

mod client;
mod error;
mod types;

use std::path::PathBuf;

use serde::Deserialize;

pub use client::{MessageQuery, OpencodeClient, SessionQuery};
pub use error::Error;
pub use types::{
    ContentKind, CreateSessionInput, CreateWorktreeInput, InfoResponse, InvalidRequestErrorEncoded,
    MessageContent, MessageKind, MessageOrder, MessageTime, ModelRef, Project, ProjectCommands,
    ProjectIcon, ProjectNotFoundErrorEncoded, ProjectTime, ServerCapabilities, ServerPaths, Session,
    SessionActive, SessionLocation, SessionMessage, SessionMessagesPage,
    SessionNotFoundErrorEncoded, SessionOutcome, SessionTime, SessionsCursor, SessionsPage,
    TokenCache, TokenUsage, UnauthorizedErrorEncoded, Worktree, WorktreeErrorData,
    WorktreeErrorEncoded,
};

#[derive(Deserialize)]
struct ServiceFile {
    password: String,
}

/// Password of the OpenCode service on this machine, read from
/// `$XDG_CONFIG_HOME/opencode/service.json` (default `~/.config/opencode/service.json`).
pub fn local_service_password() -> Option<String> {
    let config_dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    let bytes = std::fs::read(config_dir.join("opencode/service.json")).ok()?;
    let service: ServiceFile = serde_json::from_slice(&bytes).ok()?;
    Some(service.password)
}
