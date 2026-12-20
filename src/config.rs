use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
        let path = storage_path()?;
        if let Some(cfg) = Self::read(&path)? {
            return Ok(cfg);
        }
        let _lock = lock(&path)?;
        if let Some(cfg) = Self::read(&path)? {
            return Ok(cfg);
        }
        let cfg = Self {
            client_id: uuid::Uuid::new_v4().to_string(),
            server: None,
            plex: PlexAccount::default(),
            jellyfin: Vec::new(),
            cast: Default::default(),
            settings: Default::default(),
        };
        cfg.save(&path)?;
        Ok(cfg)
    }

    fn read(path: &Path) -> Result<Option<Self>> {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .with_context(|| format!("parsing {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    fn save(&self, path: &Path) -> Result<()> {
        let json = serde_json::to_vec_pretty(self)?;
        replace(path, |file| file.write_all(&json))
            .with_context(|| format!("writing {}", path.display()))
    }

    pub(crate) fn edit_latest(edit: impl FnOnce(&mut Self) -> Result<()>) -> Result<Self> {
        let path = storage_path()?;
        let _lock = lock(&path)?;
        let before = Self::read(&path)?.context("configuration was removed; retry")?;
        let mut current = before.clone();
        edit(&mut current)?;
        if current != before {
            current.save(&path)?;
        }
        Ok(current)
    }

    pub fn update(&self, edit: impl FnOnce(&mut Self)) -> Result<Self> {
        Self::edit_latest(|current| {
            ensure!(
                current.client_id == self.client_id
                    && current.server == self.server
                    && current.plex.server_id == self.plex.server_id
                    && current.plex.token == self.plex.token
                    && current.jellyfin == self.jellyfin,
                "sign-in or selected server changed; retry"
            );
            edit(current);
            Ok(())
        })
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

fn storage_path() -> Result<PathBuf> {
    let path = Config::path()?;
    if path.is_symlink() {
        return path
            .canonicalize()
            .with_context(|| format!("resolving {}", path.display()));
    }
    Ok(path)
}

fn lock(path: &Path) -> Result<fs::File> {
    let dir = path.parent().context("config path has no parent")?;
    let mut builder = fs::DirBuilder::new();
    let mut options = fs::File::options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        builder.mode(0o700);
        options.mode(0o600);
    }
    builder
        .recursive(true)
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    let lock = options
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_added_extension("lock"))
        .with_context(|| format!("opening lock for {}", path.display()))?;
    lock.lock()
        .with_context(|| format!("locking {}", path.display()))?;
    Ok(lock)
}

fn replace(path: &Path, write: impl FnOnce(&mut fs::File) -> std::io::Result<()>) -> Result<()> {
    let mut tmp = NamedTempFile::new_in(path.parent().context("config path has no parent")?)?;
    write(tmp.as_file_mut())?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_write_leaves_the_previous_file_and_no_partial_copy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        fs::write(&path, b"original").unwrap();
        let result = replace(&path, |file| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(file.metadata()?.permissions().mode() & 0o777, 0o600);
            }
            file.write_all(b"partial")?;
            Err(std::io::Error::other("simulated write failure"))
        });
        assert!(result.is_err());
        assert_eq!(fs::read(path).unwrap(), b"original");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
