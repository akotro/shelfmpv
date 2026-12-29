use std::time::Duration;

use anyhow::{bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;

use super::{shown, Server};
use crate::cast::{self, Remote};
use crate::event::Msg;
use crate::media::events::{Debounce, News};
use crate::media::ServerId;

const SOCKET: &str = "socket";

const SESSIONS: &str = "0,1500";

const KEEPALIVE: Duration = Duration::from_secs(30);

// The server answers every keepalive; a silent socket has died without an error reaching us.
const SILENCE: Duration = Duration::from_secs(75);

const CONNECT: Duration = Duration::from_secs(15);

const RETRY: Duration = Duration::from_secs(5);

pub async fn listen(server: Server, id: ServerId, tx: mpsc::Sender<Msg>) {
    while !tx.is_closed() {
        if let Err(e) = follow(&server, id, &tx).await {
            tracing::debug!("event socket ended: {e:#}");
        }
        tokio::time::sleep(RETRY).await;
    }
}

async fn follow(server: &Server, id: ServerId, tx: &mpsc::Sender<Msg>) -> Result<()> {
    let mut request = socket_url(&server.base)?
        .as_str()
        .into_client_request()
        .context("the server's address does not make a socket address")?;
    // Not the token in the query, which lands in every proxy's log.
    request.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&server.authorization())?,
    );
    let (mut socket, _) = tokio::time::timeout(CONNECT, tokio_tungstenite::connect_async(request))
        .await
        .context("opening the event socket took too long")?
        .context("opening the event socket")?;

    socket
        .send(message("SessionsStart", json!(SESSIONS)))
        .await?;

    // Capabilities are remembered per-session and lost with its socket, so this is said
    // only after the socket opens, and again on every reconnect.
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
                if tx.send(Msg::news(id, news)).await.is_err() {
                    return Ok(());
                }
            }
            Heard::Leaving => bail!("the server is restarting"),
            Heard::Nothing => {}
        }
    }
}

impl Server {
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

fn socket_url(base: &str) -> Result<url::Url> {
    let mut url =
        url::Url::parse(base).with_context(|| format!("{} is not an address", shown(base)))?;
    let scheme = match url.scheme() {
        "https" => "wss",
        "http" => "ws",
        other => bail!("cannot open a socket to a {other} address"),
    };
    url.set_scheme(scheme)
        .map_err(|()| anyhow::anyhow!("cannot open a socket to {}", shown(base)))?;
    let path = format!("{}/{SOCKET}", url.path().trim_end_matches('/'));
    url.set_path(&path);
    url.set_query(None);
    Ok(url)
}

fn message(kind: &str, data: Value) -> Message {
    Message::text(json!({ "MessageType": kind, "Data": data }).to_string())
}

#[derive(Debug, PartialEq)]
enum Heard {
    KeepAlive(Duration),
    News(News),
    Remote(Remote),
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
        // `Data` is how long the server waits before giving up on us, in seconds; half
        // of it leaves room for one keepalive to be late. Never longer than our own, or the
        // silence between two would be taken for a dead socket.
        "ForceKeepAlive" => {
            let timeout = message["Data"]
                .as_f64()
                .unwrap_or(KEEPALIVE.as_secs_f64() * 2.0);
            let every = (timeout / 2.0).clamp(1.0, KEEPALIVE.as_secs_f64());
            Heard::KeepAlive(Duration::from_secs_f64(every))
        }
        "UserDataChanged" => Heard::News(News::Settled),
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
        let heard = read(r#"{"MessageType":"ForceKeepAlive","Data":0}"#);
        assert_eq!(heard, Heard::KeepAlive(Duration::from_secs(1)));
        for wait in ["3600", "1e300", "null"] {
            let heard = read(&format!(
                r#"{{"MessageType":"ForceKeepAlive","Data":{wait}}}"#
            ));
            assert_eq!(heard, Heard::KeepAlive(KEEPALIVE), "{wait}");
        }
    }

    #[test]
    fn what_the_server_says_is_news_of_the_kind_the_screens_act_on() {
        let kind = |kind: &str| read(&format!(r#"{{"MessageType":"{kind}","Data":{{}}}}"#));
        assert_eq!(kind("UserDataChanged"), Heard::News(News::Settled));
        assert_eq!(kind("LibraryChanged"), Heard::News(News::Settled));
        assert_eq!(kind("Sessions"), Heard::News(News::Playing));
        assert_eq!(kind("ServerRestarting"), Heard::Leaving);
        assert_eq!(kind("ServerShuttingDown"), Heard::Leaving);
        assert_eq!(kind("KeepAlive"), Heard::Nothing);
        assert_eq!(kind("Play"), Heard::Nothing);
        assert_eq!(
            read(r#"{"MessageType":"Playstate","Data":{"Command":"Stop"}}"#),
            Heard::Remote(Remote::Stop)
        );
        assert_eq!(read("not json"), Heard::Nothing);
    }
}
