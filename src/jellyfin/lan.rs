use std::collections::HashSet;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::Deserialize;
use tokio::net::UdpSocket;

const PORT: u16 = 7359;
const QUESTION: &[u8] = b"who is JellyfinServer?";
const LISTEN: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Found {
    pub address: String,
    pub id: String,
    pub name: String,
}

pub async fn discover() -> Result<Vec<Found>> {
    let socket = UdpSocket::bind(("0.0.0.0", 0))
        .await
        .context("opening a socket to look for servers")?;
    socket.set_broadcast(true)?;
    socket
        .send_to(QUESTION, ("255.255.255.255", PORT))
        .await
        .context("asking the network for Jellyfin servers")?;

    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let mut buffer = [0u8; 2048];
    let deadline = tokio::time::Instant::now() + LISTEN;
    // A server with several interfaces may answer once on each.
    while let Ok(Ok((len, _))) =
        tokio::time::timeout_at(deadline, socket.recv_from(&mut buffer)).await
    {
        match serde_json::from_slice::<Found>(&buffer[..len]) {
            Ok(server) if seen.insert(server.id.clone()) => found.push(server),
            Ok(_) => {}
            Err(e) => tracing::debug!(error = %e, "an unreadable answer to discovery"),
        }
    }
    Ok(found)
}
