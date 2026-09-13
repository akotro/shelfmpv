//! Headless: no terminal and nothing to browse, just a cast target waiting to be told
//! what to play by a phone or the Plex web UI.
//!
//! The state machine is the same one the TUI drives, so a remote command does exactly
//! what it would do with a terminal attached; it simply has nobody watching.

use anyhow::{Context, Result};
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::mpsc;

use crate::cast;
use crate::plex::Server;
use crate::ui::app::App;

pub async fn run(
    server: Server,
    castable: cast::Setup,
    settings: crate::settings::Settings,
) -> Result<()> {
    // Before the work of starting up, not after: a service manager that gives up on a
    // slow start would otherwise find the default disposition and kill us outright.
    let mut terminate = signal(SignalKind::terminate()).context("could not listen for SIGTERM")?;

    let (tx, mut rx) = mpsc::channel(64);

    let http = server.http().clone();
    let mut app = App::new(server, tx.clone());
    app.mpv = settings.mpv;

    // Fatal, unlike in the TUI: casting is the whole of what this mode does, so a
    // player nobody can reach would just sit there looking like it was working.
    let (cast, address) = cast::start(castable, http, tx)
        .await
        .context("could not start the cast player")?;
    app.cast = Some(cast.shared.clone());
    tracing::info!("listening for cast commands on {address}");

    let result = loop {
        tokio::select! {
            msg = rx.recv() => match msg {
                Some(msg) => app.handle(msg),
                None => break Ok(()),
            },
            _ = tokio::signal::ctrl_c() => break Ok(()),
            _ = terminate.recv() => break Ok(()),
        }
    };

    // Before anything else: this is what records the watch.
    app.shutdown().await;
    cast.shutdown().await;
    result
}
