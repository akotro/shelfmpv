use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tempfile::NamedTempFile;

use crate::config::Config;

const SIGN_IN_KEYS: [&str; 4] = ["client_id", "server", "plex", "jellyfin"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<Chosen>,
    #[serde(default, skip_serializing_if = "PlexAccount::is_empty")]
    pub plex: PlexAccount,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jellyfin: Vec<JellyfinServer>,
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all_servers: bool,
    /// Every server on the account as last seen, most preferred first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub servers: Vec<PlexServer>,
    #[serde(default, skip_serializing_if = "Pins::is_empty")]
    pub pins: Pins,
}

/// Which Plex libraries are on home, and how.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pins {
    /// The servers that `libraries` speaks for. Every library of another server is pinned.
    pub servers: Vec<String>,
    /// In the order they have on home. One that its server does not list now stays here.
    pub libraries: Vec<Pin>,
    /// Each library has its own rows on home, though there are several servers.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_library: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pin {
    pub server: String,
    pub library: String,
}

pub enum PinChange {
    Place {
        pin: Pin,
        to: PinPlace,
        /// The pinned libraries of all servers before the change, in the order they have on home.
        shown: Vec<Pin>,
    },
    ByLibrary(bool),
}

pub enum PinPlace {
    Off,
    /// After all others, unless it is pinned already.
    Last,
    /// Directly before this one, if both are still pinned.
    Before(Pin),
    /// Directly after this one, if both are still pinned.
    After(Pin),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlexServer {
    pub id: String,
    pub name: String,
    pub owned: bool,
    /// The connection that last answered, if any ever did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<PlexConnection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlexConnection {
    pub uri: String,
    pub token: String,
    pub route: Route,
}

/// How a Plex server is reached, best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Route {
    Local,
    Remote,
    Relay,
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

impl State {
    pub fn path() -> Result<PathBuf> {
        if let Some(path) = std::env::var_os("SHELFMPV_STATE") {
            return Ok(PathBuf::from(path));
        }
        let dirs = ProjectDirs::from("dev", "shelfmpv", "shelfmpv")
            .context("could not determine state directory")?;
        Ok(dirs
            .state_dir()
            .unwrap_or_else(|| dirs.data_local_dir())
            .join("state.json"))
    }

    pub fn load() -> Result<Self> {
        let path = storage_path()?;
        if let Some(state) = Self::read(&path)? {
            return Ok(state);
        }
        let _lock = lock(&path)?;
        if let Some(state) = Self::read(&path)? {
            return Ok(state);
        }
        let config = Config::path()?;
        let options = read_options(&config)?;
        if options.contains_key("client_id") {
            // The cause is left out because serde quotes the offending value, which may be a token.
            let state = Self::deserialize(&options)
                .ok()
                .with_context(|| format!("invalid sign-ins in {}", config.display()))?;
            state.save(&path)?;
            if let Err(e) = remove_sign_ins(&config, options, &path) {
                tracing::warn!(
                    error = format!("{e:#}"),
                    "sign-ins were copied to {} but could not be removed from {}",
                    path.display(),
                    config.display()
                );
            }
            return Ok(state);
        }
        let state = Self {
            client_id: uuid::Uuid::new_v4().to_string(),
            server: None,
            plex: PlexAccount::default(),
            jellyfin: Vec::new(),
        };
        state.save(&path)?;
        Ok(state)
    }

    pub fn warn_about_sign_ins_in_config() -> Result<()> {
        if !Self::path()?.exists() {
            return Ok(());
        }
        // Another process may be between its two writes. A lock that cannot be taken must not stop a read-only run.
        let _lock = lock(&storage_path()?);
        let config = Config::path()?;
        let options = read_options(&config)?;
        let left: Vec<_> = SIGN_IN_KEYS
            .into_iter()
            .filter(|key| options.contains_key(*key))
            .collect();
        if !left.is_empty() {
            tracing::warn!(
                "ignoring old sign-ins in {}, remove these keys from it: {}",
                config.display(),
                left.join(", ")
            );
        }
        Ok(())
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
        let before = Self::read(&path)?.context("state file was removed; retry")?;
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
                    && current.plex.all_servers == self.plex.all_servers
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
        self.plex.all_servers = false;
        self.server = Some(Chosen::Plex);
    }

    pub fn choose_all_plex(&mut self, primary: &str) {
        self.choose_plex(primary);
        self.plex.all_servers = true;
    }

    pub fn uses_all_plex(&self) -> bool {
        self.plex.all_servers && !matches!(self.server, Some(Chosen::Jellyfin(_)))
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

impl Pins {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// What to sort a library by, if it is pinned.
    pub fn place(&self, server: &str, library: &str) -> Option<usize> {
        if !self.servers.iter().any(|known| known == server) {
            return Some(self.libraries.len());
        }
        (self.libraries.iter()).position(|pin| pin.server == server && pin.library == library)
    }

    pub fn apply(&mut self, change: &PinChange) {
        let (pin, to, shown) = match change {
            PinChange::Place { pin, to, shown } => (pin, to, shown),
            PinChange::ByLibrary(by_library) => {
                self.by_library = *by_library;
                return;
            }
        };
        let covered = self.servers.clone();
        for pin in (shown.iter()).filter(|pin| !covered.contains(&pin.server)) {
            if !self.servers.contains(&pin.server) {
                self.servers.push(pin.server.clone());
            }
            self.libraries.push(pin.clone());
        }
        let place = |wanted: &Pin| self.libraries.iter().position(|pin| pin == wanted);
        let from = place(pin);
        match to {
            PinPlace::Off => self.libraries.retain(|known| known != pin),
            PinPlace::Last if from.is_none() => self.libraries.push(pin.clone()),
            PinPlace::Last => {}
            PinPlace::Before(other) | PinPlace::After(other) => {
                let (Some(from), Some(other)) = (from, place(other)) else {
                    return;
                };
                let pin = self.libraries.remove(from);
                let other = other - usize::from(from < other);
                let after = matches!(to, PinPlace::After(_));
                self.libraries.insert(other + usize::from(after), pin);
            }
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

    /// Another account's token would let an edit here change that user's things.
    pub fn ensure_signed_in_with(&self, token: Option<&str>) -> Result<()> {
        ensure!(
            self.token.as_deref() == token,
            "the plex.tv sign-in has changed - restart shelfmpv to use it"
        );
        Ok(())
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

    pub fn select_server(&mut self, id: &str) {
        if self.server_id.as_deref() != Some(id) {
            self.clear_connection();
        }
        self.server_id = Some(id.to_string());
    }
}

fn read_options(config: &Path) -> Result<Map<String, Value>> {
    match fs::read(config) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", config.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
        Err(e) => Err(e).with_context(|| format!("reading {}", config.display())),
    }
}

fn remove_sign_ins(config: &Path, mut options: Map<String, Value>, state: &Path) -> Result<()> {
    // Without this, a power cut could keep the new config but not the new state file.
    if cfg!(unix) {
        let state = state.canonicalize()?;
        fs::File::open(state.parent().context("state path has no parent")?)?.sync_all()?;
    }

    let target = config.canonicalize()?;
    ensure!(
        read_options(&target)? == options,
        "it changed while its sign-ins were being moved"
    );
    options.retain(|key, _| !SIGN_IN_KEYS.contains(&key.as_str()));
    let json = serde_json::to_vec_pretty(&options)?;
    replace(&target, |file| file.write_all(&json))?;
    let _ = fs::remove_file(target.with_added_extension("lock"));
    Ok(())
}

fn storage_path() -> Result<PathBuf> {
    let path = State::path()?;
    if path.is_symlink() {
        return path
            .canonicalize()
            .with_context(|| format!("resolving {}", path.display()));
    }
    Ok(path)
}

fn lock(path: &Path) -> Result<fs::File> {
    let dir = path.parent().context("state path has no parent")?;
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
    let mut tmp = NamedTempFile::new_in(path.parent().context("state path has no parent")?)?;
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
        let path = dir.path().join("state.json");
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

    #[test]
    fn a_config_changed_during_the_move_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.json");
        let state = dir.path().join("state.json");
        let lock = dir.path().join("config.json.lock");
        fs::write(&state, "{}").unwrap();
        fs::write(&lock, "").unwrap();
        fs::write(&config, r#"{ "client_id": "id", "mouse": true }"#).unwrap();
        let moved = read_options(&config).unwrap();
        let changed = r#"{ "client_id": "id", "mouse": false }"#;
        fs::write(&config, changed).unwrap();

        assert!(remove_sign_ins(&config, moved, &state).is_err());

        assert_eq!(fs::read_to_string(&config).unwrap(), changed);
        assert!(lock.exists());
    }
}
