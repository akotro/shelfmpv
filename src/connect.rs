//! Reaching the configured server, preferring the address last known to work.

use anyhow::{bail, Context, Result};

use crate::config::Config;
use crate::plex::client::Resource;
use crate::plex::{Http, Server};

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
    if let Some((base, token)) = cfg.connection() {
        if let Some(identity) = http.identify(base, token).await {
            let server = Server::new(
                http.clone(),
                base.to_string(),
                token.to_string(),
                identity.machine_identifier,
            );
            return Ok(Reached::Cache(server));
        }
        tracing::debug!(uri = %base, "remembered address did not answer, asking plex.tv");
    }

    let (server, token) = discover(http, cfg).await?;
    Ok(Reached::Discovery { server, token })
}

/// Ask plex.tv where the server is, ignoring anything already remembered.
pub async fn discover(http: &Http, cfg: &Config) -> Result<(Server, String)> {
    let resources = http.resources(cfg.token()?).await?;
    let resource = pick(&resources, cfg.server_id.as_deref())?;
    let server = http.connect(resource).await?;
    let token = resource
        .access_token
        .clone()
        .context("server resource has no accessToken")?;
    Ok((server, token))
}

fn pick<'a>(resources: &'a [Resource], server_id: Option<&str>) -> Result<&'a Resource> {
    match server_id {
        Some(id) => resources
            .iter()
            .find(|resource| resource.client_identifier == id)
            .with_context(|| format!("saved server {id} is no longer available")),
        None => match resources {
            [only] => Ok(only),
            [] => bail!("no servers on this account"),
            _ => bail!("multiple servers - pick one with `plexmpv use-server <name>`"),
        },
    }
}

/// Write a rediscovered address down, re-reading first: the run may have switched servers
/// since the refresh started, and saving a stale snapshot would put the old one back.
pub fn remember(started_with: &Config, base: &str, token: &str) -> Result<()> {
    let mut cfg = Config::load()?;
    if cfg.server_id != started_with.server_id || cfg.connection() == Some((base, token)) {
        return Ok(());
    }

    cfg.cache_connection(base, token);
    cfg.save()?;
    tracing::debug!(uri = %base, "remembered a new address");
    Ok(())
}
