use anyhow::{bail, Context, Result};

use crate::config::{Chosen, Config, JellyfinServer};
use crate::jellyfin;
use crate::plex::{self, Http};
use crate::server::Server;

pub enum Reached {
    Cache(Server),
    Discovery { server: Server, token: String },
    Given(Server),
}

pub async fn reach(http: &Http, cfg: &Config) -> Result<Reached> {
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

#[tracing::instrument(level = "debug", skip_all)]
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

/// Re-read first: the run may have switched servers since the refresh started, and a stale snapshot would put the old one back.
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
