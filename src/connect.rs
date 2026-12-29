use anyhow::{bail, Context, Result};

use crate::jellyfin;
use crate::plex::{self, Http};
use crate::server::Server;
use crate::state::{Chosen, JellyfinServer, PlexAccount, PlexServer, State};

pub enum Reached {
    Cache(Server),
    Discovery {
        server: Server,
        id: String,
        token: String,
    },
    Given(Server),
}

pub async fn reach(http: &Http, state: &State) -> Result<Reached> {
    if let Some(Chosen::Jellyfin(id)) = &state.server {
        let known = state.jellyfin.iter().find(|known| &known.id == id).context(
            "the Jellyfin server in use was never signed in to - run `shelfmpv login jellyfin <url>`",
        )?;
        return Ok(Reached::Given(jellyfin(state, known).await?.into()));
    }

    if let Some(server) = plex::discover::remembered(http, &state.plex).await {
        return Ok(Reached::Cache(server.into()));
    }
    let (server, token) = plex::discover::discover(http, &state.plex).await?;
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
pub async fn jellyfin(state: &State, known: &JellyfinServer) -> Result<jellyfin::Server> {
    let http = jellyfin::Http::new(&state.client_id)?;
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

pub fn remember(started_with: &State, base: &str, token: &str) -> Result<()> {
    edit_if_unchanged(started_with, |plex| plex.cache_connection(base, token))
}

pub fn remember_all(started_with: &State, servers: Vec<PlexServer>) -> Result<()> {
    edit_if_unchanged(started_with, |plex| plex.servers = servers)
}

fn edit_if_unchanged(started_with: &State, edit: impl FnOnce(&mut PlexAccount)) -> Result<()> {
    State::edit_latest(|current| {
        if current.client_id == started_with.client_id
            && current.server == started_with.server
            && current.plex == started_with.plex
        {
            edit(&mut current.plex);
        }
        Ok(())
    })?;
    Ok(())
}
