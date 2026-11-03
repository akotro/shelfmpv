use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<Chosen>,
    #[serde(default, skip_serializing_if = "PlexAccount::is_empty")]
    pub plex: PlexAccount,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jellyfin: Vec<JellyfinServer>,
    #[serde(default)]
    pub cast: crate::cast::Options,
    #[serde(flatten)]
    pub settings: crate::settings::Options,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "lowercase")]
pub enum Chosen {
    Plex,
    Jellyfin(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlexAccount {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JellyfinServer {
    pub id: String,
    pub name: String,
    /// Always the address the viewer gave, never the server's own: behind a proxy that is unreachable from outside.
    pub base: String,
    pub user_id: String,
    pub token: String,
}

impl Config {
    pub fn path() -> Result<PathBuf> {
        if let Some(path) = std::env::var_os("SHELFMPV_CONFIG") {
            return Ok(PathBuf::from(path));
        }
        let dirs = ProjectDirs::from("dev", "shelfmpv", "shelfmpv")
            .context("could not determine config directory")?;
        Ok(dirs.config_dir().join("config.json"))
    }

    pub fn load() -> Result<Self> {
        let path = Self::path()?;
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("parsing {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let cfg = Self {
                    client_id: uuid::Uuid::new_v4().to_string(),
                    server: None,
                    plex: PlexAccount::default(),
                    jellyfin: Vec::new(),
                    cast: Default::default(),
                    settings: Default::default(),
                };
                cfg.save()?;
                Ok(cfg)
            }
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::path()?;
        let dir = path.parent().expect("config path has a parent");
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;

        let json = serde_json::to_vec_pretty(self)?;
        fs::write(&path, &json).with_context(|| format!("writing {}", path.display()))?;
        restrict(&path)?;
        Ok(())
    }

    pub fn choose_plex(&mut self, id: &str) {
        self.plex.select_server(id);
        self.server = Some(Chosen::Plex);
    }

    pub fn choose_jellyfin(&mut self, server: JellyfinServer) {
        self.server = Some(Chosen::Jellyfin(server.id.clone()));
        match self.jellyfin.iter_mut().find(|known| known.id == server.id) {
            Some(known) => *known = server,
            None => self.jellyfin.push(server),
        }
    }

    pub fn chosen_jellyfin(&self) -> Option<&JellyfinServer> {
        match &self.server {
            Some(Chosen::Jellyfin(id)) => self.jellyfin.iter().find(|known| &known.id == id),
            _ => None,
        }
    }

    pub fn sign_out_of_jellyfin(&mut self, id: &str) {
        self.jellyfin.retain(|known| known.id != id);
        if self.server == Some(Chosen::Jellyfin(id.to_string())) {
            self.server = None;
        }
    }

    pub fn sign_out_of_plex(&mut self) {
        self.plex = PlexAccount::default();
        if self.server == Some(Chosen::Plex) {
            self.server = None;
        }
    }
}

impl PlexAccount {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn token(&self) -> Result<&str> {
        self.token
            .as_deref()
            .context("not signed in - run `shelfmpv login plex`")
    }

    pub fn connection(&self) -> Option<(&str, &str)> {
        Some((self.server_uri.as_deref()?, self.server_token.as_deref()?))
    }

    pub fn cache_connection(&mut self, uri: &str, token: &str) {
        self.server_uri = Some(uri.to_string());
        self.server_token = Some(token.to_string());
    }

    pub fn clear_connection(&mut self) {
        self.server_uri = None;
        self.server_token = None;
    }

    fn select_server(&mut self, id: &str) {
        if self.server_id.as_deref() != Some(id) {
            self.clear_connection();
        }
        self.server_id = Some(id.to_string());
    }
}

fn restrict(path: &std::path::Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("chmod 600 {}", path.display()))?;
    }
    _ = path;
    Ok(())
}
