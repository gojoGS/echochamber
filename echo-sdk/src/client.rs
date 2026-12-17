use opencode_sdk::{
    AgentInfo, CommandInfo, Error, FileSystemEntry, MessageKind, MessageOrder, MessageQuery,
    ModelInfo, ModelRef, OpencodeClient, Project, ProviderInfo, ReferenceInfo, Session,
    SessionCommandInput, SessionContextUsage, SessionMessage, SessionPromptInput, SessionQuery,
    SkillInfo,
};

#[derive(Clone)]
pub struct EchochamberClient {
    oc_client: OpencodeClient,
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

    pub fn run_command(
        &self,
        session_id: &str,
        input: &SessionCommandInput,
    ) -> Result<(), Error> {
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

    pub fn list_skills(&self, directory: Option<&str>) -> Result<Vec<SkillInfo>, Error> {
        self.oc_client.skill_list(directory)
    }

    pub fn list_references(&self, directory: Option<&str>) -> Result<Vec<ReferenceInfo>, Error> {
        self.oc_client.reference_list(directory)
    }

    /// Server-side ranked workspace file search for composer `@` mentions.
    pub fn find_files(
        &self,
        directory: Option<&str>,
        query: &str,
    ) -> Result<Vec<FileSystemEntry>, Error> {
        self.oc_client.fs_find(directory, query, None, Some(50))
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
