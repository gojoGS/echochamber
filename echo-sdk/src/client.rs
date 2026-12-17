use opencode_sdk::{
    Error, MessageKind, MessageOrder, MessageQuery, OpencodeClient, Project, Session,
    SessionMessage, SessionQuery,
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

    pub fn send_prompt(&self, session_id: &str, text: &str) -> Result<(), Error> {
        self.oc_client.session_prompt(session_id, text)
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
