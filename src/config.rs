use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(from = "Stored")]
pub struct Config {
    /// Stable per-installation identity. Both kinds of server attribute watch progress by
    /// this value, so it must survive across runs - and across switching between them.
    pub client_id: String,
    /// Which server is in use. Everything about it lives under its own backend's key, so
    /// switching is a matter of changing this and nobody has to sign in again.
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

/// Which of the servers the config knows about is the one to use.
///
/// Plex needs no more than its name, because a plex.tv account has one chosen server at a
/// time and `PlexAccount` already says which. Jellyfin servers are each their own sign-in,
/// so the one in use is named by the id it gave.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "lowercase")]
pub enum Chosen {
    Plex,
    Jellyfin(String),
}

/// Everything plex.tv handed over, and what was learned about the chosen server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlexAccount {
    /// The plex.tv account token, from `shelfmpv login`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// `clientIdentifier` of the chosen server resource.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    /// Address the server last answered on, remembered so startup can skip asking
    /// plex.tv which is by far the slowest part of connecting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_uri: Option<String>,
    /// The server's own access token, which arrives with the plex.tv resource and so
    /// has to be kept alongside the address for the shortcut to be usable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_token: Option<String>,
}

/// One Jellyfin server signed in to. Each is its own account, so each keeps its own token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JellyfinServer {
    /// The server's own id, from `/System/Info/Public`. What `Chosen::Jellyfin` names.
    pub id: String,
    pub name: String,
    /// Where it answers, as the viewer gave it. Never what the server says its own
    /// address is: behind a proxy, that is an address nobody outside can reach.
    pub base: String,
    pub user_id: String,
    pub token: String,
}

impl Config {
    pub fn path() -> Result<PathBuf> {
        // Overridable so tests get an isolated config instead of the real one.
        if let Some(path) = std::env::var_os("PLEXMPV_CONFIG") {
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

    /// Use a Plex server from now on. Choosing one is also choosing Plex.
    pub fn choose_plex(&mut self, id: &str) {
        self.plex.select_server(id);
        self.server = Some(Chosen::Plex);
    }

    /// Use a Jellyfin server from now on, remembering how it was signed in to. Signing in
    /// to one already known replaces what was known about it.
    pub fn choose_jellyfin(&mut self, server: JellyfinServer) {
        self.server = Some(Chosen::Jellyfin(server.id.clone()));
        match self.jellyfin.iter_mut().find(|known| known.id == server.id) {
            Some(known) => *known = server,
            None => self.jellyfin.push(server),
        }
    }

    /// The Jellyfin server in use, if one is.
    pub fn chosen_jellyfin(&self) -> Option<&JellyfinServer> {
        match &self.server {
            Some(Chosen::Jellyfin(id)) => self.jellyfin.iter().find(|known| &known.id == id),
            _ => None,
        }
    }

    /// Forget one Jellyfin server's sign-in. Nothing is chosen afterwards if it was.
    pub fn sign_out_of_jellyfin(&mut self, id: &str) {
        self.jellyfin.retain(|known| known.id != id);
        if self.server == Some(Chosen::Jellyfin(id.to_string())) {
            self.server = None;
        }
    }

    /// Forget the plex.tv account. The client id stays, so progress already recorded
    /// against this installation is still ours after signing back in.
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
            .context("not signed in - run `shelfmpv login`")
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
    fn select_server(&mut self, id: &str) {
        if self.server_id.as_deref() != Some(id) {
            self.clear_connection();
        }
        self.server_id = Some(id.to_string());
    }
}

/// The config as it may be found on disk: today's shape, or the one from before there was
/// more than one kind of server, when everything Plex's sat at the top level.
///
/// Read in either and written back only in today's, so the old shape lasts until the first
/// save and no longer. Nobody is asked to sign in again for it.
#[derive(Deserialize)]
struct Stored {
    client_id: String,
    #[serde(default)]
    server: Option<Chosen>,
    #[serde(default)]
    plex: PlexAccount,
    #[serde(default)]
    jellyfin: Vec<JellyfinServer>,
    #[serde(default)]
    cast: crate::cast::Options,
    #[serde(flatten)]
    settings: crate::settings::Options,

    // Where Plex's four used to be.
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    server_id: Option<String>,
    #[serde(default)]
    server_uri: Option<String>,
    #[serde(default)]
    server_token: Option<String>,
}

impl From<Stored> for Config {
    fn from(stored: Stored) -> Self {
        let old = PlexAccount {
            token: stored.token,
            server_id: stored.server_id,
            server_uri: stored.server_uri,
            server_token: stored.server_token,
        };
        // Only where nothing has been written in the new shape: a config that has both
        // was saved by this version, and what it wrote under `plex` is the newer word.
        let (plex, server) = match stored.plex.is_empty() && !old.is_empty() {
            true => (old, stored.server.or(Some(Chosen::Plex))),
            false => (stored.plex, stored.server),
        };
        Self {
            client_id: stored.client_id,
            server,
            plex,
            jellyfin: stored.jellyfin,
            cast: stored.cast,
            settings: stored.settings,
        }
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
