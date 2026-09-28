//! Headless: no terminal and nothing to browse, just a cast target waiting to be told
//! what to play by a phone or the Plex web UI.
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
    castable: cast::plex::Setup,
    settings: crate::settings::Settings,
) -> Result<()> {
    // Before the work of starting up, not after: a service manager that gives up on a
    // slow start would otherwise find the default disposition and kill us outright.
    let mut terminate = signal(SignalKind::terminate()).context("could not listen for SIGTERM")?;

    let (tx, mut rx) = mpsc::channel(64);

    // Being cast to is Plex's companion protocol, spoken with Plex's own client headers.
    // Jellyfin's casting is another protocol entirely, and not spoken yet.
    let http = match &server {
        Server::Plex(plex) => plex.http().clone(),
        Server::Jellyfin(_) => bail!("being cast to from Jellyfin is not supported yet"),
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
    let (cast, address) = cast::plex::start(castable, http, tx)
        .await
        .context("could not start the cast player")?;
    app.cast = Some(cast.shared.clone());
    tracing::info!("listening for cast commands on {address}");

    let result = app::pump(&mut app, &mut rx, &mut terminate, |_| Ok(())).await;

    // Before anything else: this is what records the watch.
    app.shutdown().await;
    cast.shutdown().await;
    result
}
