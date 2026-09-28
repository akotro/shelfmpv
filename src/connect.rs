//! Reaching the configured server, preferring the address last known to work.
//!
//! How a server is found is each backend's own business - Plex asks plex.tv - so this is
//! only the order of trying: the remembered address first, because it costs one request,
//! and finding the server afresh only when that fails.

use anyhow::{bail, Result};

use crate::config::{Chosen, Config};
use crate::plex::{self, Http};
use crate::server::Server;

/// How the server was reached. A cached hit is what lets startup skip plex.tv entirely,
/// and is also what makes a background refresh worth doing; a fresh discovery is what
/// needs writing down.
pub enum Reached {
    Cache(Server),
    Discovery { server: Server, token: String },
}

impl Reached {
    pub fn into_server(self) -> Server {
        match self {
            Reached::Cache(server) => server,
            Reached::Discovery { server, .. } => server,
        }
    }
}

pub async fn reach(http: &Http, cfg: &Config) -> Result<Reached> {
    // Nothing chosen is a Plex account not yet signed in to, or signed in with no server
    // picked; either way the Plex path is what says which command fixes it.
    match &cfg.server {
        None | Some(Chosen::Plex) => {}
        Some(Chosen::Jellyfin(_)) => bail!("Jellyfin servers cannot be reached yet"),
    }

    if let Some(server) = plex::discover::remembered(http, &cfg.plex).await {
        return Ok(Reached::Cache(server.into()));
    }
    let (server, token) = plex::discover::discover(http, &cfg.plex).await?;
    Ok(Reached::Discovery {
        server: server.into(),
        token,
    })
}

/// Write a rediscovered address down, re-reading first: the run may have switched servers
/// since the refresh started, and saving a stale snapshot would put the old one back.
pub fn remember(started_with: &Config, base: &str, token: &str) -> Result<()> {
    let mut cfg = Config::load()?;
    if cfg.plex.server_id != started_with.plex.server_id
        || cfg.plex.connection() == Some((base, token))
    {
        return Ok(());
    }

    cfg.plex.cache_connection(base, token);
    cfg.save()?;
    tracing::debug!(uri = %base, "remembered a new address");
    Ok(())
}
