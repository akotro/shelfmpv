//! Plex's LAN discovery, from the player's side.
//!
//! Plex servers and controllers find players by shouting `M-SEARCH` at a multicast
//! group and collecting the replies. Answering that is the whole job. It is also, less
//! obviously, what makes the web UI able to cast: a browser cannot send UDP, so it
//! relies on the server having done this for it.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::net::{lookup_host, UdpSocket};
use tokio::sync::oneshot;

const GROUP: Ipv4Addr = Ipv4Addr::new(239, 0, 0, 250);
/// Where players listen and are searched for.
const PLAYER_PORT: u16 = 32412;
/// Where a player announces its arrival and departure.
const REGISTER_PORT: u16 = 32413;
/// How often we say we are still here.
///
/// A server forgets a player it stops hearing from. Measured against a real one, a
/// registration made by a single announcement lasted about two and a half minutes, so
/// announcing once at startup - which is what this used to do, and what plex-mpv-shim
/// still does - keeps us listed only that long, and only on servers that go looking for
/// players of their own accord.
const ANNOUNCE_EVERY: Duration = Duration::from_secs(60);

use super::{Player, Shared};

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

/// Keep saying hello, answer searches until told to stop, then say goodbye.
///
/// The goodbye is why this takes a shutdown signal rather than being aborted: without
/// it we sit in cast menus as a player that is no longer there, until the server gets
/// round to noticing we have stopped answering.
pub async fn announce(
    socket: UdpSocket,
    player: Player,
    shared: Arc<Shared>,
    shutdown: oneshot::Receiver<()>,
) {
    let details = details(&player);
    let register = SocketAddr::V4(SocketAddrV4::new(GROUP, REGISTER_PORT));
    let hello = message(b"HELLO * HTTP/1.0", &details);

    let reply = message(b"HTTP/1.0 200 OK", &details);
    let mut ticker = tokio::time::interval(ANNOUNCE_EVERY);
    let mut shutdown = shutdown;
    let mut buffer = [0u8; 1024];
    loop {
        let (read, from) = tokio::select! {
            // The first tick lands straight away, so this is also the arrival.
            _ = ticker.tick() => {
                if let Err(e) = socket.send_to(&hello, register).await {
                    tracing::debug!("could not announce this player on the network: {e}");
                }
                tell(&socket, &hello, &shared.server_host()).await;
                continue;
            }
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

/// Tell one server directly that we are here.
///
/// Discovery is multicast, which a server never receives if it runs in a container's
/// own network namespace, or if the access point does not carry multicast from the
/// wireless side to the wired one. Both are ordinary. The same datagram aimed straight
/// at the server registers us just as well: measured against a real one, it listed the
/// player with nothing listening for searches at all.
async fn tell(socket: &UdpSocket, hello: &[u8], host: &str) {
    if host.is_empty() {
        return;
    }
    let found = match lookup_host((host, REGISTER_PORT)).await {
        Ok(found) => found,
        Err(e) => {
            tracing::debug!("could not look up {host} to announce ourselves to it: {e}");
            return;
        }
    };
    let Some(server) = pick(found) else {
        return;
    };
    match socket.send_to(hello, server).await {
        Ok(_) => tracing::debug!("announced ourselves to the server at {server}"),
        Err(e) => tracing::debug!("could not announce ourselves to {server}: {e}"),
    }
}

/// The first address that is on our own network.
///
/// An announcement carries no address of its own - the server reads it off the packet -
/// so telling a server across the internet about us would register something it could
/// never reach.
fn pick(mut found: impl Iterator<Item = SocketAddr>) -> Option<SocketAddr> {
    found.find(|server| nearby(server.ip()))
}

fn nearby(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_loopback(),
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

    fn address(text: &str) -> SocketAddr {
        text.parse().expect("an address")
    }

    #[test]
    fn a_server_on_our_own_network_is_worth_telling() {
        assert!(nearby(address("192.168.68.80:32413").ip()));
        assert!(nearby(address("10.88.0.3:32413").ip()));
        assert!(nearby(address("172.16.4.2:32413").ip()));
        assert!(nearby(address("127.0.0.1:32413").ip()));
    }

    /// An announcement carries no address, so a server reads ours off the packet. One
    /// across the internet would be registering something it cannot reach.
    #[test]
    fn a_server_somewhere_else_is_not() {
        assert!(!nearby(address("8.8.8.8:32413").ip()));
        assert!(!nearby(address("93.184.216.34:32413").ip()));
    }

    #[test]
    fn the_first_address_on_our_network_is_the_one_we_announce_to() {
        let found = [
            address("93.184.216.34:32413"),
            address("192.168.68.80:32413"),
            address("192.168.68.99:32413"),
        ];
        assert_eq!(
            pick(found.into_iter()),
            Some(address("192.168.68.80:32413"))
        );
    }

    #[test]
    fn a_server_we_can_only_reach_over_the_internet_is_left_alone() {
        let found = [address("93.184.216.34:32413")];
        assert_eq!(pick(found.into_iter()), None);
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
