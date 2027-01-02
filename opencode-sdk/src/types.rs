//! Wire types for the operations this crate implements, transcribed from the server's
//! OpenAPI document (`GET /api/info`, `GET /api/project`, `GET /api/worktree`, `GET /api/session`).

use serde::{Deserialize, Serialize};


/// One event from `GET /api/event` (`V2Event`). `data` stays a JSON value so new server event
/// variants can be ignored by clients that don't know them yet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerEvent {
    pub id: String,
    #[serde(default)]
    pub created: Option<f64>,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub location: Option<SessionLocation>,
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
    #[serde(default)]
    pub durable: Option<EventDurable>,
    #[serde(default)]
    pub data: serde_json::Value,
}

/// Durable-event position: `{aggregateID, seq, version}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventDurable {
    #[serde(rename = "aggregateID")]
    pub aggregate_id: String,
    pub seq: u64,
    pub version: u64,
}

/// `GET /api/info`'s 200 body: the server's identity, connection URLs and paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InfoResponse {
    pub version: String,
    pub pid: u64,
    #[serde(default)]
    pub hostname: Option<String>,
    pub urls: Vec<String>,
    pub paths: ServerPaths,
    #[serde(default)]
    pub capabilities: Option<ServerCapabilities>,
}

/// Directories the server exposes, e.g. where temporary uploads go.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerPaths {
    pub tmp: String,
}

/// What the running server can do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerCapabilities {
    /// Present when the server supports persistent PTY sessions.
    #[serde(default)]
    pub persistent_pty: Option<bool>,
}

/// One item of `GET /api/project`'s 200 body: a known project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    /// The project's canonical checkout directory.
    pub canonical: String,
    /// The version control provider's name (`"git"`), when the project has one.
    #[serde(default)]
    pub vcs: Option<String>,
    /// Display name; the folder name when the server has none.
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub icon: Option<ProjectIcon>,
    #[serde(default)]
    pub commands: Option<ProjectCommands>,
    pub time: ProjectTime,
    /// Additional worktree directories belonging to the project.
    pub sandboxes: Vec<String>,
}

/// A project's display icon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectIcon {
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub r#override: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
}

/// Scripts the project configures for its workspaces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectCommands {
    /// Run when creating a new workspace (worktree).
    #[serde(default)]
    pub start: Option<String>,
}

/// A project's timestamps, in milliseconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectTime {
    pub created: u64,
    pub updated: u64,
    pub active: u64,
    #[serde(default)]
    pub archived: Option<u64>,
}

/// One item of `GET /api/worktree`'s 200 body: a directory in the project's saved inventory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Worktree {
    pub directory: String,
    /// Present on worktrees OpenCode created and manages.
    #[serde(default)]
    pub strategy: Option<String>,
}

/// `Vcs.Branch`: the checked-out branch and the repository default branch, when known.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VcsBranch {
    #[serde(default)]
    pub current: Option<String>,
    #[serde(rename = "default", default)]
    pub default_branch: Option<String>,
}

/// `GET /api/vcs`'s 200 `data`: the version control provider and branch info.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VcsInfo {
    #[serde(default)]
    pub provider: Option<String>,
    pub branch: VcsBranch,
}

/// `Vcs.Base`: the review base inferred for a location.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VcsBase {
    pub name: String,
    #[serde(rename = "ref")]
    pub ref_name: String,
    pub source: String,
}

/// `Vcs.FileStatus`: one uncommitted working-copy change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VcsFileStatus {
    pub file: String,
    pub additions: u64,
    pub deletions: u64,
    pub status: String,
}

/// One per-file entry of `GET /api/vcs/diff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiffInfo {
    pub file: String,
    pub patch: String,
    pub additions: u64,
    pub deletions: u64,
    pub status: String,
    #[serde(default)]
    pub more: Option<bool>,
}

/// `Vcs.Mode`: which working-copy comparison `vcs.diff` returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VcsMode {
    Working,
    Branch,
    Committed,
}

impl VcsMode {
    pub fn as_query(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Branch => "branch",
            Self::Committed => "committed",
        }
    }
}

/// `Vcs.Untracked`: how untracked files appear in `vcs.diff`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VcsUntracked {
    Files,
    Folders,
}

impl VcsUntracked {
    pub fn as_query(self) -> &'static str {
        match self {
            Self::Files => "files",
            Self::Folders => "folders",
        }
    }
}

/// `Shell.Info`: a server-run shell command.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShellInfo {
    pub id: String,
    pub status: String,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub shell: Option<String>,
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default)]
    pub pid: Option<u64>,
    #[serde(default)]
    pub exit: Option<f64>,
    #[serde(default)]
    pub signal: Option<String>,
    #[serde(default)]
    pub metadata: serde_json::Value,
    #[serde(default)]
    pub time: Option<ShellTime>,
}

/// `Shell.Info.time`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShellTime {
    pub started: f64,
    #[serde(default)]
    pub completed: Option<f64>,
}

/// `GET /api/shell/{id}/output`'s 200 `data`: a page of captured output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellOutput {
    pub output: String,
    pub cursor: u64,
    pub size: u64,
    pub truncated: bool,
}

/// `GET /api/info`'s 400 body: the request was malformed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvalidRequestErrorEncoded {
    /// Always `"InvalidRequestError"`; kept as a string so one unknown tag can't fail decoding.
    #[serde(rename = "_tag")]
    pub tag: String,
    pub message: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub field: Option<String>,
}

/// `GET /api/info`'s 401 body: the server wanted credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnauthorizedErrorEncoded {
    /// Always `"UnauthorizedError"`.
    #[serde(rename = "_tag")]
    pub tag: String,
    pub message: String,
}

/// A session's fork provenance (`Session.Info.fork`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionFork {
    /// The session this session was forked from.
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(default)]
    pub boundary: Option<SessionForkBoundary>,
}

/// Where in the source session's history a fork was cut (`Session.Info.fork.boundary`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionForkBoundary {
    /// `"before"` or `"through"`.
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(rename = "messageID")]
    pub message_id: String,
}

/// One item of `GET /api/session`'s 200 body (`Session.Info`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    #[serde(rename = "projectID")]
    pub project_id: String,
    #[serde(default, rename = "parentID")]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub fork: Option<SessionFork>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub model: Option<ModelRef>,
    #[serde(default)]
    pub outcome: Option<SessionOutcome>,
    pub cost: f64,
    pub tokens: TokenUsage,
    pub time: SessionTime,
    pub location: SessionLocation,
    #[serde(default)]
    pub subpath: Option<String>,
    /// Fields this crate doesn't model yet (`revert`, `permissions`, `metadata`).
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// The model a session runs with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRef {
    pub id: String,
    #[serde(rename = "providerID")]
    pub provider_id: String,
    /// Omitted from request bodies when `None`, since the server's schema rejects `null`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
}

/// One item of `GET /api/model`'s 200 body (`Model.Info`); unused fields are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    #[serde(rename = "modelID")]
    pub model_id: String,
    #[serde(rename = "providerID")]
    pub provider_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    #[serde(default)]
    pub variants: Vec<ModelVariant>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

/// A thinking/reasoning level offered by a model (`Model.Variant`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelVariant {
    pub id: String,
}

/// One item of `GET /api/provider`'s 200 body (`Provider.Info`); unused fields are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderInfo {
    pub id: String,
    #[serde(default)]
    pub name: String,
}

/// A session's token counters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input: f64,
    pub output: f64,
    pub reasoning: f64,
    pub cache: TokenCache,
}

/// A session's cached-token counters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TokenCache {
    pub read: f64,
    pub write: f64,
}

/// One item of `GET /api/experimental/session/{sessionID}/context/usage`'s 200 body
/// (`SessionContextUsage.Info`); fields the UI doesn't use are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionContextUsage {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "estimatedTotal")]
    pub estimated_total: u64,
    pub window: SessionContextWindow,
}

/// Context window usage inside [`SessionContextUsage`] (`SessionContextUsage.Window`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionContextWindow {
    pub measured: u64,
    pub limit: u64,
}

/// A session's timestamps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionTime {
    pub created: f64,
    pub updated: f64,
    #[serde(default)]
    pub busy: Option<f64>,
    #[serde(default)]
    pub idle: Option<f64>,
    #[serde(default)]
    pub viewed: Option<f64>,
    #[serde(default)]
    pub archived: Option<f64>,
}

/// The directory a session runs in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionLocation {
    pub directory: String,
    #[serde(default, rename = "workspaceID")]
    pub workspace_id: Option<String>,
}

/// How a session's last run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionOutcome {
    Succeeded,
    Failed,
    Interrupted,
}

/// One page of `GET /api/session`'s 200 body.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionsPage {
    pub data: Vec<Session>,
    pub cursor: SessionsCursor,
}

/// One page of `GET /api/session/{sessionID}/message`'s 200 body.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionMessagesPage {
    pub data: Vec<SessionMessage>,
    pub cursor: SessionsCursor,
}

/// Where a sessions page sits in the ordered list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionsCursor {
    #[serde(default)]
    pub previous: Option<String>,
    #[serde(default)]
    pub next: Option<String>,
}

/// 404 body of `DELETE /api/session/{sessionID}`: no session with that ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionNotFoundErrorEncoded {
    /// Always `"SessionNotFoundError"`.
    #[serde(rename = "_tag")]
    pub tag: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub message: String,
}

/// 404 body of the worktree endpoints: no project with that ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectNotFoundErrorEncoded {
    /// Always `"ProjectNotFoundError"`.
    #[serde(rename = "_tag")]
    pub tag: String,
    #[serde(rename = "projectID")]
    pub project_id: String,
    pub message: String,
}

/// 400 body of the worktree endpoints: creating or removing the worktree failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeErrorEncoded {
    /// Always `"WorktreeError"`.
    #[serde(rename = "_tag")]
    pub tag: String,
    pub name: String,
    pub data: WorktreeErrorData,
}

/// Details of a failed worktree operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeErrorData {
    pub message: String,
    /// `true` when the worktree has local changes and removal needs `force`.
    #[serde(default, rename = "forceRequired")]
    pub force_required: Option<bool>,
}

/// Body of `POST /api/session`. Every field is optional; the server fills defaults.
#[derive(Debug, Clone, Default)]
pub struct CreateSessionInput {
    /// Passing an ID makes retries safe: an existing session with that ID is returned unchanged.
    pub id: Option<String>,
    /// Creates a child session at the parent's location and ignores `directory`.
    pub parent_id: Option<String>,
    pub title: Option<String>,
    pub agent: Option<String>,
    pub model: Option<ModelRef>,
    /// Sent as `location.directory`; the server's working directory when `None`.
    pub directory: Option<String>,
    /// Opaque to the server; child sessions inherit the parent's metadata.
    pub metadata: Option<serde_json::Value>,
}

/// Body of `POST /api/worktree`. The server derives the directory and branch when omitted.
#[derive(Debug, Clone, Default)]
pub struct CreateWorktreeInput {
    pub project_id: String,
    /// Directory or revision to branch from.
    pub from: Option<String>,
    pub branch: Option<String>,
    pub directory: Option<String>,
    pub name: Option<String>,
}

/// One value of `GET /api/session/active`'s 200 body. Sessions absent from the map are idle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionActive {
    /// Always `"running"`.
    #[serde(rename = "type")]
    pub kind: String,
}

/// One item of `GET /api/session/{sessionID}/message`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionMessage {
    pub id: String,
    #[serde(default)]
    pub time: MessageTime,
    #[serde(rename = "type")]
    pub kind: MessageKind,
    /// Present on single-text messages such as `user`, `synthetic` and `system`.
    #[serde(default)]
    pub text: Option<String>,
    /// Present on `assistant` messages.
    #[serde(default)]
    pub content: Vec<MessageContent>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl<'de> Deserialize<'de> for SessionMessage {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Wire {
            id: String,
            #[serde(default)]
            time: MessageTime,
            #[serde(rename = "type")]
            kind: MessageKind,
            #[serde(default)]
            text: Option<String>,
            #[serde(default)]
            content: Vec<MessageContent>,
            #[serde(flatten)]
            extra: serde_json::Map<String, serde_json::Value>,
        }

        let wire = Wire::deserialize(deserializer)?;
        let mut kind = wire.kind;
        // The server encodes subagent notifications as `synthetic` messages with
        // `metadata.source = "subagent"`. Promote them to their own kind.
        if kind == MessageKind::Synthetic
            && wire
                .extra
                .get("metadata")
                .and_then(serde_json::Value::as_object)
                .and_then(|metadata| metadata.get("source"))
                .and_then(serde_json::Value::as_str)
                == Some("subagent")
        {
            kind = MessageKind::Subagent;
        }
        Ok(Self {
            id: wire.id,
            time: wire.time,
            kind,
            text: wire.text,
            content: wire.content,
            extra: wire.extra,
        })
    }
}

/// Timestamps on a session message.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MessageTime {
    #[serde(default)]
    pub created: f64,
    #[serde(default, rename = "firstToken")]
    pub first_token: Option<f64>,
    #[serde(default)]
    pub streamed: Option<f64>,
    #[serde(default)]
    pub completed: Option<f64>,
}

/// The `type` discriminator of a session message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MessageKind {
    User,
    Assistant,
    Synthetic,
    Subagent,
    System,
    Skill,
    Shell,
    AgentSwitched,
    ModelSwitched,
    LocationSwitched,
    Compaction,
    Idle,
    #[serde(other)]
    Other,
}

impl Serialize for MessageKind {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let wire = match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Synthetic | Self::Subagent => "synthetic",
            Self::System => "system",
            Self::Skill => "skill",
            Self::Shell => "shell",
            Self::AgentSwitched => "agent-switched",
            Self::ModelSwitched => "model-switched",
            Self::LocationSwitched => "location-switched",
            Self::Compaction => "compaction",
            Self::Idle => "idle",
            Self::Other => "other",
        };
        serializer.serialize_str(wire)
    }
}

impl MessageKind {
    /// The wire value accepted by the message list's `type` query parameter.
    pub fn as_query(self) -> Option<&'static str> {
        match self {
            Self::User => Some("user"),
            Self::Assistant => Some("assistant"),
            Self::Synthetic => Some("synthetic"),
            // Subagent notifications are synthetic messages on the wire.
            Self::Subagent => Some("synthetic"),
            Self::System => Some("system"),
            Self::Skill => Some("skill"),
            Self::Shell => Some("shell"),
            Self::AgentSwitched => Some("agent-switched"),
            Self::ModelSwitched => Some("model-switched"),
            Self::LocationSwitched => Some("location-switched"),
            Self::Compaction => Some("compaction"),
            Self::Idle => Some("idle"),
            Self::Other => None,
        }
    }
}

/// Sort order for the first page of a session message list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageOrder {
    Asc,
    Desc,
}

impl MessageOrder {
    pub(crate) fn as_query(self) -> &'static str {
        match self {
            Self::Asc => "asc",
            Self::Desc => "desc",
        }
    }
}

/// One block of an `assistant` message's `content`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MessageContent {
    #[serde(rename = "type")]
    pub kind: ContentKind,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// The `type` discriminator of an assistant content block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ContentKind {
    Text,
    Reasoning,
    Tool,
    #[serde(other)]
    Other,
}

/// One item of `GET /api/command`'s 200 body (`Command.Info`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandInfo {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
}

/// One item of `GET /api/agent`'s 200 body (`Agent.Info`); unused fields are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentInfo {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub hidden: bool,
}

/// One item of `GET /api/skill`'s 200 body (`Skill.Info`); unused fields are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillInfo {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

/// One item of `GET /api/reference`'s 200 body (`Reference.Info`); unused fields are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReferenceInfo {
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub hidden: bool,
}

/// Whether a `FileSystem.Entry` names a file or a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileSystemKind {
    File,
    Directory,
}

/// One item of `GET /api/fs/find` or `/api/fs/list` (`FileSystem.Entry`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSystemEntry {
    pub path: String,
    #[serde(rename = "type")]
    pub kind: FileSystemKind,
}

/// `GET /api/fs/list`'s 200 body: the resolved location and its direct children.
///
/// Entry paths remain relative to `location.directory` even when `path` names an
/// absolute directory elsewhere.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSystemList {
    #[serde(default)]
    pub location: Option<SessionLocation>,
    pub data: Vec<FileSystemEntry>,
}

/// 404 body of `/api/fs/list`: the requested location directory does not exist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocationNotFoundErrorEncoded {
    /// Always `"LocationNotFoundError"`.
    #[serde(rename = "_tag")]
    pub tag: String,
    pub message: String,
}

/// A structured prompt mention span (`Prompt.Mention`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptMention {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

/// A file referenced by the prompt (`PromptInput.FileAttachment`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptFileAttachment {
    pub uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mention: Option<PromptMention>,
}

/// An `@agent` mention sent with the prompt (`Prompt.AgentAttachment`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptAgentAttachment {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mention: Option<PromptMention>,
}

/// A skill mention sent with the prompt (`PromptInput.SkillAttachment`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptSkillAttachment {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mention: Option<PromptMention>,
}

/// Body of `POST /api/session/{sessionID}/prompt`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SessionPromptInput {
    pub text: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<PromptFileAttachment>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<PromptAgentAttachment>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<PromptSkillAttachment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<InboxDelivery>,
    /// Prompt metadata: displayText and comments for quotes and file comments.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
}

/// Body of `POST /api/session/{sessionID}/command`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SessionCommandInput {
    pub name: String,
    pub text: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<PromptFileAttachment>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<PromptAgentAttachment>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<PromptSkillAttachment>,
}

/// `Session.Revert`: the staged revert boundary on a session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RevertInfo {
    #[serde(rename = "messageID")]
    pub message_id: String,
    #[serde(default, rename = "partID")]
    pub part_id: Option<String>,
    #[serde(default)]
    pub snapshot: Option<String>,
    #[serde(default)]
    pub files: Vec<serde_json::Value>,
}

/// `GET /api/experimental/session/{sessionID}/export`'s 200 `data`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionExport {
    pub info: Session,
    pub messages: Vec<SessionMessage>,
}

/// One range of session statistics, in Unix milliseconds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionStatsRange {
    pub from: f64,
    pub to: f64,
}

/// `GET /api/experimental/session/stats`'s 200 `data`; fields the UI doesn't use are ignored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionStats {
    pub range: SessionStatsRange,
    #[serde(default)]
    pub sessions: u64,
    #[serde(default)]
    pub subagents: u64,
    #[serde(default)]
    pub prompts: u64,
    #[serde(default)]
    pub steps: u64,
    pub tokens: TokenUsage,
    pub cost: f64,
    #[serde(default, rename = "activeDays")]
    pub active_days: u64,
    #[serde(default)]
    pub streak: u64,
    #[serde(default)]
    pub activity: Vec<SessionStatsActivity>,
    #[serde(default)]
    pub models: Vec<SessionStatsModel>,
}

/// One day of session activity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionStatsActivity {
    pub date: String,
    #[serde(default)]
    pub steps: u64,
}

/// Per-model usage inside [`SessionStats`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionStatsModel {
    pub model: ModelRef,
    #[serde(default)]
    pub steps: u64,
    pub tokens: TokenUsage,
    pub cost: f64,
}

/// `GET /api/experimental/usage/limits`'s 200 `data` (`UsageLimits.Info`):
/// OpenCode Go allowance and Console budgets of the signed-in workspace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageLimitsInfo {
    pub workspace: UsageLimitsWorkspace,
    #[serde(default)]
    pub go: Option<UsageLimitsGo>,
    #[serde(default)]
    pub budgets: Vec<UsageLimitsBudget>,
}

/// The OpenCode Console workspace the usage limits belong to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageLimitsWorkspace {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(rename = "usageURL")]
    pub usage_url: String,
}

/// OpenCode Go allowance meters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageLimitsGo {
    pub rolling: UsageLimitsMeter,
    pub weekly: UsageLimitsMeter,
    pub monthly: UsageLimitsMeter,
}

/// One OpenCode Go allowance meter: percent used, whether it is exhausted, and reset time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageLimitsMeter {
    pub percent: f64,
    pub limited: bool,
    #[serde(rename = "resetsAt")]
    pub resets_at: f64,
}

/// One Console budget. Fields the UI doesn't use are still decoded so the response is validated.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageLimitsBudget {
    pub id: String,
    pub limit: f64,
    pub spent: f64,
    pub scope: String,
    pub per: String,
    pub coverage: String,
    #[serde(default)]
    pub models: Vec<UsageLimitsBudgetModel>,
    #[serde(default)]
    pub vendors: Vec<String>,
    #[serde(default, rename = "inputPriceAtLeast")]
    pub input_price_at_least: Option<f64>,
    #[serde(default)]
    pub picked: bool,
    #[serde(default)]
    pub shared: bool,
    #[serde(rename = "resetsAt")]
    pub resets_at: f64,
}

/// One model entry inside a Console budget.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageLimitsBudgetModel {
    #[serde(rename = "providerID")]
    pub provider_id: String,
    #[serde(rename = "modelID")]
    pub model_id: String,
    pub name: String,
    #[serde(default)]
    pub spent: Option<f64>,
}

/// One item of `GET /api/mcp`'s 200 `data` (`Mcp.Server`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServer {
    pub name: String,
    pub status: McpStatus,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default, rename = "integrationID")]
    pub integration_id: Option<String>,
}

/// Connection state of an MCP server (`Mcp.Status`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpStatus {
    pub status: String,
    #[serde(default)]
    pub error: Option<String>,
}

/// 404 body of session message operations: no message with that ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageNotFoundErrorEncoded {
    #[serde(rename = "_tag")]
    pub tag: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "messageID")]
    pub message_id: String,
    pub message: String,
}

/// 409 body of session operations while a run is active.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionBusyErrorEncoded {
    #[serde(rename = "_tag")]
    pub tag: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub message: String,
}

/// 409 body of compaction: a conflicting compaction is already pending.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictErrorEncoded {
    #[serde(rename = "_tag")]
    pub tag: String,
    pub message: String,
    #[serde(default)]
    pub resource: Option<String>,
}
/// How the server delivers a prompt sent while a session is running
/// (`Session.Inbox.Delivery`). Sending defaults to `Steer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum InboxDelivery {
    #[default]
    Steer,
    Queue,
}

impl InboxDelivery {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Steer => "steer",
            Self::Queue => "queue",
        }
    }
}

/// Creation time of a queued inbox item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct InboxTime {
    #[serde(default)]
    pub created: f64,
}

/// One item of `GET /api/session/{sessionID}/inbox` (`Session.Inbox.Info`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboxItem {
    pub id: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(default)]
    pub time: InboxTime,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub payload: serde_json::Value,
    #[serde(default)]
    pub delivery: Option<InboxDelivery>,
}

/// A pending permission request (`Permission.Request`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionRequest {
    pub id: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub action: String,
    #[serde(default)]
    pub resources: Vec<String>,
    #[serde(default)]
    pub save: Vec<String>,
    #[serde(default)]
    pub metadata: serde_json::Value,
    #[serde(default)]
    pub source: serde_json::Value,
    #[serde(default)]
    pub message: Option<String>,
}

/// One option of a form field (`Form.Option`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormOption {
    pub value: String,
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
}

/// Conditional visibility rule of a form field (`Form.When`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FormWhen {
    pub key: String,
    pub op: String,
    pub value: serde_json::Value,
}

/// One field of a form (`Form.Field`). All field kinds share this shape; unused fields are
/// ignored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FormField {
    pub key: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub required: Option<bool>,
    #[serde(default)]
    pub hidden: Option<bool>,
    #[serde(default)]
    pub options: Vec<FormOption>,
    #[serde(default)]
    pub custom: Option<bool>,
    #[serde(default)]
    pub default: serde_json::Value,
    #[serde(default)]
    pub placeholder: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub when: Vec<FormWhen>,
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default, rename = "minLength")]
    pub min_length: Option<usize>,
    #[serde(default, rename = "maxLength")]
    pub max_length: Option<usize>,
    #[serde(default)]
    pub pattern: Option<String>,
    #[serde(default)]
    pub minimum: Option<serde_json::Value>,
    #[serde(default)]
    pub maximum: Option<serde_json::Value>,
    #[serde(default, rename = "minItems")]
    pub min_items: Option<usize>,
    #[serde(default, rename = "maxItems")]
    pub max_items: Option<usize>,
}

/// A pending server form (`Form.Info`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FormInfo {
    pub id: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub title: String,
    #[serde(default)]
    pub metadata: serde_json::Value,
    #[serde(default)]
    pub fields: Vec<FormField>,
}
