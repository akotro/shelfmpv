use std::collections::VecDeque;

use anyhow::{bail, Context, Result};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::cast::plex::Target;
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

type Answer = (PlexServer, plex::Server);

/// Every Plex server on the account, handed over one by one as they answer.
pub struct Reaching {
    pub http: Http,
    pub state: State,
    /// Received, but not yet returned by `next`.
    early: VecDeque<Answer>,
    found: mpsc::Receiver<Answer>,
    listing: JoinHandle<Result<Vec<PlexServer>>>,
    listed: Option<Vec<PlexServer>>,
}

impl Reaching {
    pub fn start(http: Http, state: State) -> Self {
        let (tx, found) = mpsc::channel(8);
        let (asking, account) = (http.clone(), state.plex.clone());
        let listing =
            tokio::spawn(async move { plex::discover::reach_all(&asking, &account, tx).await });
        Self {
            http,
            state,
            early: VecDeque::new(),
            found,
            listing,
            listed: None,
        }
    }

    /// Waits for one to answer, which `next` then returns.
    pub async fn any(&mut self) -> Result<()> {
        let Some(first) = self.found.recv().await else {
            self.list().await?;
            bail!("none of the Plex servers on this account could be reached");
        };
        self.early.push_back(first);
        Ok(())
    }

    /// Every server on the account, which takes until all of them were tried.
    pub async fn list(&mut self) -> Result<Vec<PlexServer>> {
        while let Some(answer) = self.found.recv().await {
            self.early.push_back(answer);
        }
        if self.listed.is_none() {
            self.listed = Some((&mut self.listing).await??);
        }
        Ok(self.listed.clone().unwrap_or_default())
    }

    /// Saves the choice of all servers, and the list if it is known. Without a primary, the most
    /// preferred server becomes it, which takes the list.
    pub async fn choose(&mut self) -> Result<()> {
        let primary = match &self.state.plex.server_id {
            Some(id) => id.clone(),
            None => {
                let first = self.list().await?.into_iter().next();
                first.context("no servers on this account")?.id
            }
        };
        self.state = self.state.update(|current| {
            current.choose_all_plex(&primary);
            if let Some(listed) = &self.listed {
                current.plex.servers.clone_from(listed);
            }
        })?;
        Ok(())
    }

    pub async fn next(&mut self) -> Option<Answer> {
        match self.early.pop_front() {
            Some(first) => Some(first),
            None => self.found.recv().await,
        }
    }

    /// Saves and returns the whole list.
    pub async fn finish(mut self) -> Result<Vec<PlexServer>> {
        let servers = self.list().await?;
        remember_all(&self.state, servers.clone())?;
        Ok(servers)
    }

    /// The primary, at the address it last answered at.
    pub fn cast_target(&self) -> Target {
        let account = &self.state.plex;
        let id = account.server_id.as_deref().unwrap_or_default();
        let saved = (account.servers.iter())
            .find(|known| known.id == id)
            .and_then(|known| known.connection.as_ref());
        let base = saved
            .map(|saved| &saved.uri)
            .or(account.server_uri.as_ref());
        Target::new(id, base.map_or("", String::as_str))
    }
}

#[tracing::instrument(level = "debug", skip_all)]
pub async fn jellyfin(state: &State, known: &JellyfinServer) -> Result<jellyfin::Server> {
    let http = jellyfin::Http::new(&state.client_id)?;
    let info = http.info(&known.base).await?;
    if info.id != known.id {
        let shown = jellyfin::shown(&known.base);
        bail!(
            "{shown} is now a different Jellyfin server from the '{}' signed in to - \
             run `shelfmpv login jellyfin {shown}` to sign in to it",
            known.name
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
        // The viewer can pin a library while the servers are looked for.
        let started_plex = PlexAccount {
            pins: current.plex.pins.clone(),
            ..started_with.plex.clone()
        };
        if current.client_id == started_with.client_id
            && current.server == started_with.server
            && current.plex == started_plex
        {
            edit(&mut current.plex);
        }
        Ok(())
    })?;
    Ok(())
}
