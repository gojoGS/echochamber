//! Saved server connections shared by the desktop and mobile clients.

use std::fs;
use std::path::PathBuf;

use opencode_sdk::OpencodeClient;
use serde_json::Value;

use crate::pair::{ServerCredentials, ServerOrigin};
use crate::{HOST, PORT};

const SERVERS_FILE: &str = "servers.json";
const LEGACY_MOBILE_FILE: &str = "mobile-server.json";
const LEGACY_MOBILE_CREDENTIAL_SERVICE: &str = "dev.echochamber.server";
const CREDENTIAL_ACCOUNT: &str = "opencode";

/// One named OpenCode server connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerProfile {
    pub id: String,
    pub name: String,
    pub origins: Vec<ServerOrigin>,
    pub password: String,
}

impl ServerProfile {
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        origins: impl IntoIterator<Item = ServerOrigin>,
        password: impl Into<String>,
    ) -> Result<Self, String> {
        let credentials = ServerCredentials::new(origins, password)?;
        Ok(Self {
            id: id.into(),
            name: name.into(),
            origins: credentials.origins,
            password: credentials.password,
        })
    }

    pub fn from_credentials(
        id: impl Into<String>,
        name: impl Into<String>,
        credentials: ServerCredentials,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            origins: credentials.origins,
            password: credentials.password,
        }
    }

    pub fn default_origin() -> ServerOrigin {
        ServerOrigin {
            host: HOST.to_owned(),
            port: PORT,
        }
    }

    pub fn placeholder() -> Self {
        Self {
            id: "default".to_owned(),
            name: String::new(),
            origins: vec![Self::default_origin()],
            password: String::new(),
        }
    }

    pub fn primary_origin(&self) -> &ServerOrigin {
        &self.origins[0]
    }

    pub fn endpoint_label(&self) -> String {
        let origin = self.primary_origin();
        format!("{}:{}", origin.host, origin.port)
    }

    pub fn display_name(&self) -> String {
        let name = self.name.trim();
        if name.is_empty() {
            self.endpoint_label()
        } else {
            name.to_owned()
        }
    }

    pub fn credentials(&self) -> ServerCredentials {
        ServerCredentials {
            origins: self.origins.clone(),
            password: self.password.clone(),
        }
    }

    pub fn build_client(&self) -> OpencodeClient {
        let origin = self.primary_origin();
        let host = if origin.host.contains(':') && !origin.host.starts_with('[') {
            format!("[{}]", origin.host)
        } else {
            origin.host.clone()
        };
        if self.password.is_empty() {
            OpencodeClient::new(&host, origin.port)
        } else {
            OpencodeClient::new_with_password(&host, origin.port, &self.password)
        }
    }

    pub fn matches_endpoint(&self, origin: &ServerOrigin) -> bool {
        self.origins.contains(origin)
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SavedServerStore {
    pub profiles: Vec<ServerProfile>,
    pub active: Option<String>,
}

fn servers_path() -> PathBuf {
    crate::app_config_dir().join(SERVERS_FILE)
}

fn legacy_mobile_path() -> PathBuf {
    crate::app_config_dir().join(LEGACY_MOBILE_FILE)
}

fn password_service(id: &str) -> String {
    format!("dev.echochamber.server.{id}")
}

fn read_password(service: &str) -> Option<String> {
    rune::credentials::Credentials::system()
        .read(service)
        .ok()
        .flatten()
        .map(|credential| String::from_utf8_lossy(credential.secret()).into_owned())
}

fn write_password(service: &str, password: &str) -> bool {
    let credentials = rune::credentials::Credentials::system();
    if password.is_empty() {
        let _ = credentials.delete(service);
        true
    } else {
        credentials
            .write(service, CREDENTIAL_ACCOUNT, password.as_bytes())
            .is_ok()
    }
}

fn delete_password(service: &str) {
    let _ = rune::credentials::Credentials::system().delete(service);
}

fn parse_origin(value: &Value) -> Option<ServerOrigin> {
    let host = value.get("host")?.as_str()?;
    let port = u16::try_from(value.get("port")?.as_u64()?).ok()?;
    ServerOrigin::new(host, port).ok()
}

fn parse_profile(value: &Value) -> Option<ServerProfile> {
    let id = value
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())?
        .to_owned();
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    let origins = value
        .get("origins")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(parse_origin)
        .collect::<Vec<_>>();
    if origins.is_empty() {
        return None;
    }
    let fallback = value
        .get("password")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let password = read_password(&password_service(&id))
        .filter(|password| !password.is_empty())
        .unwrap_or(fallback);
    ServerProfile::new(id, name, origins, password).ok()
}

pub(crate) fn load_store() -> SavedServerStore {
    let Ok(text) = fs::read_to_string(servers_path()) else {
        return SavedServerStore::default();
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return SavedServerStore::default();
    };
    let profiles = value
        .get("servers")
        .and_then(Value::as_array)
        .map(|items| {
            let mut seen = std::collections::HashSet::new();
            items
                .iter()
                .filter_map(parse_profile)
                .filter(|profile| seen.insert(profile.id.clone()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let active = value
        .get("active")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .filter(|id| profiles.iter().any(|profile| profile.id == *id));
    SavedServerStore { profiles, active }
}

pub(crate) fn save_store(profiles: &[ServerProfile], active: Option<&str>) -> Result<(), String> {
    let path = servers_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("Could not create server config directory: {error}"))?;
    }
    let mut servers = Vec::with_capacity(profiles.len());
    for profile in profiles {
        let service = password_service(&profile.id);
        let mut value = serde_json::json!({
            "id": profile.id,
            "name": profile.name,
            "origins": profile
                .origins
                .iter()
                .map(|origin| serde_json::json!({
                    "host": origin.host,
                    "port": origin.port,
                }))
                .collect::<Vec<_>>(),
        });
        if profile.password.is_empty() {
            delete_password(&service);
        } else if !write_password(&service, &profile.password) {
            // Platforms without a usable system credential store still need the connection to
            // survive restarts; keep the secret alongside its profile as a fallback.
            value["password"] = Value::String(profile.password.clone());
        }
        servers.push(value);
    }
    let body = serde_json::json!({
        "active": active,
        "servers": servers,
    });
    let text = serde_json::to_string_pretty(&body)
        .map_err(|error| format!("Could not serialize server config: {error}"))?;
    fs::write(&path, text).map_err(|error| format!("Could not save server config: {error}"))
}

/// Loads the single-server config written by older Android builds as the first saved profile.
pub(crate) fn load_legacy_mobile() -> Option<ServerProfile> {
    let text = fs::read_to_string(legacy_mobile_path()).ok()?;
    let value = serde_json::from_str::<Value>(&text).ok()?;
    let host = value
        .get("host")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|host| !host.is_empty())?
        .to_owned();
    let port = u16::try_from(value.get("port")?.as_u64()?).ok()?;
    let origin = ServerOrigin::new(host, port).ok()?;
    let password = read_password(LEGACY_MOBILE_CREDENTIAL_SERVICE).unwrap_or_default();
    ServerProfile::new("server-1", "", [origin], password).ok()
}

pub(crate) fn delete_profile_credentials(id: &str) {
    delete_password(&password_service(id));
}
