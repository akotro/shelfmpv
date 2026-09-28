pub mod draw;
pub mod poster;
pub mod theme;

use anyhow::{Context, Result};
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::mpsc;

use crate::app::{self, App};
use crate::cast;
use crate::event::{spawn_input, spawn_ticks};
use crate::server::Server;
use poster::Posters;

pub async fn run(
    server: Server,
    castable: Option<cast::plex::Setup>,
    settings: crate::settings::Settings,
    records: crate::logging::Records,
) -> Result<()> {
    // Before anything else touches stdin: the terminal answers the graphics query on
    // stdin, and the input thread would swallow the reply.
    let posters = Posters::detect(settings.posters);

    // Registered before the slow work below, so being killed during startup still
    // leaves by the door that records the watch.
    let mut terminate = signal(SignalKind::terminate()).context("could not listen for SIGTERM")?;

    let (tx, mut rx) = mpsc::channel(64);
    spawn_input(tx.clone());
    spawn_ticks(tx.clone());

    // Being cast to is Plex's companion protocol, spoken with Plex's own client headers.
    // Jellyfin's casting is another protocol entirely, and not spoken yet, so a Jellyfin
    // server browses with nothing to cast to.
    let http = match &server {
        Server::Plex(plex) => Some(plex.http().clone()),
        Server::Jellyfin(_) => None,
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
    app.posters = posters;
    app.logs = records;

    // Started before the first draw so a controller that is already looking for us
    // finds us, but a failure here only costs casting, never the UI.
    let cast = match castable.zip(http) {
        None => None,
        Some((setup, http)) => match cast::plex::start(setup, http, tx).await {
            Ok((cast, address)) => {
                tracing::info!("listening for cast commands on {address}");
                app.cast = Some(cast.shared.clone());
                Some(cast)
            }
            Err(e) => {
                tracing::warn!("casting is unavailable: {e:#}");
                None
            }
        },
    };

    app.watch_server();
    app.load_home();
    let mut terminal = ratatui::init();
    // Reported only if asked for, because taking the mouse takes it away from the
    // terminal: dragging over the screen no longer selects text, which is how most
    // people copy a title out of a list.
    let mouse = settings.mouse.then(Grabbed::new).transpose()?;

    let result = app::pump(&mut app, &mut rx, &mut terminate, |app| {
        terminal.draw(|frame| draw::draw(frame, app))?;
        Ok(())
    })
    .await;

    // Before restoring the terminal: this is what records the watch.
    app.shutdown().await;
    if let Some(cast) = cast {
        cast.shutdown().await;
    }
    drop(mouse);
    ratatui::restore();
    result
}

/// Mouse reporting, and giving it back afterwards.
///
/// A terminal left reporting is a terminal that answers every click with an escape
/// sequence, which the shell prompt after us would print as rubbish. Tied to a value
/// rather than a pair of calls so that a panic on the way out still ends the mode while
/// unwinding, the same way ratatui's own hook puts the screen back.
struct Grabbed;

impl Grabbed {
    fn new() -> Result<Self> {
        ratatui::crossterm::execute!(
            std::io::stdout(),
            ratatui::crossterm::event::EnableMouseCapture
        )
        .context("could not ask the terminal to report the mouse")?;
        Ok(Self)
    }
}

impl Drop for Grabbed {
    fn drop(&mut self) {
        let _ = ratatui::crossterm::execute!(
            std::io::stdout(),
            ratatui::crossterm::event::DisableMouseCapture
        );
    }
}
