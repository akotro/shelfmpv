use std::collections::HashMap;

use anyhow::{bail, Context, Result};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tracing::Instrument;

use super::client::Resource;
use super::{Http, Server};
use crate::state::{PlexAccount, PlexServer, Route};

#[tracing::instrument(level = "debug", skip_all)]
pub async fn remembered(http: &Http, account: &PlexAccount) -> Option<Server> {
    let (base, token) = account.connection()?;
    let server = verified(http, account.server_id.as_deref()?, base, token).await;
    server
        .inspect_err(|e| tracing::debug!("could not verify remembered server: {e:#}"))
        .ok()
}

async fn verified(http: &Http, id: &str, base: &str, token: &str) -> Result<Server> {
    http.identify(base, id).await?;
    Ok(Server::new(
        http.clone(),
        base.to_string(),
        token.to_string(),
        Some(id.to_string()),
    ))
}

#[tracing::instrument(level = "debug", skip_all)]
pub async fn discover(http: &Http, account: &PlexAccount) -> Result<(Server, String)> {
    let resources = http.resources(account.token()?).await?;
    let resource = pick(&resources, account.server_id.as_deref())?;
    let (server, connection) = http.connect(resource).await?;
    Ok((server, connection.token))
}

/// Sends each server over `found` as soon as it answers, at its saved address or at one plex.tv
/// lists. A server is sent a second time, to replace the first, if it answered at a saved address
/// that is not local and plex.tv lists a better way to reach it. Returns every server on the
/// account, most preferred first, including the ones that could not be reached. Saved addresses may
/// still answer after it returns, most of all when plex.tv fails: `found` closes after the last one.
#[tracing::instrument(level = "debug", skip_all)]
pub async fn reach_all(
    http: &Http,
    account: &PlexAccount,
    found: mpsc::Sender<(PlexServer, Server)>,
) -> Result<Vec<PlexServer>> {
    let mut probes = HashMap::new();
    for known in account.servers.clone() {
        let (http, found, id) = (http.clone(), found.clone(), known.id.clone());
        let name = known.name.clone();
        let probe = async move {
            let saved = known.connection.as_ref().context("no address is saved")?;
            let server = verified(&http, &known.id, &saved.uri, &saved.token).await?;
            let _ = found.send((known, server)).await;
            Ok::<_, anyhow::Error>(())
        };
        probes.insert(id, (name, tokio::spawn(probe.in_current_span())));
    }

    let mut servers = Vec::new();
    let mut connects = JoinSet::new();
    let listed = match account.token() {
        Ok(token) => http.resources(token).await,
        Err(e) => Err(e),
    };
    if listed.is_err() {
        for (name, probe) in probes.drain().map(|(_, probe)| probe) {
            // Held until the warning is out, so that it comes before `found` closes.
            let found = found.clone();
            tokio::spawn(async move {
                if let Ok(Err(e)) = probe.await {
                    tracing::warn!("could not reach server '{name}': {e:#}");
                }
                drop(found);
            });
        }
    }
    for resource in listed? {
        let saved = (account.servers.iter())
            .find(|known| known.id == resource.client_identifier)
            .and_then(|known| known.connection.clone());
        let mut known = PlexServer {
            id: resource.client_identifier.clone(),
            name: resource.name.clone(),
            owned: resource.owned,
            connection: saved,
        };
        if let (Some(saved), Some(token)) = (&mut known.connection, &resource.access_token) {
            saved.token.clone_from(token);
        }
        let probe = probes.remove(&known.id);
        let http = http.clone();
        let connect = async move {
            let answered = match probe {
                Some((_, probe)) => matches!(probe.await, Ok(Ok(()))),
                None => false,
            };
            let in_use = (known.connection.as_ref())
                .filter(|_| answered)
                .map(|saved| saved.route);
            if in_use == Some(Route::Local) {
                return (known, None);
            }
            match http.connect(&resource).await {
                Ok((server, connection)) if in_use.is_none_or(|route| connection.route < route) => {
                    known.connection = Some(connection);
                    (known, Some(server))
                }
                Ok(_) => (known, None),
                Err(e) => {
                    if !answered {
                        tracing::warn!("{e:#}");
                    }
                    (known, None)
                }
            }
        };
        connects.spawn(connect.in_current_span());
    }
    while let Some(connect) = connects.join_next().await {
        let (known, server) = connect?;
        if let Some(server) = server {
            let _ = found.send((known.clone(), server)).await;
        }
        servers.push(known);
    }

    servers.sort_by_cached_key(|known| {
        let route = known.connection.as_ref().map(|saved| saved.route);
        let name = known.name.clone();
        (!known.owned, route.is_none(), route, name, known.id.clone())
    });
    Ok(servers)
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
            _ => bail!("multiple servers - pick one with `shelfmpv use-server <name>`"),
        },
    }
}
