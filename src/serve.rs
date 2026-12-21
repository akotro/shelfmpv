use anyhow::{bail, Context, Result};
use tokio::sync::mpsc;

use crate::app::{self, App, Terminate};
use crate::cast;
use crate::server::Server;

pub async fn run(
    server: Server,
    castable: Option<cast::plex::Launch>,
    settings: crate::settings::Settings,
) -> Result<()> {
    let mut terminate = Terminate::new().context("could not listen for SIGTERM")?;

    let (tx, mut rx) = mpsc::channel(64);

    let plex = match (&server, castable) {
        (
            Server::Plex(plex),
            Some(cast::plex::Launch {
                setup,
                target: Some(target),
            }),
        ) => Some((setup, target, plex.http().clone())),
        (Server::Jellyfin(_), _) if server.relays_casting() => None,
        _ => bail!("casting is turned off, so there is nothing for `serve` to do"),
    };
    let mut app = App::new(server, tx.clone());
    app.how = settings.how();
    app.hidden_shelves = settings.hide_shelves;

    match plex {
        Some((setup, target, http)) => {
            let (cast, address) = cast::plex::start(setup, target, http, tx)
                .await
                .context("could not start the cast player")?;
            app.hold(cast);
            tracing::info!("listening for cast commands on {address}");
        }
        None => {
            app.watch_server();
            tracing::info!("offered to the server's controllers");
        }
    }

    let result = app::pump(&mut app, &mut rx, &mut terminate, |_| Ok(())).await;

    app.shutdown(rx).await;
    result
}
