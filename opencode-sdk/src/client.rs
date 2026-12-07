//! One connection pool per server. Operations so far: `GET /api/info`, `GET /api/project`,
//! `GET /api/worktree`.

use base64::Engine as _;

use crate::error::Error;
use crate::types::{
    InfoResponse, InvalidRequestErrorEncoded, Project, UnauthorizedErrorEncoded, Worktree,
};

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
    pub fn get_info(&self) -> Result<InfoResponse, Error> {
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

    /// `GET /api/project`: known projects, archived ones excluded. 400 and 401 as [`Error`].
    pub fn get_projects(&self) -> Result<Vec<Project>, Error> {
        let mut request = self.agent.get(format!("{}/api/project", self.base));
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
    /// `include_canonical` is false, the project's canonical checkout is left out. 400 and 401
    /// as [`Error`].
    pub fn get_worktrees(
        &self,
        project: &Project,
        include_canonical: bool,
    ) -> Result<Vec<Worktree>, Error> {
        let mut request = self
            .agent
            .get(format!("{}/api/worktree", self.base))
            .query("projectID", &project.id);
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
                if !include_canonical {
                    worktrees.retain(|worktree| worktree.directory != project.canonical);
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
}
