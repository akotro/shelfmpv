//! Reaching the configured server, preferring the address last known to work.
//!
//! How a server is found is each backend's own business - Plex asks plex.tv, Jellyfin is
//! told - so this is only the order of trying: the remembered address first, because it
//! costs one request, and finding the server afresh only when that fails.

use anyhow::{bail, Context, Result};

use crate::config::{Chosen, Config, JellyfinServer};
use crate::jellyfin;
use crate::plex::{self, Http};
use crate::server::Server;

/// How the server was reached. A cached hit is what lets startup skip plex.tv entirely,
/// and is also what makes a background refresh worth doing; a fresh discovery is what
/// needs writing down. An address the viewer gave has neither: there is nothing to
/// rediscover and nothing new to write.
pub enum Reached {
    Cache(Server),
    Discovery { server: Server, token: String },
    Given(Server),
}

impl Reached {
    pub fn into_server(self) -> Server {
        match self {
            Reached::Cache(server) | Reached::Given(server) => server,
            Reached::Discovery { server, .. } => server,
        }
    }
}

pub async fn reach(http: &Http, cfg: &Config) -> Result<Reached> {
    // Nothing chosen is a Plex account not yet signed in to, or signed in with no server
    // picked; either way the Plex path is what says which command fixes it.
    if let Some(Chosen::Jellyfin(id)) = &cfg.server {
        let known = cfg.jellyfin.iter().find(|known| &known.id == id).context(
            "the Jellyfin server in use was never signed in to - run `shelfmpv login jellyfin <url>`",
        )?;
        return Ok(Reached::Given(jellyfin(cfg, known).await?.into()));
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

/// A Jellyfin server at the address it was signed in to, once it has said it is still the
/// same server. A different one at that address would not know the token, and would say
/// so far less helpfully than this does.
pub async fn jellyfin(cfg: &Config, known: &JellyfinServer) -> Result<jellyfin::Server> {
    let http = jellyfin::Http::new(&cfg.client_id)?;
    let info = http.info(&known.base).await?;
    if info.id != known.id {
        bail!(
            "{} is now a different Jellyfin server from the '{}' signed in to - \
             run `shelfmpv login jellyfin {}` to sign in to it",
            known.base,
            known.name,
            known.base
        );
    }
    Ok(jellyfin::Server::new(
        http,
        known.base.clone(),
        known.id.clone(),
        known.user_id.clone(),
        known.token.clone(),
    ))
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
