//! The server's own change feed. Jellyfin publishes it over a WebSocket, which it also
//! expects to be kept alive from our end: a socket that goes a minute without hearing from
//! us is taken for lost and quietly stops being sent anything.

use std::time::Duration;

use anyhow::{bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;

use super::Server;
use crate::cast::{self, Remote};
use crate::event::Msg;
use crate::media::events::{Debounce, News};

/// Where the socket lives, under wherever the server does.
const SOCKET: &str = "socket";

/// What to subscribe the session list with: no delay, then at most one push every second
/// and a half. The server pushes only when a session starts, moves on or stops, so an idle
/// server sends nothing at all.
const SESSIONS: &str = "0,1500";

/// How often to say we are still here, until the server says how often it wants to hear
/// it. Half the minute it waits before giving up on us, which is what it will ask for.
const KEEPALIVE: Duration = Duration::from_secs(30);

/// The server answers every keepalive, so a socket this silent has died in a way that
/// never reached us as an error.
const SILENCE: Duration = Duration::from_secs(75);

/// Opening the socket is one request, and a server that does not answer it is not going
/// to.
const CONNECT: Duration = Duration::from_secs(15);

/// How long to leave the server alone after the socket drops.
const RETRY: Duration = Duration::from_secs(5);

/// Watch until the receiver goes away, opening the socket again whenever it closes.
pub async fn listen(server: Server, tx: mpsc::Sender<Msg>) {
    while !tx.is_closed() {
        if let Err(e) = follow(&server, &tx).await {
            tracing::debug!("event socket ended: {e:#}");
        }
        tokio::time::sleep(RETRY).await;
    }
}

async fn follow(server: &Server, tx: &mpsc::Sender<Msg>) -> Result<()> {
    let mut request = socket_url(&server.base)?
        .as_str()
        .into_client_request()
        .context("the server's address does not make a socket address")?;
    // The same header every request carries. Not the token in the query, which is how a
    // browser has to do it and which puts the token in every proxy's log.
    request.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&server.authorization())?,
    );
    let (mut socket, _) = tokio::time::timeout(CONNECT, tokio_tungstenite::connect_async(request))
        .await
        .context("opening the event socket took too long")?
        .context("opening the event socket")?;

    // The Now Playing screen is the one list the other news does not cover: a session
    // part way through changes nobody's user data.
    socket
        .send(message("SessionsStart", json!(SESSIONS)))
        .await?;

    // After the socket and not before: the session a controller sees is the one the
    // socket belongs to, and capabilities told to a session that has since lost its
    // socket are forgotten with it. So this is said again on every reconnect.
    if server.casting {
        if let Err(e) = server.offer().await {
            tracing::warn!("controllers will not find this player: {e:#}");
        }
    }

    let mut every = KEEPALIVE;
    let mut keepalive = Instant::now() + every;
    let mut heard = Instant::now();
    let mut debounce = Debounce::default();

    loop {
        let frame = tokio::select! {
            _ = tokio::time::sleep_until(keepalive) => {
                socket.send(message("KeepAlive", Value::Null)).await?;
                keepalive = Instant::now() + every;
                continue;
            }
            _ = tokio::time::sleep_until(heard + SILENCE) => bail!("the event socket went quiet"),
            frame = socket.next() => frame,
        };
        let Some(frame) = frame else { return Ok(()) };
        heard = Instant::now();
        let text = match frame? {
            Message::Text(text) => text,
            Message::Close(_) => return Ok(()),
            // Pings are answered by the socket itself.
            _ => continue,
        };

        match read(&text) {
            Heard::KeepAlive(asked) => {
                every = asked;
                keepalive = keepalive.min(Instant::now() + every);
            }
            Heard::Remote(remote) if server.casting => {
                tracing::debug!(?remote, "a controller asks");
                if tx.send(Msg::Cast(remote)).await.is_err() {
                    return Ok(());
                }
            }
            Heard::Remote(_) => {}
            Heard::News(news) => {
                let Some(news) = debounce.admit(news, Instant::now()) else {
                    continue;
                };
                tracing::debug!(?news, "the server says something we show has changed");
                if tx.send(news.into()).await.is_err() {
                    return Ok(());
                }
            }
            // Deliberately to the reconnect path, rather than waiting to notice the silence.
            Heard::Leaving => bail!("the server is restarting"),
            Heard::Nothing => {}
        }
    }
}

impl Server {
    /// Say this player can be controlled, and what it can be told to do.
    async fn offer(&self) -> Result<()> {
        self.request(reqwest::Method::POST, "/Sessions/Capabilities/Full")
            .json(&cast::jellyfin::capabilities())
            .send()
            .await
            .context("POST /Sessions/Capabilities/Full")?
            .error_for_status()?;
        Ok(())
    }
}

/// The socket's address: the server's own, as `ws` or `wss`, with the socket's path after
/// whatever path the server lives under.
fn socket_url(base: &str) -> Result<url::Url> {
    let mut url = url::Url::parse(base).with_context(|| format!("{base} is not an address"))?;
    let scheme = match url.scheme() {
        "https" => "wss",
        "http" => "ws",
        other => bail!("cannot open a socket to a {other} address"),
    };
    // Both are schemes the url crate treats as special, so swapping one for the other is
    // allowed.
    url.set_scheme(scheme)
        .map_err(|()| anyhow::anyhow!("cannot open a socket to {base}"))?;
    let path = format!("{}/{SOCKET}", url.path().trim_end_matches('/'));
    url.set_path(&path);
    url.set_query(None);
    Ok(url)
}

fn message(kind: &str, data: Value) -> Message {
    Message::text(json!({ "MessageType": kind, "Data": data }).to_string())
}

/// What one message from the server amounts to.
#[derive(Debug, PartialEq)]
enum Heard {
    /// Keep the socket alive this often.
    KeepAlive(Duration),
    News(News),
    /// A controller's command, passed on by the server.
    Remote(Remote),
    /// The server is going away, and the socket with it.
    Leaving,
    Nothing,
}

fn read(text: &str) -> Heard {
    let Ok(message) = serde_json::from_str::<Value>(text) else {
        return Heard::Nothing;
    };
    let kind = message["MessageType"].as_str().unwrap_or_default();
    tracing::trace!(kind, "the event socket says");
    match kind {
        // `Data` is how long the server waits before giving up on us, in seconds, and
        // half of it leaves room for one keepalive to be late.
        "ForceKeepAlive" => {
            let timeout = message["Data"]
                .as_f64()
                .unwrap_or(KEEPALIVE.as_secs_f64() * 2.0);
            Heard::KeepAlive(Duration::from_secs_f64((timeout / 2.0).max(1.0)))
        }
        // Played, unplayed, a position settled by a stop, a favourite. The message says
        // which items and what they now hold, and the screen is asked again instead: it
        // carries the parent of each changed item as well, it arrives for our own changes
        // as much as anyone's, and a bulk change runs to hundreds of entries. Asking again
        // is right in all three cases, where patching rows in place would need each of
        // them handled.
        //
        // A position reported mid-play is not a change of user data, so another client
        // part way through a film says nothing here until it stops.
        "UserDataChanged" => Heard::News(News::Settled),
        // Items added, removed or updated. The server gathers these up before sending.
        "LibraryChanged" => Heard::News(News::Settled),
        "Sessions" => Heard::News(News::Playing),
        "ServerRestarting" | "ServerShuttingDown" => Heard::Leaving,
        kind => {
            cast::jellyfin::remote(kind, &message["Data"]).map_or(Heard::Nothing, Heard::Remote)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_socket_lives_under_the_server_whichever_way_it_is_reached() {
        let url = |base: &str| socket_url(base).expect("an address").to_string();
        assert_eq!(url("https://jf.example"), "wss://jf.example/socket");
        assert_eq!(url("http://10.0.0.2:8096/"), "ws://10.0.0.2:8096/socket");
        assert_eq!(
            url("https://example.org/jellyfin/"),
            "wss://example.org/jellyfin/socket"
        );
        assert!(socket_url("ftp://example.org").is_err());
    }

    #[test]
    fn keeping_alive_is_at_half_the_time_the_server_waits() {
        let heard = read(r#"{"MessageType":"ForceKeepAlive","Data":60}"#);
        assert_eq!(heard, Heard::KeepAlive(Duration::from_secs(30)));
        // Never so often it would be a flood.
        let heard = read(r#"{"MessageType":"ForceKeepAlive","Data":0}"#);
        assert_eq!(heard, Heard::KeepAlive(Duration::from_secs(1)));
    }

    #[test]
    fn what_the_server_says_is_news_of_the_kind_the_screens_act_on() {
        let kind = |kind: &str| read(&format!(r#"{{"MessageType":"{kind}","Data":{{}}}}"#));
        assert_eq!(kind("UserDataChanged"), Heard::News(News::Settled));
        assert_eq!(kind("LibraryChanged"), Heard::News(News::Settled));
        assert_eq!(kind("Sessions"), Heard::News(News::Playing));
        assert_eq!(kind("ServerRestarting"), Heard::Leaving);
        assert_eq!(kind("ServerShuttingDown"), Heard::Leaving);
        // Its answer to our keepalive, and a command that makes no sense.
        assert_eq!(kind("KeepAlive"), Heard::Nothing);
        assert_eq!(kind("Play"), Heard::Nothing);
        assert_eq!(
            read(r#"{"MessageType":"Playstate","Data":{"Command":"Stop"}}"#),
            Heard::Remote(Remote::Stop)
        );
        assert_eq!(read("not json"), Heard::Nothing);
    }
}
