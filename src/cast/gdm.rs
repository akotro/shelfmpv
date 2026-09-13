//! Plex's LAN discovery, from the player's side.
//!
//! Plex servers and controllers find players by shouting `M-SEARCH` at a multicast
//! group and collecting the replies. Answering that is the whole job. It is also, less
//! obviously, what makes the web UI able to cast: a browser cannot send UDP, so it
//! relies on the server having done this for it.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};

use anyhow::{Context, Result};
use tokio::net::UdpSocket;
use tokio::sync::oneshot;

const GROUP: Ipv4Addr = Ipv4Addr::new(239, 0, 0, 250);
/// Where players listen and are searched for.
const PLAYER_PORT: u16 = 32412;
/// Where a player announces its arrival and departure.
const REGISTER_PORT: u16 = 32413;

use super::Player;

pub async fn bind(interface: Ipv4Addr) -> Result<UdpSocket> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, PLAYER_PORT))
        .await
        .with_context(|| format!("could not bind udp port {PLAYER_PORT}"))?;
    socket
        .join_multicast_v4(GROUP, interface)
        .with_context(|| format!("could not join the plex discovery group on {interface}"))?;
    // Discovery is link-local in practice, but Plex uses the maximum and a lower value
    // would silently drop us on networks that route between segments.
    socket.set_multicast_ttl_v4(255)?;
    Ok(socket)
}

/// Say hello, answer searches until told to stop, then say goodbye.
///
/// The goodbye is why this takes a shutdown signal rather than being aborted: without
/// it we sit in cast menus as a player that is no longer there, until the server gets
/// round to noticing we have stopped answering.
pub async fn announce(socket: UdpSocket, player: Player, shutdown: oneshot::Receiver<()>) {
    let details = details(&player);
    let register = SocketAddr::V4(SocketAddrV4::new(GROUP, REGISTER_PORT));

    if let Err(e) = socket
        .send_to(&message(b"HELLO * HTTP/1.0", &details), register)
        .await
    {
        tracing::warn!("could not announce this player on the network: {e}");
    }

    let reply = message(b"HTTP/1.0 200 OK", &details);
    let mut shutdown = shutdown;
    let mut buffer = [0u8; 1024];
    loop {
        let (read, from) = tokio::select! {
            received = socket.recv_from(&mut buffer) => match received {
                Ok(received) => received,
                Err(e) => {
                    tracing::warn!("stopped answering discovery requests: {e}");
                    break;
                }
            },
            _ = &mut shutdown => break,
        };

        if !is_search(&buffer[..read]) {
            continue;
        }
        tracing::debug!("answering a discovery request from {from}");
        if let Err(e) = socket.send_to(&reply, from).await {
            tracing::debug!("could not answer {from}: {e}");
        }
    }

    if let Err(e) = socket
        .send_to(&message(b"BYE * HTTP/1.0", &details), register)
        .await
    {
        tracing::debug!("could not announce leaving: {e}");
    }
}

/// Plex sends `M-SEARCH * HTTP/1.0`, but has used 1.1 too, so the version is not
/// matched on.
fn is_search(datagram: &[u8]) -> bool {
    datagram.starts_with(b"M-SEARCH * HTTP/1.")
}

fn message(line: &[u8], details: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(line.len() + details.len() + 1);
    out.extend_from_slice(line);
    out.push(b'\n');
    out.extend_from_slice(details);
    out
}

/// The player's details, in the header-shaped format GDM uses. This has to agree with
/// what `/resources` says, or a controller treats the two as different players.
fn details(player: &Player) -> Vec<u8> {
    let fields = [
        ("Name", player.name.as_str()),
        ("RawName", player.name.as_str()),
        ("Port", &player.port.to_string()),
        ("Content-Type", "plex/media-player"),
        ("Product", player.product()),
        ("Protocol", "plex"),
        ("Protocol-Version", "1"),
        ("Protocol-Capabilities", player.capabilities()),
        ("Version", player.version()),
        ("Resource-Identifier", player.id.as_str()),
        ("Device-Class", "pc"),
    ];
    fields
        .iter()
        .map(|(key, value)| format!("{key}: {value}"))
        .collect::<Vec<_>>()
        .join("\n")
        .into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player() -> Player {
        Player::new("player-uuid", "workshop", 3005)
    }

    #[test]
    fn a_search_is_recognised_whatever_http_version_it_claims() {
        assert!(is_search(b"M-SEARCH * HTTP/1.0\r\n\r\n"));
        assert!(is_search(b"M-SEARCH * HTTP/1.1\r\n\r\n"));
    }

    #[test]
    fn our_own_announcements_are_not_mistaken_for_searches() {
        assert!(!is_search(b"HELLO * HTTP/1.0\nName: workshop"));
        assert!(!is_search(b"BYE * HTTP/1.0\nName: workshop"));
        assert!(!is_search(b"HTTP/1.0 200 OK\nName: workshop"));
    }

    #[test]
    fn the_details_say_where_to_reach_the_control_server() {
        let details = String::from_utf8(details(&player())).unwrap();
        assert!(details.contains("Port: 3005"), "{details}");
        assert!(
            details.contains("Content-Type: plex/media-player"),
            "{details}"
        );
        assert!(
            details.contains("Resource-Identifier: player-uuid"),
            "{details}"
        );
    }

    #[test]
    fn a_reply_leads_with_its_status_line_and_then_the_details() {
        let reply = message(b"HTTP/1.0 200 OK", &details(&player()));
        let reply = String::from_utf8(reply).unwrap();
        let mut lines = reply.lines();
        assert_eq!(lines.next(), Some("HTTP/1.0 200 OK"));
        assert_eq!(lines.next(), Some("Name: workshop"));
    }
}
