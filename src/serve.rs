//! Headless: no terminal and nothing to browse, just a cast target waiting to be told
//! what to play by a phone or either server's web UI.
//!
//! The state machine is the same one the TUI drives, so a remote command does exactly
//! what it would do with a terminal attached; it simply has nobody watching.

use anyhow::{bail, Context, Result};
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::mpsc;

use crate::app::{self, App};
use crate::cast;
use crate::server::Server;

pub async fn run(
    server: Server,
    castable: Option<cast::plex::Launch>,
    settings: crate::settings::Settings,
) -> Result<()> {
    // Before the work of starting up, not after: a service manager that gives up on a
    // slow start would otherwise find the default disposition and kill us outright.
    let mut terminate = signal(SignalKind::terminate()).context("could not listen for SIGTERM")?;

    let (tx, mut rx) = mpsc::channel(64);

    // Plex's companion protocol is spoken with Plex's own client headers. A Jellyfin
    // controller's commands come over the server's event socket instead.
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
    app.hidden_shelves = settings.hide_shelves;
    app.how = crate::playback::How {
        mpv: settings.mpv,
        skip: crate::playback::Skip {
            intro: settings.skip_intro,
            intro_always: settings.skip_intro_always,
            credits: settings.skip_credits,
        },
        quality: settings.quality,
    };

    // Fatal, unlike in the TUI: casting is the whole of what this mode does, so a
    // player nobody can reach would just sit there looking like it was working.
    match plex {
        Some((setup, target, http)) => {
            let (cast, address) = cast::plex::start(setup, target, http, tx)
                .await
                .context("could not start the cast player")?;
            app.hold(cast);
            tracing::info!("listening for cast commands on {address}");
        }
        None => {
            // The socket is where commands arrive, and nothing else here would open it.
            app.watch_server();
            tracing::info!("offered to the server's controllers");
        }
    }

    let result = app::pump(&mut app, &mut rx, &mut terminate, |_| Ok(())).await;

    // Before anything else: this is what records the watch.
    app.shutdown().await;
    result
}
