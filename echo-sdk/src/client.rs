use opencode_sdk::{
    AgentInfo, CommandInfo, CreateSessionInput, CreateWorktreeInput, Error, FileDiffInfo,
    FileSystemEntry, FileSystemList, FormInfo, InboxDelivery, InboxItem, McpServer, MessageKind,
    MessageOrder, MessageQuery, ModelInfo, ModelRef, OpencodeClient, PermissionRequest, Project,
    ProviderInfo, ReferenceInfo, RevertInfo, Session, SessionCommandInput, SessionContextUsage,
    SessionExport, SessionMessage, SessionMessagesPage, SessionPromptInput, SessionQuery,
    SessionStats, SkillInfo, UsageLimitsInfo, VcsFileStatus, VcsInfo, VcsMode, Worktree,
};

/// Messages requested per page when progressively loading a transcript.
pub const MESSAGE_BATCH_SIZE: u32 = 50;

#[derive(Clone)]
pub struct EchochamberClient {
    oc_client: OpencodeClient,
}

#[derive(Clone, Debug)]
pub struct ShellRunResult {
    pub status: String,
    pub exit: Option<i32>,
    pub output: String,
}

impl EchochamberClient {
    pub fn new(oc_client: OpencodeClient) -> Self {
        Self { oc_client }
    }

    pub fn list_projects(&self) -> Result<Vec<Project>, Error> {
        self.oc_client.project_list()
    }

    pub fn get_session(&self, session_id: &str) -> Result<Session, Error> {
        self.oc_client.session_get(session_id)
    }

    pub fn get_messages(&self, session_id: &str) -> Result<Vec<SessionMessage>, Error> {
        self.oc_client.session_messages(session_id)
    }

    /// Newest page first (`cursor == None`), then older pages using each page's `cursor.next`.
    pub fn get_messages_page(
        &self,
        session_id: &str,
        cursor: Option<&str>,
    ) -> Result<SessionMessagesPage, Error> {
        let query = match cursor {
            Some(cursor) => MessageQuery {
                limit: Some(MESSAGE_BATCH_SIZE),
                cursor: Some(cursor.to_owned()),
                ..Default::default()
            },
            None => MessageQuery {
                limit: Some(MESSAGE_BATCH_SIZE),
                order: Some(MessageOrder::Desc),
                ..Default::default()
            },
        };
        self.oc_client.session_messages_page(session_id, &query)
    }

    pub fn get_message(
        &self,
        session_id: &str,
        message_id: &str,
    ) -> Result<SessionMessage, Error> {
        self.oc_client.session_message_get(session_id, message_id)
    }

    pub fn event_stream(&self, types: &[&str]) -> Result<opencode_sdk::EventStream, Error> {
        self.oc_client.event_stream_types(types)
    }

    pub fn get_context_usage(&self, session_id: &str) -> Result<SessionContextUsage, Error> {
        self.oc_client.session_context_usage(session_id)
    }

    pub fn list_project_sessions(&self, project_id: &str) -> Result<Vec<Session>, Error> {
        self.oc_client.session_list_all(&SessionQuery {
            project: Some(project_id.to_owned()),
            ..Default::default()
        })
    }

    /// Sessions whose location directory is exactly `directory`, across every project ID
    /// the server has recorded for that checkout.
    pub fn list_directory_sessions(&self, directory: &str) -> Result<Vec<Session>, Error> {
        self.oc_client.session_list_all(&SessionQuery {
            directory: Some(directory.to_owned()),
            ..Default::default()
        })
    }

    pub fn list_sessions(&self) -> Result<Vec<Session>, Error> {
        self.oc_client.session_list_all(&SessionQuery::default())
    }

    /// Timestamp of the session's newest user message, when it has one.
    pub fn latest_user_message_time(&self, session_id: &str) -> Result<Option<f64>, Error> {
        let page = self.oc_client.session_messages_page(
            session_id,
            &MessageQuery {
                limit: Some(1),
                order: Some(MessageOrder::Desc),
                kind: Some(MessageKind::User),
                ..Default::default()
            },
        )?;
        Ok(page.data.first().map(|message| message.time.created))
    }

    pub fn send_prompt(&self, session_id: &str, input: &SessionPromptInput) -> Result<(), Error> {
        self.oc_client.session_prompt(session_id, input)
    }

    pub fn run_command(&self, session_id: &str, input: &SessionCommandInput) -> Result<(), Error> {
        self.oc_client.session_command(session_id, input)
    }

    pub fn list_commands(&self, directory: Option<&str>) -> Result<Vec<CommandInfo>, Error> {
        self.oc_client.command_list(directory)
    }

    pub fn list_agents(&self, directory: Option<&str>) -> Result<Vec<AgentInfo>, Error> {
        self.oc_client.agent_list(directory)
    }

    pub fn list_models(&self, directory: Option<&str>) -> Result<Vec<ModelInfo>, Error> {
        self.oc_client.model_list(directory)
    }

    pub fn default_model(&self, directory: Option<&str>) -> Result<Option<ModelInfo>, Error> {
        self.oc_client.model_default(directory)
    }

    pub fn list_providers(&self, directory: Option<&str>) -> Result<Vec<ProviderInfo>, Error> {
        self.oc_client.provider_list(directory)
    }

    pub fn switch_agent(&self, session_id: &str, agent: &str) -> Result<(), Error> {
        self.oc_client.session_switch_agent(session_id, agent)
    }

    pub fn switch_model(&self, session_id: &str, model: &ModelRef) -> Result<(), Error> {
        self.oc_client.session_switch_model(session_id, model)
    }

    pub fn mark_session_viewed(&self, session_id: &str, idle: f64) -> Result<(), Error> {
        self.oc_client.session_view(session_id, idle)
    }

    pub fn interrupt_session(&self, session_id: &str) -> Result<bool, Error> {
        self.oc_client.session_interrupt(session_id)
    }

    pub fn interrupt_session_with_resume(&self, session_id: &str, resume: bool) -> Result<bool, Error> {
        self.oc_client.session_interrupt_with_resume(session_id, resume)
    }

    pub fn wait_session(&self, session_id: &str) -> Result<(), Error> {
        self.oc_client.session_wait(session_id)
    }

    pub fn move_session(&self, session_id: &str, directory: &str) -> Result<(), Error> {
        self.oc_client.session_move(session_id, directory)
    }

    pub fn create_session(&self, directory: Option<&str>) -> Result<Session, Error> {
        self.oc_client.session_create(&CreateSessionInput {
            directory: directory.map(str::to_owned),
            ..Default::default()
        })
    }

    pub fn fork_session(&self, session_id: &str, before: Option<&str>) -> Result<Session, Error> {
        self.oc_client.session_fork(session_id, before)
    }

    pub fn delete_session(&self, session_id: &str) -> Result<(), Error> {
        self.oc_client.session_remove(session_id)
    }

    pub fn rename_session(&self, session_id: &str, title: &str) -> Result<Session, Error> {
        self.oc_client.session_update_title(session_id, title)?;
        self.oc_client.session_get(session_id)
    }

    pub fn set_session_archived(&self, session_id: &str, archived: bool) -> Result<(), Error> {
        self.oc_client
            .session_update_archived(session_id, archived)
    }

    pub fn stage_revert(
        &self,
        session_id: &str,
        message_id: &str,
        files: Option<bool>,
    ) -> Result<RevertInfo, Error> {
        self.oc_client
            .session_revert_stage(session_id, message_id, files)
    }

    pub fn clear_revert(&self, session_id: &str) -> Result<(), Error> {
        self.oc_client.session_revert_clear(session_id)
    }

    pub fn commit_revert(&self, session_id: &str) -> Result<(), Error> {
        self.oc_client.session_revert_commit(session_id)
    }

    pub fn compact_session(&self, session_id: &str) -> Result<(), Error> {
        self.oc_client.session_compact(session_id)
    }

    pub fn export_session(&self, session_id: &str) -> Result<SessionExport, Error> {
        self.oc_client.session_export(session_id)
    }

    pub fn session_stats(&self, project: Option<&str>) -> Result<SessionStats, Error> {
        self.oc_client.session_stats(project)
    }

    pub fn usage_limits(
        &self,
        directory: Option<&str>,
    ) -> Result<Option<UsageLimitsInfo>, Error> {
        self.oc_client.usage_limits(directory)
    }

    pub fn list_mcp_servers(&self, directory: Option<&str>) -> Result<Vec<McpServer>, Error> {
        self.oc_client.mcp_list(directory)
    }

    pub fn list_worktrees(&self, project_id: &str) -> Result<Vec<Worktree>, Error> {
        self.oc_client.worktree_list(project_id, false)
    }

    pub fn vcs_info(&self, directory: &str) -> Result<VcsInfo, Error> {
        self.oc_client.vcs_get(Some(directory))
    }

    pub fn vcs_status(&self, directory: &str) -> Result<Vec<VcsFileStatus>, Error> {
        self.oc_client.vcs_status(Some(directory))
    }

    pub fn vcs_committed_diff(&self, directory: &str, base: &str) -> Result<Vec<FileDiffInfo>, Error> {
        self.oc_client
            .vcs_diff(Some(directory), VcsMode::Committed, Some(base), None, None)
    }

    /// Runs one non-interactive shell command through the server and waits for it to exit.
    pub fn run_shell(
        &self,
        directory: &str,
        cwd: &str,
        command: &str,
        timeout_ms: u64,
    ) -> Result<ShellRunResult, String> {
        let started = self
            .oc_client
            .shell_create(Some(directory), command, Some(cwd), Some(timeout_ms), None)
            .map_err(|error| error.to_string())?;
        let id = started.id.clone();
        let mut info = started;
        let deadline = std::time::Instant::now()
            + std::time::Duration::from_millis(timeout_ms.saturating_add(5_000));
        while info.status == "running" {
            if std::time::Instant::now() >= deadline {
                let _ = self.oc_client.shell_remove(Some(directory), &id);
                return Err("Timed out waiting for server shell command".to_owned());
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
            info = self
                .oc_client
                .shell_get(Some(directory), &id)
                .map_err(|error| error.to_string())?;
        }
        let output = self
            .oc_client
            .shell_output(Some(directory), &id)
            .map(|output| output.output)
            .unwrap_or_default();
        let _ = self.oc_client.shell_remove(Some(directory), &id);
        Ok(ShellRunResult {
            status: info.status,
            exit: info.exit.map(|exit| exit as i32),
            output,
        })
    }

    pub fn create_worktree(&self, input: &CreateWorktreeInput) -> Result<Worktree, Error> {
        self.oc_client.worktree_create(input)
    }

    pub fn remove_worktree(
        &self,
        project_id: &str,
        directory: &str,
        force: bool,
    ) -> Result<(), Error> {
        self.oc_client.worktree_remove(project_id, directory, force)
    }

    pub fn list_skills(&self, directory: Option<&str>) -> Result<Vec<SkillInfo>, Error> {
        self.oc_client.skill_list(directory)
    }

    pub fn list_references(&self, directory: Option<&str>) -> Result<Vec<ReferenceInfo>, Error> {
        self.oc_client.reference_list(directory)
    }

    /// Server-side directory listing for browsing project locations. Entries are relative to
    /// the returned resolved location; an empty `directory` lists the server's default location.
    pub fn list_directory(&self, directory: &str) -> Result<FileSystemList, Error> {
        let location = (!directory.is_empty()).then_some(directory);
        self.oc_client.fs_list(location, None)
    }

    /// Server-side ranked workspace file search for composer `@` mentions.
    pub fn find_files(
        &self,
        directory: Option<&str>,
        query: &str,
    ) -> Result<Vec<FileSystemEntry>, Error> {
        self.oc_client.fs_find(directory, query, None, Some(50))
    }

    /// Server-side file bytes for a path relative to `directory`, or an absolute path under it.
    pub fn read_file(&self, path: &str, directory: Option<&str>) -> Result<Vec<u8>, Error> {
        self.oc_client.fs_read(path, directory)
    }

    pub fn list_running(&self) -> Result<Vec<Session>, Error> {
        let active = self.oc_client.session_active()?;
        let mut sessions = Vec::with_capacity(active.len());
        for id in active.into_keys() {
            match self.oc_client.session_get(&id) {
                Ok(session) => sessions.push(session),
                Err(Error::SessionNotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(sessions)
    }


    pub fn session_inbox(&self, session_id: &str) -> Result<Vec<InboxItem>, Error> {
        self.oc_client.session_inbox(session_id)
    }

    pub fn cancel_inbox_item(&self, session_id: &str, inbox_id: &str) -> Result<(), Error> {
        self.oc_client.cancel_inbox_item(session_id, inbox_id)
    }

    pub fn update_inbox_delivery(
        &self,
        session_id: &str,
        inbox_id: &str,
        delivery: InboxDelivery,
    ) -> Result<(), Error> {
        self.oc_client
            .update_inbox_delivery(session_id, inbox_id, delivery)
    }

    pub fn session_permissions(&self, session_id: &str) -> Result<Vec<PermissionRequest>, Error> {
        self.oc_client.session_permissions(session_id)
    }

    pub fn reply_permission(
        &self,
        session_id: &str,
        request_id: &str,
        decision: &str,
        message: Option<&str>,
    ) -> Result<(), Error> {
        self.oc_client
            .reply_permission(session_id, request_id, decision, message)
    }

    pub fn session_forms(&self, session_id: &str) -> Result<Vec<FormInfo>, Error> {
        self.oc_client.session_forms(session_id)
    }

    pub fn reply_form(
        &self,
        session_id: &str,
        form_id: &str,
        answer: &serde_json::Value,
    ) -> Result<(), Error> {
        self.oc_client.reply_form(session_id, form_id, answer)
    }

    pub fn cancel_form(&self, session_id: &str, form_id: &str) -> Result<(), Error> {
        self.oc_client.cancel_form(session_id, form_id)
    }

    pub fn session_diff(&self, session_id: &str) -> Result<Vec<FileDiffInfo>, Error> {
        self.oc_client.session_diff(session_id, None, None, None)
    }

    pub fn vcs_diff(&self, directory: &str, mode: VcsMode) -> Result<Vec<FileDiffInfo>, Error> {
        self.oc_client
            .vcs_diff(Some(directory), mode, None, None, None)
    }

    pub fn list_fs_directory(
        &self,
        directory: Option<&str>,
        path: Option<&str>,
    ) -> Result<Vec<FileSystemEntry>, Error> {
        self.oc_client.fs_list(directory, path).map(|list| list.data)
    }

    pub fn write_file(
        &self,
        directory: Option<&str>,
        path: &str,
        bytes: &[u8],
    ) -> Result<(), Error> {
        self.oc_client.fs_write(directory, path, bytes)
    }

    pub fn list_all_sessions(&self) -> Result<Vec<Session>, Error> {
        self.oc_client.session_list_all(&SessionQuery::default())
    }

    pub fn list_unread(&self) -> Result<Vec<Session>, Error> {
        let sessions = self.oc_client.session_list_all(&SessionQuery::default())?;
        Ok(sessions
            .into_iter()
            .filter(|sess| {
                sess.time.idle.is_some_and(|t_idle| {
                    sess.time.viewed.is_none()
                        || sess.time.viewed.is_some_and(|t_viewed| t_viewed < t_idle)
                })
            })
            .collect())
    }
}
