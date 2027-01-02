//! One connection pool per server. Operations so far: `GET /api/info`, `GET /api/project`,
//! `GET /api/worktree`, `GET /api/session` (including `/active`, `/{sessionID}` and context
//! usage), composer catalogs (`/api/command`, `/api/agent`, `/api/model`, `/api/provider`,
//! `/api/skill`, `/api/reference`, `/api/fs/list`, `/api/fs/find`, `/api/fs/read`), plus `POST` and `DELETE` for
//! sessions, prompts, commands, session selection and worktrees.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};

use base64::Engine as _;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::error::Error;
use crate::types::{
    AgentInfo, CommandInfo, ConflictErrorEncoded, CreateSessionInput, CreateWorktreeInput,
    FileSystemEntry, FileSystemKind, FileSystemList, InfoResponse, InvalidRequestErrorEncoded,
    LocationNotFoundErrorEncoded, McpServer, MessageKind, MessageNotFoundErrorEncoded,
    MessageOrder, ModelInfo, ModelRef, Project,
    FileDiffInfo, ProjectNotFoundErrorEncoded, ProviderInfo, ReferenceInfo, RevertInfo, Session,
    SessionActive, SessionBusyErrorEncoded, SessionCommandInput, SessionContextUsage, SessionExport,
    SessionMessage, SessionMessagesPage, SessionNotFoundErrorEncoded, SessionPromptInput,
    ServerEvent, SessionStats, SessionsPage, ShellInfo, ShellOutput, SkillInfo,
    FormInfo, InboxDelivery, InboxItem, PermissionRequest,
    UnauthorizedErrorEncoded, UsageLimitsInfo, VcsBase, VcsFileStatus, VcsInfo, VcsMode,
    VcsUntracked, Worktree, WorktreeErrorEncoded,
};

/// Message pages can be tens of MB for sessions with large tool outputs, above ureq's 10 MiB
/// `read_to_string` default.
const MAX_MESSAGE_RESPONSE_BODY_BYTES: u64 = 32 * 1024 * 1024;

/// Filters for `GET /api/session`.
#[derive(Debug, Clone, Default)]
pub struct SessionQuery {
    /// `project={projectID}`: sessions of one project, across its checkout and worktrees.
    pub project: Option<String>,
    /// `directory={path}`: sessions whose location directory is exactly this path.
    pub directory: Option<String>,
    /// `true` or `false` to filter by archive state; `None` includes both.
    pub archived: Option<bool>,
    /// Send `parentID=null`: only root sessions, no subagent children.
    pub roots_only: bool,
    /// Page size.
    pub limit: Option<u32>,
    /// Opaque cursor from a previous page's `cursor.next` or `cursor.previous`.
    pub cursor: Option<String>,
}

impl SessionQuery {
    fn apply(&self, params: &mut Vec<(&'static str, String)>) {
        if let Some(project) = &self.project {
            params.push(("project", project.clone()));
        }
        if let Some(directory) = &self.directory {
            params.push(("directory", directory.clone()));
        }
        if let Some(archived) = self.archived {
            params.push((
                "archived",
                if archived {
                    "true".to_owned()
                } else {
                    "false".to_owned()
                },
            ));
        }
        if self.roots_only {
            params.push(("parentID", "null".to_owned()));
        }
        if let Some(limit) = self.limit {
            params.push(("limit", limit.to_string()));
        }
        if let Some(cursor) = &self.cursor {
            params.push(("cursor", cursor.clone()));
        }
    }
}

/// Filters for `GET /api/session/{sessionID}/message`.
#[derive(Debug, Clone, Default)]
pub struct MessageQuery {
    /// Maximum number of messages in the page.
    pub limit: Option<u32>,
    /// Message order for the first page. Do not combine with `cursor`.
    pub order: Option<MessageOrder>,
    /// Opaque cursor from a previous page's `cursor.next` or `cursor.previous`.
    pub cursor: Option<String>,
    /// Only messages of this type. Pass the same type when following cursors.
    pub kind: Option<MessageKind>,
}

/// Blocking SSE reader for `GET /api/event`. Comments/heartbeats are skipped; each
/// `next_event` call returns the next JSON event, or `None` when the server closes the stream.
pub struct EventStream {
    reader: BufReader<ureq::BodyReader<'static>>,
}

impl EventStream {
    fn new(reader: ureq::BodyReader<'static>) -> Self {
        Self {
            reader: BufReader::new(reader),
        }
    }

    pub fn next_event(&mut self) -> Result<Option<ServerEvent>, Error> {
        let mut data = String::new();
        loop {
            let mut line = Vec::new();
            let read = self.reader.read_until(b'\n', &mut line).map_err(|error| {
                Error::Transport(ureq::Error::Io(error))
            })?;
            if read == 0 {
                return Ok(None);
            }
            let text = String::from_utf8_lossy(&line);
            let text = text.trim_end_matches(['\r', '\n']);
            if text.is_empty() {
                if data.is_empty() {
                    continue;
                }
                let event = serde_json::from_str::<ServerEvent>(data.trim_end())
                    .map_err(Error::Decode)?;
                return Ok(Some(event));
            }
            if text.starts_with(':') {
                continue;
            }
            if let Some(rest) = text.strip_prefix("data:") {
                let rest = rest.strip_prefix(' ').unwrap_or(rest);
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(rest);
            }
        }
    }
}

/// A client for one OpenCode server.
#[derive(Clone)]
pub struct OpencodeClient {
    base: String,
    auth: Option<String>,
    agent: ureq::Agent,
}

impl OpencodeClient {
    /// `host` is an address or hostname (`"127.0.0.1"`, `"localhost"`), not a URL.
    pub fn new(host: &str, port: u16) -> Self {
        Self::build(host, port, None)
    }

    /// The same client, sending the server's password as HTTP Basic auth
    /// (`opencode:<password>`), which is what OpenCode's own clients do.
    pub fn new_with_password(host: &str, port: u16, password: &str) -> Self {
        Self::build(host, port, Some(password))
    }

    fn build(host: &str, port: u16, password: Option<&str>) -> Self {
        let auth = password.map(|p| {
            format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(format!("opencode:{p}"))
            )
        });
        Self {
            base: format!("http://{host}:{port}"),
            auth,
            // Read 4xx bodies ourselves: the typed errors are part of the result.
            agent: ureq::Agent::config_builder()
                .http_status_as_error(false)
                .build()
                .into(),
        }
    }

    /// `GET /api/info`: 200 as [`InfoResponse`], 400 and 401 as [`Error`] variants.
    pub fn server_info(&self) -> Result<InfoResponse, Error> {
        let mut request = self.agent.get(format!("{}/api/info", self.base));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request.call().map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            200 => serde_json::from_str::<InfoResponse>(&body).map_err(Error::Decode),
            400 => Err(Error::InvalidRequestError(
                serde_json::from_str::<InvalidRequestErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `GET /api/event`: open the global SSE event stream. The caller reads events until the
    /// stream ends; the server sends `server.connected` first and then events/heartbeats.
    pub fn event_stream(&self) -> Result<EventStream, Error> {
        self.event_stream_types(&[])
    }

    /// Like [`event_stream`](Self::event_stream), but asks the server to send only `types`
    /// (plus the initial `server.connected` event). Repeated `types=` query parameters are used.
    pub fn event_stream_types(&self, types: &[&str]) -> Result<EventStream, Error> {
        let mut request = self.agent.get(format!("{}/api/event", self.base));
        for kind in types {
            request = request.query("types", *kind);
        }
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request.call().map_err(Error::Transport)?;
        let status = response.status().as_u16();
        if status != 200 {
            let body = response
                .body_mut()
                .read_to_string()
                .map_err(Error::Transport)?;
            return match status {
                400 => Err(Error::InvalidRequestError(
                    serde_json::from_str::<InvalidRequestErrorEncoded>(&body)
                        .map_err(Error::Decode)?,
                )),
                401 => Err(Error::UnauthorizedError(
                    serde_json::from_str::<UnauthorizedErrorEncoded>(&body)
                        .map_err(Error::Decode)?,
                )),
                status => Err(Error::UnexpectedStatus { status, body }),
            };
        }
        let (_, body) = response.into_parts();
        Ok(EventStream::new(body.into_reader()))
    }

    /// `GET /api/project`: known projects, archived ones excluded. 400 and 401 as [`Error`].
    pub fn project_list(&self) -> Result<Vec<Project>, Error> {
        self.fetch_projects(false)
    }

    fn fetch_projects(&self, include_archived: bool) -> Result<Vec<Project>, Error> {
        let mut request = self.agent.get(format!("{}/api/project", self.base));
        if include_archived {
            request = request.query("archived", "true");
        }
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request.call().map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            200 => serde_json::from_str::<Vec<Project>>(&body).map_err(Error::Decode),
            400 => Err(Error::InvalidRequestError(
                serde_json::from_str::<InvalidRequestErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `GET /api/worktree?projectID=…`: the project's saved worktree inventory. When
    /// `include_canonical` is false, the project's canonical checkout is left out (read from
    /// `GET /api/project?archived=true`). 400 and 401 as [`Error`].
    pub fn worktree_list(
        &self,
        project_id: &str,
        include_canonical: bool,
    ) -> Result<Vec<Worktree>, Error> {
        let mut request = self
            .agent
            .get(format!("{}/api/worktree", self.base))
            .query("projectID", project_id);
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request.call().map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            200 => {
                let mut worktrees =
                    serde_json::from_str::<Vec<Worktree>>(&body).map_err(Error::Decode)?;
                if !include_canonical
                    && let Some(canonical) = self
                        .fetch_projects(true)?
                        .into_iter()
                        .find(|project| project.id == project_id)
                        .map(|project| project.canonical)
                {
                    worktrees.retain(|worktree| worktree.directory != canonical);
                }
                Ok(worktrees)
            }
            400 => Err(Error::InvalidRequestError(
                serde_json::from_str::<InvalidRequestErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `POST /api/worktree`: creates a worktree from the project's canonical configuration and
    /// runs its setup script. The 200 body only carries the directory, so `strategy` is `None`.
    /// 400 is [`Error::Worktree`] or [`Error::InvalidRequestError`]; 404 is
    /// [`Error::ProjectNotFound`].
    pub fn worktree_create(&self, input: &CreateWorktreeInput) -> Result<Worktree, Error> {
        let payload = CreateWorktreeBody {
            project_id: &input.project_id,
            from: input.from.as_deref(),
            branch: input.branch.as_deref(),
            directory: input.directory.as_deref(),
            name: input.name.as_deref(),
        };
        let mut request = self.agent.post(format!("{}/api/worktree", self.base));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request.send_json(&payload).map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            200 => serde_json::from_str::<Worktree>(&body).map_err(Error::Decode),
            400 => Err(decode_worktree_bad_request(&body)),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            404 => Err(Error::ProjectNotFound(
                serde_json::from_str::<ProjectNotFoundErrorEncoded>(&body)
                    .map_err(Error::Decode)?,
            )),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `DELETE /api/worktree` with `{projectID, directory, force}`: removes the saved worktree
    /// entry. 204 becomes `()`. 400 carries [`Error::Worktree`] with `data.force_required`, so
    /// a rejected removal can be retried with `force`. 404 is [`Error::ProjectNotFound`].
    pub fn worktree_remove(
        &self,
        project_id: &str,
        directory: &str,
        force: bool,
    ) -> Result<(), Error> {
        #[derive(Serialize)]
        struct RemoveInput<'a> {
            #[serde(rename = "projectID")]
            project_id: &'a str,
            directory: &'a str,
            force: bool,
        }

        let input = RemoveInput {
            project_id,
            directory,
            force,
        };
        let mut request = self.agent.delete(format!("{}/api/worktree", self.base));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request
            // `DELETE` carries a body, which the HTTP spec discourages; ureq needs the escape
            // hatch to send it.
            .force_send_body()
            .send_json(&input)
            .map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            204 => Ok(()),
            400 => Err(decode_worktree_bad_request(&body)),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            404 => Err(Error::ProjectNotFound(
                serde_json::from_str::<ProjectNotFoundErrorEncoded>(&body)
                    .map_err(Error::Decode)?,
            )),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `GET /api/vcs?location[directory]=…`: provider and current/default branch info.
    pub fn vcs_get(&self, directory: Option<&str>) -> Result<VcsInfo, Error> {
        let envelope: DataEnvelope<VcsInfo> =
            self.get_api("/api/vcs", &location_params(directory))?;
        Ok(envelope.data)
    }

    /// `GET /api/vcs/base?location[directory]=…`: inferred review base, or `None` when the
    /// repository has no usable base metadata.
    pub fn vcs_base(&self, directory: Option<&str>) -> Result<Option<VcsBase>, Error> {
        let envelope: DataEnvelope<Option<VcsBase>> =
            self.get_api("/api/vcs/base", &location_params(directory))?;
        Ok(envelope.data)
    }

    /// `GET /api/vcs/status?location[directory]=…`: uncommitted working-copy changes.
    pub fn vcs_status(&self, directory: Option<&str>) -> Result<Vec<VcsFileStatus>, Error> {
        let envelope: DataEnvelope<Vec<VcsFileStatus>> =
            self.get_api("/api/vcs/status", &location_params(directory))?;
        Ok(envelope.data)
    }

    /// `GET /api/vcs/branch?location[directory]=…`: local and remote branch names.
    pub fn vcs_branches(
        &self,
        directory: Option<&str>,
        search: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<String>, Error> {
        let mut params = location_params(directory);
        if let Some(search) = search {
            params.push(("search", search.to_owned()));
        }
        if let Some(limit) = limit {
            params.push(("limit", limit.to_string()));
        }
        let envelope: DataEnvelope<Vec<String>> = self.get_api("/api/vcs/branch", &params)?;
        Ok(envelope.data)
    }

    /// `GET /api/vcs/diff?location[directory]=…&mode=…`: per-file diffs. `base` overrides the
    /// comparison without saving it.
    pub fn vcs_diff(
        &self,
        directory: Option<&str>,
        mode: VcsMode,
        base: Option<&str>,
        context: Option<&str>,
        untracked: Option<VcsUntracked>,
    ) -> Result<Vec<FileDiffInfo>, Error> {
        let mut params = location_params(directory);
        params.push(("mode", mode.as_query().to_owned()));
        if let Some(base) = base {
            params.push(("base", base.to_owned()));
        }
        if let Some(context) = context {
            params.push(("context", context.to_owned()));
        }
        if let Some(untracked) = untracked {
            params.push(("untracked", untracked.as_query().to_owned()));
        }
        let envelope: DataEnvelope<Vec<FileDiffInfo>> = self.get_api("/api/vcs/diff", &params)?;
        Ok(envelope.data)
    }

    /// `POST /api/shell`: spawn one non-interactive shell command for a location.
    pub fn shell_create(
        &self,
        directory: Option<&str>,
        command: &str,
        cwd: Option<&str>,
        timeout_ms: Option<u64>,
        metadata: Option<serde_json::Value>,
    ) -> Result<ShellInfo, Error> {
        #[derive(Serialize)]
        struct ShellInput<'a> {
            command: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            cwd: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            timeout: Option<u64>,
            #[serde(skip_serializing_if = "Option::is_none")]
            metadata: Option<serde_json::Value>,
        }

        let input = ShellInput {
            command,
            cwd,
            timeout: timeout_ms,
            metadata,
        };
        let mut request = self.agent.post(format!("{}/api/shell", self.base));
        for (key, value) in location_params(directory) {
            request = request.query(key, value);
        }
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request.send_json(&input).map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            200 => serde_json::from_str::<DataEnvelope<ShellInfo>>(&body)
                .map(|envelope| envelope.data)
                .map_err(Error::Decode),
            400 => Err(Error::InvalidRequestError(
                serde_json::from_str::<InvalidRequestErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `GET /api/shell/{id}`: status and exit code for one shell command.
    pub fn shell_get(&self, directory: Option<&str>, id: &str) -> Result<ShellInfo, Error> {
        let envelope: DataEnvelope<ShellInfo> = self.get_api(
            &format!("/api/shell/{}", encode_uri_path(id)),
            &location_params(directory),
        )?;
        Ok(envelope.data)
    }

    /// `GET /api/shell/{id}/output`: captured combined output from byte 0 (the default page).
    pub fn shell_output(&self, directory: Option<&str>, id: &str) -> Result<ShellOutput, Error> {
        let envelope: DataEnvelope<ShellOutput> = self.get_api(
            &format!("/api/shell/{}/output", encode_uri_path(id)),
            &location_params(directory),
        )?;
        Ok(envelope.data)
    }

    /// `DELETE /api/shell/{id}`: terminate and remove a shell command and its output.
    pub fn shell_remove(&self, directory: Option<&str>, id: &str) -> Result<(), Error> {
        let mut request = self
            .agent
            .delete(format!("{}/api/shell/{}", self.base, encode_uri_path(id)));
        for (key, value) in location_params(directory) {
            request = request.query(key, value);
        }
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request.call().map_err(Error::Transport)?;
        let status = response.status().as_u16();
        if status == 204 {
            return Ok(());
        }
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            400 => Err(Error::InvalidRequestError(
                serde_json::from_str::<InvalidRequestErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `session.list`, following `cursor.next` until the last page. [`session_list`] is the same
    /// operation bounded to one page.
    pub fn session_list_all(&self, query: &SessionQuery) -> Result<Vec<Session>, Error> {
        let mut params = Vec::new();
        query.apply(&mut params);
        if query.limit.is_none() {
            params.push(("limit", "100".to_owned()));
        }
        if query.cursor.is_none() {
            params.push(("order", "desc".to_owned()));
        }
        self.collect_sessions(params)
    }

    /// One page of `session.list`. Continue with `query.cursor`, or use [`session_list_all`] to
    /// follow the cursors automatically.
    pub fn session_list(&self, query: &SessionQuery) -> Result<SessionsPage, Error> {
        let mut params = Vec::new();
        query.apply(&mut params);
        self.request_sessions_page(params)
    }

    /// `GET /api/session/active` (`session.active`): the sessions running in this server process,
    /// keyed by session ID. Sessions missing from the map are idle. Takes no filters, so
    /// narrowing to a project or directory is done by intersecting with [`session_list`].
    pub fn session_active(&self) -> Result<HashMap<String, SessionActive>, Error> {
        #[derive(Deserialize)]
        struct ActiveSessions {
            data: HashMap<String, SessionActive>,
        }

        let mut request = self.agent.get(format!("{}/api/session/active", self.base));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request.call().map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            200 => serde_json::from_str::<ActiveSessions>(&body)
                .map(|active| active.data)
                .map_err(Error::Decode),
            400 => Err(Error::InvalidRequestError(
                serde_json::from_str::<InvalidRequestErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `GET /api/session/{sessionID}` (`session.get`): one session by ID. 404 is
    /// [`Error::SessionNotFound`].
    pub fn session_get(&self, session_id: &str) -> Result<Session, Error> {
        #[derive(Deserialize)]
        struct GotSession {
            data: Session,
        }

        let mut request = self
            .agent
            .get(format!("{}/api/session/{session_id}", self.base));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request.call().map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            200 => serde_json::from_str::<GotSession>(&body)
                .map(|got| got.data)
                .map_err(Error::Decode),
            400 => Err(Error::InvalidRequestError(
                serde_json::from_str::<InvalidRequestErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            404 => Err(Error::SessionNotFound(
                serde_json::from_str::<SessionNotFoundErrorEncoded>(&body)
                    .map_err(Error::Decode)?,
            )),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `GET /api/experimental/session/{sessionID}/context/usage`
    /// (`experimental.session.contextUsage`): token usage against the context window. 404 is
    /// [`Error::SessionNotFound`].
    pub fn session_context_usage(&self, session_id: &str) -> Result<SessionContextUsage, Error> {
        #[derive(Deserialize)]
        struct GotContextUsage {
            data: SessionContextUsage,
        }

        let mut request = self.agent.get(format!(
            "{}/api/experimental/session/{session_id}/context/usage",
            self.base
        ));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request.call().map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            200 => serde_json::from_str::<GotContextUsage>(&body)
                .map(|got| got.data)
                .map_err(Error::Decode),
            400 => Err(Error::InvalidRequestError(
                serde_json::from_str::<InvalidRequestErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            404 => Err(Error::SessionNotFound(
                serde_json::from_str::<SessionNotFoundErrorEncoded>(&body)
                    .map_err(Error::Decode)?,
            )),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// One page of `GET /api/session/{sessionID}/message` (`session.message.list`).
    pub fn session_messages_page(
        &self,
        session_id: &str,
        query: &MessageQuery,
    ) -> Result<SessionMessagesPage, Error> {
        let mut request = self
            .agent
            .get(format!("{}/api/session/{session_id}/message", self.base));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        if let Some(limit) = query.limit {
            request = request.query("limit", limit.to_string());
        }
        if let Some(order) = query.order {
            request = request.query("order", order.as_query());
        }
        if let Some(cursor) = &query.cursor {
            request = request.query("cursor", cursor);
        }
        if let Some(kind) = query.kind.and_then(MessageKind::as_query) {
            request = request.query("type", kind);
        }
        let mut response = request.call().map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_MESSAGE_RESPONSE_BODY_BYTES)
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            200 => serde_json::from_str::<SessionMessagesPage>(&body).map_err(Error::Decode),
            400 => Err(Error::InvalidRequestError(
                serde_json::from_str::<InvalidRequestErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            404 => Err(Error::SessionNotFound(
                serde_json::from_str::<SessionNotFoundErrorEncoded>(&body)
                    .map_err(Error::Decode)?,
            )),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `GET /api/session/{sessionID}/message/{messageID}` (`session.message.get`): one message.
    pub fn session_message_get(
        &self,
        session_id: &str,
        message_id: &str,
    ) -> Result<SessionMessage, Error> {
        #[derive(Deserialize)]
        struct MessageEnvelope {
            data: SessionMessage,
        }

        let envelope: MessageEnvelope = self.get_api_with_limit(
            &format!("/api/session/{session_id}/message/{message_id}"),
            &[],
            Some(MAX_MESSAGE_RESPONSE_BODY_BYTES),
        )?;
        Ok(envelope.data)
    }

    /// `GET /api/session/{sessionID}/message` (`session.message.list`): all messages, paged
    /// backwards from the newest, returned oldest first so they can be appended to a transcript.
    pub fn session_messages(&self, session_id: &str) -> Result<Vec<SessionMessage>, Error> {
        let mut messages = Vec::new();
        let mut page = self.session_messages_page(
            session_id,
            &MessageQuery {
                limit: Some(50),
                order: Some(MessageOrder::Desc),
                ..Default::default()
            },
        )?;
        loop {
            messages.extend(page.data);
            let Some(next) = page.cursor.next.filter(|next| !next.is_empty()) else {
                break;
            };
            page = self.session_messages_page(
                session_id,
                &MessageQuery {
                    limit: Some(50),
                    cursor: Some(next),
                    ..Default::default()
                },
            )?;
        }
        messages.reverse();
        Ok(messages)
    }

    /// `POST /api/session/{sessionID}/prompt` (`session.prompt`): queues a user message and
    /// starts the agent. Returns once queued, not when the agent finishes.
    pub fn session_prompt(
        &self,
        session_id: &str,
        input: &SessionPromptInput,
    ) -> Result<(), Error> {
        self.post_session_input(&format!("/api/session/{session_id}/prompt"), input, 200)
    }

    /// `POST /api/session/{sessionID}/command` (`session.command`): runs a named command in the
    /// session. Returns once queued (204).
    pub fn session_command(
        &self,
        session_id: &str,
        input: &SessionCommandInput,
    ) -> Result<(), Error> {
        self.post_session_input(&format!("/api/session/{session_id}/command"), input, 204)
    }

    /// `POST /api/session/{sessionID}/agent` (`session.switchAgent`): changes the agent the
    /// session uses from its next model call on. Returns 204.
    pub fn session_switch_agent(&self, session_id: &str, agent: &str) -> Result<(), Error> {
        #[derive(Serialize)]
        struct Body<'a> {
            agent: &'a str,
        }

        self.post_session_input(
            &format!("/api/session/{session_id}/agent"),
            &Body { agent },
            204,
        )
    }

    /// `POST /api/session/{sessionID}/model` (`session.switchModel`): changes the model and
    /// optional thinking variant the session uses from its next model call on. Returns 204.
    pub fn session_switch_model(&self, session_id: &str, model: &ModelRef) -> Result<(), Error> {
        #[derive(Serialize)]
        struct Body<'a> {
            model: &'a ModelRef,
        }

        self.post_session_input(
            &format!("/api/session/{session_id}/model"),
            &Body { model },
            204,
        )
    }

    /// `POST /api/session/{sessionID}/view` (`session.view`): marks the idle transition observed
    /// by the viewer as viewed. Returns 204.
    pub fn session_view(&self, session_id: &str, idle: f64) -> Result<(), Error> {
        #[derive(Serialize)]
        struct Body {
            idle: f64,
        }

        self.post_session_input(
            &format!("/api/session/{session_id}/view"),
            &Body { idle },
            204,
        )
    }

    /// `POST /api/session/{sessionID}/interrupt` (`session.interrupt`): interrupts a running
    /// execution. Returns whether an active execution owned by this process was interrupted.
    pub fn session_interrupt(&self, session_id: &str) -> Result<bool, Error> {
        self.session_interrupt_with_resume(session_id, false)
    }

    /// `POST /api/session/{sessionID}/interrupt?resume=true` (`session.interrupt`): interrupts a
    /// running execution and lets pending control work continue once it settles.
    pub fn session_interrupt_with_resume(&self, session_id: &str, resume: bool) -> Result<bool, Error> {
        #[derive(Deserialize)]
        struct Response {
            interrupted: bool,
        }

        let mut request = self
            .agent
            .post(format!("{}/api/session/{session_id}/interrupt", self.base));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        if resume {
            request = request.query("resume", "true");
        }
        let mut response = request
            .send_json(serde_json::json!({}))
            .map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            200 => serde_json::from_str::<Response>(&body)
                .map(|response| response.interrupted)
                .map_err(Error::Decode),
            400 => Err(decode_invalid_request(&body)),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            404 => Err(decode_not_found(&body, status)),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `POST /api/experimental/session/{sessionID}/wait` (`experimental.session.wait`): waits
    /// until this server process owns no active execution for the session. Returns 204.
    pub fn session_wait(&self, session_id: &str) -> Result<(), Error> {
        let mut request = self.agent.post(format!(
            "{}/api/experimental/session/{session_id}/wait",
            self.base
        ));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request
            .send_json(serde_json::json!({}))
            .map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            204 => Ok(()),
            400 => Err(decode_invalid_request(&body)),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            404 => Err(decode_not_found(&body, status)),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `POST /api/session/{sessionID}/move` (`session.move`): moves the session to `directory`.
    /// Returns 204.
    pub fn session_move(&self, session_id: &str, directory: &str) -> Result<(), Error> {
        #[derive(Serialize)]
        struct Body<'a> {
            directory: &'a str,
        }

        let mut request = self
            .agent
            .post(format!("{}/api/session/{session_id}/move", self.base));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request
            .send_json(&Body { directory })
            .map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            204 => Ok(()),
            400 => Err(decode_invalid_request(&body)),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            404 => Err(decode_not_found(&body, status)),
            409 => Err(decode_conflict(&body)),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    fn post_session_input<B: Serialize>(
        &self,
        path: &str,
        input: &B,
        success: u16,
    ) -> Result<(), Error> {
        let mut request = self.agent.post(format!("{}{}", self.base, path));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request.send_json(input).map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        if status == success {
            return Ok(());
        }
        match status {
            400 => Err(Error::InvalidRequestError(
                serde_json::from_str::<InvalidRequestErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            404 => match serde_json::from_str::<SessionNotFoundErrorEncoded>(&body) {
                Ok(error) => Err(Error::SessionNotFound(error)),
                Err(_) => Err(Error::UnexpectedStatus { status, body }),
            },
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `GET /api/command`: commands registered for `directory` (or the server's default).
    pub fn command_list(&self, directory: Option<&str>) -> Result<Vec<CommandInfo>, Error> {
        let params = location_params(directory);
        self.get_list("/api/command", &params)
    }

    /// `GET /api/agent`: agents registered for `directory` (or the server's default).
    pub fn agent_list(&self, directory: Option<&str>) -> Result<Vec<AgentInfo>, Error> {
        let params = location_params(directory);
        self.get_list("/api/agent", &params)
    }

    /// `GET /api/model`: chat models available for `directory` (or the server's default).
    pub fn model_list(&self, directory: Option<&str>) -> Result<Vec<ModelInfo>, Error> {
        let params = location_params(directory);
        self.get_list("/api/model", &params)
    }

    /// `GET /api/model/default`: the model used when a session has no explicit selection.
    pub fn model_default(&self, directory: Option<&str>) -> Result<Option<ModelInfo>, Error> {
        #[derive(Deserialize)]
        struct DefaultModelEnvelope {
            data: Option<ModelInfo>,
        }

        let envelope: DefaultModelEnvelope =
            self.get_api("/api/model/default", &location_params(directory))?;
        Ok(envelope.data)
    }

    /// `GET /api/provider`: active providers available for `directory`.
    pub fn provider_list(&self, directory: Option<&str>) -> Result<Vec<ProviderInfo>, Error> {
        let params = location_params(directory);
        self.get_list("/api/provider", &params)
    }

    /// `GET /api/skill`: skills registered for `directory` (or the server's default).
    pub fn skill_list(&self, directory: Option<&str>) -> Result<Vec<SkillInfo>, Error> {
        let params = location_params(directory);
        self.get_list("/api/skill", &params)
    }

    /// `GET /api/reference`: named references configured for `directory`.
    pub fn reference_list(&self, directory: Option<&str>) -> Result<Vec<ReferenceInfo>, Error> {
        let params = location_params(directory);
        self.get_list("/api/reference", &params)
    }

    /// `GET /api/fs/read/{path}`: read a file relative to `directory`, or an absolute path under
    /// it. The server streams the raw bytes.
    pub fn fs_read(&self, path: &str, directory: Option<&str>) -> Result<Vec<u8>, Error> {
        let mut request = self.agent.get(format!(
            "{}/api/fs/read/{}",
            self.base,
            encode_uri_path(path)
        ));
        if let Some(directory) = directory {
            request = request.query("location[directory]", directory);
        }
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request.call().map_err(Error::Transport)?;
        let status = response.status().as_u16();
        if status == 200 {
            return response
                .body_mut()
                .with_config()
                .limit(20 * 1024 * 1024)
                .read_to_vec()
                .map_err(Error::Transport);
        }
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            400 => Err(Error::InvalidRequestError(
                serde_json::from_str(&body).map_err(Error::Decode)?,
            )),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str(&body).map_err(Error::Decode)?,
            )),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `GET /api/fs/list`: direct children of `path` (absolute or relative to `location`).
    /// Entry paths stay relative to the resolved location directory. 400 is
    /// [`Error::InvalidRequestError`], 401 is [`Error::UnauthorizedError`], and 404 is
    /// [`Error::LocationNotFound`].
    pub fn fs_list(
        &self,
        directory: Option<&str>,
        path: Option<&str>,
    ) -> Result<FileSystemList, Error> {
        let mut params = location_params(directory);
        if let Some(path) = path {
            params.push(("path", path.to_owned()));
        }
        let mut request = self.agent.get(format!("{}/api/fs/list", self.base));
        for (key, value) in params {
            request = request.query(key, value);
        }
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request.call().map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            200 => serde_json::from_str::<FileSystemList>(&body).map_err(Error::Decode),
            400 => Err(decode_invalid_request(&body)),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            404 => match serde_json::from_str::<LocationNotFoundErrorEncoded>(&body) {
                Ok(error) if error.tag == "LocationNotFoundError" => {
                    Err(Error::LocationNotFound(error))
                }
                _ => Err(Error::UnexpectedStatus { status, body }),
            },
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `GET /api/fs/find`: recursively searched filesystem entries relative to `directory`.
    pub fn fs_find(
        &self,
        directory: Option<&str>,
        query: &str,
        kind: Option<FileSystemKind>,
        limit: Option<u32>,
    ) -> Result<Vec<FileSystemEntry>, Error> {
        let mut params = location_params(directory);
        params.push(("query", query.to_owned()));
        if let Some(kind) = kind {
            params.push((
                "type",
                match kind {
                    FileSystemKind::File => "file",
                    FileSystemKind::Directory => "directory",
                }
                .to_owned(),
            ));
        }
        if let Some(limit) = limit {
            params.push(("limit", limit.to_string()));
        }
        self.get_list("/api/fs/find", &params)
    }

    fn get_list<T: DeserializeOwned>(
        &self,
        path: &str,
        params: &[(&str, String)],
    ) -> Result<Vec<T>, Error> {
        let envelope: ListEnvelope<T> = self.get_api(path, params)?;
        Ok(envelope.data)
    }

    fn get_api<T: DeserializeOwned>(
        &self,
        path: &str,
        params: &[(&str, String)],
    ) -> Result<T, Error> {
        self.get_api_with_limit(path, params, None)
    }

    fn get_api_with_limit<T: DeserializeOwned>(
        &self,
        path: &str,
        params: &[(&str, String)],
        max_body_bytes: Option<u64>,
    ) -> Result<T, Error> {
        let mut request = self.agent.get(format!("{}{}", self.base, path));
        for (key, value) in params {
            request = request.query(*key, value);
        }
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request.call().map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = match max_body_bytes {
            Some(limit) => response
                .body_mut()
                .with_config()
                .limit(limit)
                .read_to_string(),
            None => response.body_mut().read_to_string(),
        }
        .map_err(Error::Transport)?;
        match status {
            200 => serde_json::from_str(&body).map_err(Error::Decode),
            400 => Err(Error::InvalidRequestError(
                serde_json::from_str::<InvalidRequestErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `POST /api/session`: creates a session at `input.directory` (or the server's working
    /// directory). Returns the created `Session`; passing `id` makes repeats return the same
    /// session. 400 is [`Error::InvalidRequestError`]; 404 is [`Error::SessionNotFound`]
    /// (unknown `parent_id`).
    pub fn session_create(&self, input: &CreateSessionInput) -> Result<Session, Error> {
        #[derive(Deserialize)]
        struct CreatedSession {
            data: Session,
        }

        let payload = CreateSessionBody {
            id: input.id.as_deref(),
            parent_id: input.parent_id.as_deref(),
            title: input.title.as_deref(),
            agent: input.agent.as_deref(),
            model: input.model.as_ref(),
            location: input
                .directory
                .as_deref()
                .map(|directory| LocationRef { directory }),
            metadata: input.metadata.as_ref(),
        };
        let mut request = self.agent.post(format!("{}/api/session", self.base));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request.send_json(&payload).map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            200 => serde_json::from_str::<CreatedSession>(&body)
                .map(|created| created.data)
                .map_err(Error::Decode),
            400 => Err(Error::InvalidRequestError(
                serde_json::from_str::<InvalidRequestErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            404 => Err(Error::SessionNotFound(
                serde_json::from_str::<SessionNotFoundErrorEncoded>(&body)
                    .map_err(Error::Decode)?,
            )),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `DELETE /api/session/{sessionID}`: deletes the session and its child sessions. 204
    /// becomes `()`. 404 is [`Error::SessionNotFound`].
    pub fn session_remove(&self, session_id: &str) -> Result<(), Error> {
        let mut request = self
            .agent
            .delete(format!("{}/api/session/{session_id}", self.base));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request.call().map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            204 => Ok(()),
            400 => Err(Error::InvalidRequestError(
                serde_json::from_str::<InvalidRequestErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            404 => Err(Error::SessionNotFound(
                serde_json::from_str::<SessionNotFoundErrorEncoded>(&body)
                    .map_err(Error::Decode)?,
            )),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `PATCH /api/session/{sessionID}` (`session.update`): renames the session. An empty title
    /// asks the server to generate one. 204 becomes `()`.
    pub fn session_update_title(&self, session_id: &str, title: &str) -> Result<(), Error> {
        #[derive(Serialize)]
        struct Body<'a> {
            title: &'a str,
        }

        let mut request = self
            .agent
            .patch(format!("{}/api/session/{session_id}", self.base));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request
            .send_json(&Body { title })
            .map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            204 => Ok(()),
            400 => Err(Error::InvalidRequestError(
                serde_json::from_str::<InvalidRequestErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            404 => Err(decode_not_found(&body, status)),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `PATCH /api/session/{sessionID}` (`session.update`): archives or restores the session.
    /// 204 becomes `()`.
    pub fn session_update_archived(
        &self,
        session_id: &str,
        archived: bool,
    ) -> Result<(), Error> {
        #[derive(Serialize)]
        struct Body {
            archived: bool,
        }

        let mut request = self
            .agent
            .patch(format!("{}/api/session/{session_id}", self.base));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request
            .send_json(&Body { archived })
            .map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            204 => Ok(()),
            400 => Err(Error::InvalidRequestError(
                serde_json::from_str::<InvalidRequestErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            404 => Err(decode_not_found(&body, status)),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `POST /api/session/{sessionID}/fork` (`session.fork`): creates a child session with the
    /// parent's history before `before`, or the full history when `before` is `None`.
    pub fn session_fork(&self, session_id: &str, before: Option<&str>) -> Result<Session, Error> {
        #[derive(Deserialize)]
        struct ForkedSession {
            data: Session,
        }

        #[derive(Serialize)]
        struct Body<'a> {
            before: Option<&'a str>,
        }

        let mut request = self
            .agent
            .post(format!("{}/api/session/{session_id}/fork", self.base));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request
            .send_json(&Body { before })
            .map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            200 => serde_json::from_str::<ForkedSession>(&body)
                .map(|forked| forked.data)
                .map_err(Error::Decode),
            400 => Err(decode_invalid_request(&body)),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            404 => Err(decode_not_found(&body, status)),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `POST /api/session/{sessionID}/revert/stage` (`session.revert.stage`): stages a reversible
    /// revert boundary at `message_id`. Returns the staged revert state.
    pub fn session_revert_stage(
        &self,
        session_id: &str,
        message_id: &str,
        files: Option<bool>,
    ) -> Result<RevertInfo, Error> {
        #[derive(Deserialize)]
        struct StagedRevert {
            data: RevertInfo,
        }

        #[derive(Serialize)]
        struct Body<'a> {
            #[serde(rename = "messageID")]
            message_id: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            files: Option<bool>,
        }

        let mut request = self.agent.post(format!(
            "{}/api/session/{session_id}/revert/stage",
            self.base
        ));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request
            .send_json(&Body { message_id, files })
            .map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            200 => serde_json::from_str::<StagedRevert>(&body)
                .map(|staged| staged.data)
                .map_err(Error::Decode),
            400 => Err(decode_invalid_request(&body)),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            404 => Err(decode_not_found(&body, status)),
            409 => Err(decode_busy(&body)),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `DELETE /api/session/{sessionID}/revert` (`session.revert.clear`): clears a staged revert.
    pub fn session_revert_clear(&self, session_id: &str) -> Result<(), Error> {
        let mut request = self
            .agent
            .delete(format!("{}/api/session/{session_id}/revert", self.base));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request.call().map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            204 => Ok(()),
            400 => Err(decode_invalid_request(&body)),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            404 => Err(decode_not_found(&body, status)),
            409 => Err(decode_busy(&body)),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `POST /api/session/{sessionID}/revert/commit` (`session.revert.commit`): commits the
    /// staged revert and drops the reverted messages.
    pub fn session_revert_commit(&self, session_id: &str) -> Result<(), Error> {
        let mut request = self.agent.post(format!(
            "{}/api/session/{session_id}/revert/commit",
            self.base
        ));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request
            .send_json(&serde_json::json!({}))
            .map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            204 => Ok(()),
            400 => Err(decode_invalid_request(&body)),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            404 => Err(decode_not_found(&body, status)),
            409 => Err(decode_busy(&body)),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `POST /api/session/{sessionID}/compact` (`session.compact`): queues a summary of the
    /// session's history. Returns once queued (200).
    pub fn session_compact(&self, session_id: &str) -> Result<(), Error> {
        let mut request = self
            .agent
            .post(format!("{}/api/session/{session_id}/compact", self.base));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request
            .send_json(&serde_json::json!({}))
            .map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            200 => Ok(()),
            400 => Err(decode_invalid_request(&body)),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            404 => Err(decode_not_found(&body, status)),
            409 => Err(decode_conflict(&body)),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `GET /api/experimental/session/{sessionID}/export`
    /// (`experimental.session.export`): the complete projected session transcript.
    pub fn session_export(&self, session_id: &str) -> Result<SessionExport, Error> {
        #[derive(Deserialize)]
        struct ExportEnvelope {
            data: SessionExport,
        }

        let mut request = self.agent.get(format!(
            "{}/api/experimental/session/{session_id}/export",
            self.base
        ));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request.call().map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            200 => serde_json::from_str::<ExportEnvelope>(&body)
                .map(|export| export.data)
                .map_err(Error::Decode),
            400 => Err(decode_invalid_request(&body)),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            404 => Err(decode_not_found(&body, status)),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }

    /// `GET /api/experimental/session/stats` (`experimental.session.stats`): aggregated usage
    /// statistics, optionally narrowed to one project.
    pub fn session_stats(&self, project: Option<&str>) -> Result<SessionStats, Error> {
        #[derive(Deserialize)]
        struct StatsEnvelope {
            data: SessionStats,
        }

        let mut params = Vec::new();
        if let Some(project) = project {
            params.push(("project", project.to_owned()));
        }
        params.push(("tools", "none".to_owned()));
        let envelope: StatsEnvelope = self.get_api("/api/experimental/session/stats", &params)?;
        Ok(envelope.data)
    }

    /// `GET /api/experimental/usage/limits` (`experimental.usage.limits`): OpenCode Go
    /// allowance and Console budgets for the signed-in workspace, or `None` when the location
    /// isn't signed in.
    pub fn usage_limits(&self, directory: Option<&str>) -> Result<Option<UsageLimitsInfo>, Error> {
        #[derive(Deserialize)]
        struct UsageLimitsEnvelope {
            data: Option<UsageLimitsInfo>,
        }

        let params = location_params(directory);
        let envelope: UsageLimitsEnvelope =
            self.get_api("/api/experimental/usage/limits", &params)?;
        Ok(envelope.data)
    }

    /// `GET /api/mcp` (`mcp.list`): configured MCP servers and their connection state.
    pub fn mcp_list(&self, directory: Option<&str>) -> Result<Vec<McpServer>, Error> {
        let params = location_params(directory);
        self.get_list("/api/mcp", &params)
    }


    /// `GET /api/session/{sessionID}/inbox`: prompts waiting to be delivered to a running
    /// session.
    pub fn session_inbox(&self, session_id: &str) -> Result<Vec<InboxItem>, Error> {
        self.get_list(
            &format!("/api/session/{}/inbox", encode_uri_path(session_id)),
            &[],
        )
    }

    /// `DELETE /api/session/{sessionID}/inbox/{inboxID}`: cancels a queued item.
    pub fn cancel_inbox_item(&self, session_id: &str, inbox_id: &str) -> Result<(), Error> {
        let mut request = self.agent.delete(format!(
            "{}/api/session/{}/inbox/{}",
            self.base,
            encode_uri_path(session_id),
            encode_uri_path(inbox_id)
        ));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request.call().map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            204 => Ok(()),
            _ => Err(unexpected_or_typed(status, &body)),
        }
    }

    /// `PATCH /api/session/{sessionID}/inbox/{inboxID}`: changes how a queued item is
    /// delivered (`steer` or `queue`).
    pub fn update_inbox_delivery(
        &self,
        session_id: &str,
        inbox_id: &str,
        delivery: InboxDelivery,
    ) -> Result<(), Error> {
        #[derive(Serialize)]
        struct Body {
            delivery: InboxDelivery,
        }
        let mut request = self.agent.patch(format!(
            "{}/api/session/{}/inbox/{}",
            self.base,
            encode_uri_path(session_id),
            encode_uri_path(inbox_id)
        ));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request
            .send_json(&Body { delivery })
            .map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            204 => Ok(()),
            _ => Err(unexpected_or_typed(status, &body)),
        }
    }

    /// `GET /api/session/{sessionID}/permission`: pending permission requests for a session.
    pub fn session_permissions(&self, session_id: &str) -> Result<Vec<PermissionRequest>, Error> {
        self.get_list(
            &format!("/api/session/{}/permission", encode_uri_path(session_id)),
            &[],
        )
    }

    /// `POST /api/session/{sessionID}/permission/{requestID}/reply`: answers a pending
    /// permission request with `once`, `always` or `reject`.
    pub fn reply_permission(
        &self,
        session_id: &str,
        request_id: &str,
        decision: &str,
        message: Option<&str>,
    ) -> Result<(), Error> {
        #[derive(Serialize)]
        struct Body<'a> {
            decision: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            message: Option<&'a str>,
        }
        let mut request = self.agent.post(format!(
            "{}/api/session/{}/permission/{}/reply",
            self.base,
            encode_uri_path(session_id),
            encode_uri_path(request_id)
        ));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request
            .send_json(&Body { decision, message })
            .map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            204 => Ok(()),
            _ => Err(unexpected_or_typed(status, &body)),
        }
    }

    /// `GET /api/session/{sessionID}/form`: pending forms for a session.
    pub fn session_forms(&self, session_id: &str) -> Result<Vec<FormInfo>, Error> {
        self.get_list(
            &format!("/api/session/{}/form", encode_uri_path(session_id)),
            &[],
        )
    }

    /// `POST /api/session/{sessionID}/form/{formID}/reply`: answers a pending form.
    pub fn reply_form(
        &self,
        session_id: &str,
        form_id: &str,
        answer: &serde_json::Value,
    ) -> Result<(), Error> {
        #[derive(Serialize)]
        struct Body<'a> {
            answer: &'a serde_json::Value,
        }
        let mut request = self.agent.post(format!(
            "{}/api/session/{}/form/{}/reply",
            self.base,
            encode_uri_path(session_id),
            encode_uri_path(form_id)
        ));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request
            .send_json(&Body { answer })
            .map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            204 => Ok(()),
            _ => Err(unexpected_or_typed(status, &body)),
        }
    }

    /// `DELETE /api/session/{sessionID}/form/{formID}`: cancels a pending form.
    pub fn cancel_form(&self, session_id: &str, form_id: &str) -> Result<(), Error> {
        let mut request = self.agent.delete(format!(
            "{}/api/session/{}/form/{}",
            self.base,
            encode_uri_path(session_id),
            encode_uri_path(form_id)
        ));
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request.call().map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            204 => Ok(()),
            _ => Err(unexpected_or_typed(status, &body)),
        }
    }

    /// `GET /api/session/{sessionID}/diff`: per-file changes made by a session's turns.
    pub fn session_diff(
        &self,
        session_id: &str,
        from: Option<&str>,
        to: Option<&str>,
        context: Option<u32>,
    ) -> Result<Vec<FileDiffInfo>, Error> {
        let mut params = Vec::new();
        if let Some(from) = from {
            params.push(("from", from.to_owned()));
        }
        if let Some(to) = to {
            params.push(("to", to.to_owned()));
        }
        if let Some(context) = context {
            params.push(("context", context.to_string()));
        }
        self.get_list(
            &format!("/api/session/{}/diff", encode_uri_path(session_id)),
            &params,
        )
    }

    /// `POST /api/experimental/fs/write`: writes raw bytes to `path` relative to `directory`.
    pub fn fs_write(
        &self,
        directory: Option<&str>,
        path: &str,
        bytes: &[u8],
    ) -> Result<(), Error> {
        let mut request = self
            .agent
            .post(format!("{}/api/experimental/fs/write", self.base));
        for (key, value) in location_params(directory) {
            request = request.query(key, value);
        }
        request = request.query("path", path);
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request
            .header("content-type", "application/octet-stream")
            .send(bytes.to_vec())
            .map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            200 => Ok(()),
            _ => Err(unexpected_or_typed(status, &body)),
        }
    }

    fn collect_sessions(
        &self,
        first_query: impl IntoIterator<Item = (&'static str, String)>,
    ) -> Result<Vec<Session>, Error> {
        let mut sessions = Vec::new();
        let mut page = self.request_sessions_page(first_query)?;
        loop {
            let SessionsPage { mut data, cursor } = page;
            sessions.append(&mut data);
            match cursor.next.filter(|next| !next.is_empty()) {
                Some(next) => page = self.request_sessions_page([("cursor", next)])?,
                None => return Ok(sessions),
            }
        }
    }

    fn request_sessions_page(
        &self,
        query: impl IntoIterator<Item = (&'static str, String)>,
    ) -> Result<SessionsPage, Error> {
        let mut request = self.agent.get(format!("{}/api/session", self.base));
        for (key, value) in query {
            request = request.query(key, value);
        }
        if let Some(auth) = &self.auth {
            request = request.header("authorization", auth);
        }
        let mut response = request.call().map_err(Error::Transport)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(Error::Transport)?;
        match status {
            200 => serde_json::from_str::<SessionsPage>(&body).map_err(Error::Decode),
            400 => Err(Error::InvalidRequestError(
                serde_json::from_str::<InvalidRequestErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            401 => Err(Error::UnauthorizedError(
                serde_json::from_str::<UnauthorizedErrorEncoded>(&body).map_err(Error::Decode)?,
            )),
            status => Err(Error::UnexpectedStatus { status, body }),
        }
    }
}


fn unexpected_or_typed(status: u16, body: &str) -> Error {
    match status {
        400 => decode_invalid_request(body),
        401 => match serde_json::from_str::<UnauthorizedErrorEncoded>(body) {
            Ok(error) => Error::UnauthorizedError(error),
            Err(error) => Error::Decode(error),
        },
        404 => decode_not_found(body, status),
        409 => decode_conflict(body),
        _ => Error::UnexpectedStatus {
            status,
            body: body.to_owned(),
        },
    }
}

fn decode_invalid_request(body: &str) -> Error {
    match serde_json::from_str::<InvalidRequestErrorEncoded>(body) {
        Ok(error) => Error::InvalidRequestError(error),
        Err(error) => Error::Decode(error),
    }
}

fn decode_not_found(body: &str, status: u16) -> Error {
    if let Ok(error) = serde_json::from_str::<MessageNotFoundErrorEncoded>(body)
        && error.tag == "MessageNotFoundError"
    {
        return Error::MessageNotFound(error);
    }
    if let Ok(error) = serde_json::from_str::<SessionNotFoundErrorEncoded>(body)
        && error.tag == "SessionNotFoundError"
    {
        return Error::SessionNotFound(error);
    }
    Error::UnexpectedStatus {
        status,
        body: body.to_owned(),
    }
}

fn decode_busy(body: &str) -> Error {
    if let Ok(error) = serde_json::from_str::<SessionBusyErrorEncoded>(body)
        && error.tag == "SessionBusyError"
    {
        return Error::SessionBusy(error.message);
    }
    Error::UnexpectedStatus {
        status: 409,
        body: body.to_owned(),
    }
}

fn decode_conflict(body: &str) -> Error {
    if let Ok(error) = serde_json::from_str::<ConflictErrorEncoded>(body)
        && error.tag == "ConflictError"
    {
        return Error::Conflict(error.message);
    }
    if let Ok(error) = serde_json::from_str::<SessionBusyErrorEncoded>(body)
        && error.tag == "SessionBusyError"
    {
        return Error::SessionBusy(error.message);
    }
    Error::UnexpectedStatus {
        status: 409,
        body: body.to_owned(),
    }
}

fn location_params(directory: Option<&str>) -> Vec<(&'static str, String)> {
    directory
        .map(|directory| vec![("location[directory]", directory.to_owned())])
        .unwrap_or_default()
}

fn encode_uri_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[derive(Deserialize)]
struct ListEnvelope<T> {
    data: Vec<T>,
}

#[derive(Deserialize)]
struct DataEnvelope<T> {
    data: T,
}

/// The worktree endpoints return either `WorktreeError` or `InvalidRequestError` on 400; the
/// `_tag` decides which body to decode.
fn decode_worktree_bad_request(body: &str) -> Error {
    #[derive(Deserialize)]
    struct TagOnly {
        #[serde(rename = "_tag")]
        tag: String,
    }

    let tag = match serde_json::from_str::<TagOnly>(body) {
        Ok(tag) => tag.tag,
        Err(error) => return Error::Decode(error),
    };
    if tag == "WorktreeError" {
        match serde_json::from_str::<WorktreeErrorEncoded>(body) {
            Ok(error) => return Error::Worktree(error),
            Err(error) => return Error::Decode(error),
        }
    }
    match serde_json::from_str::<InvalidRequestErrorEncoded>(body) {
        Ok(error) => Error::InvalidRequestError(error),
        Err(error) => Error::Decode(error),
    }
}

/// Body of `POST /api/session`; `None` fields are omitted instead of sent as `null`.
#[derive(Serialize)]
struct CreateSessionBody<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<&'a str>,
    #[serde(rename = "parentID", skip_serializing_if = "Option::is_none")]
    parent_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<&'a ModelRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    location: Option<LocationRef<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    metadata: Option<&'a serde_json::Value>,
}

/// `Location.PublicRef`: only `directory`, so `SessionLocation` can't be reused here.
#[derive(Serialize)]
struct LocationRef<'a> {
    directory: &'a str,
}

/// Body of `POST /api/worktree`; `None` fields are omitted instead of sent as `null`.
#[derive(Serialize)]
struct CreateWorktreeBody<'a> {
    #[serde(rename = "projectID")]
    project_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    branch: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    directory: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
}
