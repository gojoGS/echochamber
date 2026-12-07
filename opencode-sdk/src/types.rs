//! Wire types for the operations this crate implements, transcribed from the server's
//! OpenAPI document (`GET /api/info`, `GET /api/project`, `GET /api/worktree`).

use serde::{Deserialize, Serialize};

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
