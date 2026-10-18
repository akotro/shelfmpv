use anyhow::{bail, Context, Result};

use super::client::Resource;
use super::{Http, Server};
use crate::config::PlexAccount;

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
