use anyhow::{bail, Context, Result};

use crate::config::{Chosen, Config, JellyfinServer};
use crate::jellyfin;
use crate::plex::{self, Http};
use crate::server::Server;

pub enum Reached {
    Cache(Server),
    Discovery {
        server: Server,
        id: String,
        token: String,
    },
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
        id: server
            .machine_id
            .clone()
            .context("missing Plex server identity")?,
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

pub fn remember(started_with: &Config, base: &str, token: &str) -> Result<()> {
    Config::edit_latest(|current| {
        if current.client_id == started_with.client_id
            && current.server == started_with.server
            && current.plex == started_with.plex
        {
            current.plex.cache_connection(base, token);
        }
        Ok(())
    })?;
    Ok(())
}
