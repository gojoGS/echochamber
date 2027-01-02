//! Minimal OpenCode server client. Operations so far: `GET /api/info`, `GET /api/project`,
//! `GET /api/worktree`, `GET /api/session` (including `/active`, `/{sessionID}`,
//! `/{sessionID}/message` and context usage), `GET /api/command`, `/api/agent`, `/api/model`,
//! `/api/provider`, `/api/skill`, `/api/reference`, `/api/fs/list` and `/api/fs/find`, plus
//! `POST` for prompts, commands and session selection and `DELETE` for sessions and worktrees.

mod client;
mod error;
mod types;

use std::path::PathBuf;

use serde::Deserialize;

pub use client::{EventStream, MessageQuery, OpencodeClient, SessionQuery};
pub use error::Error;
pub use types::{
    AgentInfo, CommandInfo, ConflictErrorEncoded, ContentKind, CreateSessionInput, EventDurable,
    FormField, FormInfo, FormOption, FormWhen, InboxDelivery, InboxItem, InboxTime, PermissionRequest,
    CreateWorktreeInput, FileDiffInfo, FileSystemEntry, FileSystemKind, FileSystemList, InfoResponse,
    InvalidRequestErrorEncoded, LocationNotFoundErrorEncoded, McpServer, McpStatus, MessageContent,
    MessageKind, MessageNotFoundErrorEncoded, MessageOrder,
    MessageTime, ModelInfo, ModelRef, ModelVariant, Project, ProjectCommands, ProjectIcon,
    ProjectNotFoundErrorEncoded, ProjectTime, PromptAgentAttachment, PromptFileAttachment,
    PromptMention, PromptSkillAttachment, ProviderInfo, ReferenceInfo, RevertInfo,
    ServerCapabilities, ServerPaths, Session, SessionActive, SessionBusyErrorEncoded,
    SessionCommandInput, SessionContextUsage, SessionContextWindow, SessionExport, SessionFork,
    SessionForkBoundary, SessionLocation, SessionMessage, SessionMessagesPage,
    SessionNotFoundErrorEncoded, SessionOutcome, SessionPromptInput, SessionStats,
    SessionStatsActivity, SessionStatsModel, SessionStatsRange,
    ServerEvent, SessionTime, SessionsCursor, SessionsPage, ShellInfo, ShellOutput, ShellTime,
    SkillInfo, TokenCache, TokenUsage, UnauthorizedErrorEncoded, UsageLimitsBudget,
    UsageLimitsBudgetModel, UsageLimitsGo, UsageLimitsInfo, UsageLimitsMeter,
    UsageLimitsWorkspace, VcsBase, VcsBranch, VcsFileStatus, VcsInfo, VcsMode, VcsUntracked,
    Worktree, WorktreeErrorData, WorktreeErrorEncoded,
};

#[derive(Deserialize)]
struct ServiceFile {
    #[serde(default)]
    hostname: Option<String>,
    password: String,
}

fn local_service_file() -> Option<ServiceFile> {
    let config_dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    let bytes = std::fs::read(config_dir.join("opencode/service.json")).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Password of the OpenCode service on this machine, read from
/// `$XDG_CONFIG_HOME/opencode/service.json` (default `~/.config/opencode/service.json`).
pub fn local_service_password() -> Option<String> {
    local_service_file().map(|service| service.password)
}

/// Configured bind hostname of the local OpenCode service, when `service.json` sets one.
pub fn local_service_hostname() -> Option<String> {
    local_service_file()?.hostname
}
