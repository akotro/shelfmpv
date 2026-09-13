use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// Stable per-installation identity. The Plex server attributes watch progress by
    /// this value, so it must survive across runs.
    pub client_id: String,
    pub token: Option<String>,
    /// `clientIdentifier` of the chosen server resource.
    pub server_id: Option<String>,
    /// Address the server last answered on, remembered so startup can skip asking
    /// plex.tv which is by far the slowest part of connecting.
    #[serde(default)]
    pub server_uri: Option<String>,
    /// The server's own access token, which arrives with the plex.tv resource and so
    /// has to be kept alongside the address for the shortcut to be usable.
    #[serde(default)]
    pub server_token: Option<String>,
    #[serde(default)]
    pub cast: crate::cast::Options,
    #[serde(flatten)]
    pub settings: crate::settings::Options,
}

impl Config {
    pub fn path() -> Result<PathBuf> {
        // Overridable so tests get an isolated config instead of the real one.
        if let Some(path) = std::env::var_os("PLEXMPV_CONFIG") {
            return Ok(PathBuf::from(path));
        }
        let dirs = ProjectDirs::from("dev", "plexmpv", "plexmpv")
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
                    token: None,
                    server_id: None,
                    server_uri: None,
                    server_token: None,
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

    pub fn token(&self) -> Result<&str> {
        self.token
            .as_deref()
            .context("not signed in - run `plexmpv login`")
    }

    /// The remembered address, usable only if the matching token came with it.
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

    /// Pointing at a different server has to drop the remembered address, which belongs
    /// to the old one.
    pub fn select_server(&mut self, id: &str) {
        if self.server_id.as_deref() != Some(id) {
            self.clear_connection();
        }
        self.server_id = Some(id.to_string());
    }
}

#[cfg(unix)]
fn restrict(path: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("chmod 600 {}", path.display()))
}

#[cfg(not(unix))]
fn restrict(_path: &std::path::Path) -> Result<()> {
    Ok(())
}
