//! Finding the chosen Plex server: at the address it last answered on, or by asking
//! plex.tv where it is now. Only Plex has a directory to ask, so this half of connecting
//! is Plex's alone.

use anyhow::{bail, Context, Result};

use super::client::Resource;
use super::{Http, Server};
use crate::config::PlexAccount;

/// The server at the remembered address, if it is still there and still the same server.
/// Nothing if no address was remembered, or if it no longer answers.
#[tracing::instrument(level = "debug", skip_all)]
pub async fn remembered(http: &Http, account: &PlexAccount) -> Option<Server> {
    let (base, token) = account.connection()?;
    match http.identify(base, token).await {
        Some(identity) => Some(Server::new(
            http.clone(),
            base.to_string(),
            token.to_string(),
            identity.machine_identifier,
        )),
        None => {
            tracing::debug!(uri = %base, "remembered address did not answer");
            None
        }
    }
}

/// Ask plex.tv where the server is, ignoring anything already remembered. Hands back the
/// server's own token beside it, since that is what has to be remembered with the address.
#[tracing::instrument(level = "debug", skip_all)]
pub async fn discover(http: &Http, account: &PlexAccount) -> Result<(Server, String)> {
    let resources = http.resources(account.token()?).await?;
    let resource = pick(&resources, account.server_id.as_deref())?;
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
            _ => bail!("multiple servers - pick one with `shelfmpv use-server <name>`"),
        },
    }
}
