pub mod draw;
pub mod poster;
pub mod theme;

use std::future::Future;

use anyhow::{Context, Result};
use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use tokio::signal::unix::{signal, Signal, SignalKind};
use tokio::sync::mpsc;

use crate::app::{self, App};
use crate::cast;
use crate::event::{spawn_input, spawn_ticks, Msg};
use crate::server::Server;
use poster::Posters;

pub async fn run(
    connecting: impl Future<Output = Result<(Server, Option<cast::plex::Launch>)>>,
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

    // Drawn before the server is reached, so a slow answer is something to look at
    // rather than a blank terminal. A failure leaves the screen before it is reported.
    let mut terminal = ratatui::init();
    let (server, castable) = match behind_splash(
        &mut terminal,
        settings.splash,
        connecting,
        &mut rx,
        &mut terminate,
    )
    .await
    {
        Ok(Some(connected)) => connected,
        gave_up => {
            ratatui::restore();
            return gave_up.map(|_| ());
        }
    };

    // Plex's companion protocol is spoken with Plex's own client headers. A Jellyfin
    // controller's commands come over the event socket the app opens below, so there is
    // nothing to start for one here.
    let plex = match (&server, &castable) {
        (
            Server::Plex(plex),
            Some(cast::plex::Launch {
                setup,
                target: Some(target),
            }),
        ) => Some((setup.clone(), target.clone(), plex.http().clone())),
        _ => None,
    };
    let mut app = App::new(server, tx.clone());
    app.how = settings.how();
    app.hidden_shelves = settings.hide_shelves;
    app.posters = posters;
    app.logs = records;
    app.casting = castable.map(|launch| launch.setup);

    // Started before home is drawn so a controller that is already looking for us
    // finds us, but a failure here only costs casting, never the UI.
    if let Some((setup, target, http)) = plex {
        if let Some(cast) = cast::plex::try_start(setup, target, http, tx).await {
            app.hold(cast);
        }
    }

    app.watch_server();
    app.name_server();
    app.load_home();
    // Reported only if asked for, because taking the mouse takes it away from the
    // terminal: dragging over the screen no longer selects text, which is how most
    // people copy a title out of a list.
    let mouse = settings.mouse.then(Grabbed::new).transpose()?;

    let mut drawn = false;
    let result = app::pump(&mut app, &mut rx, &mut terminate, |app| {
        terminal.draw(|frame| draw::draw(frame, app))?;
        // How long the screen stayed blank, read against `started`.
        if !std::mem::replace(&mut drawn, true) {
            tracing::debug!("first frame");
        }
        Ok(())
    })
    .await;

    // Before restoring the terminal: this is what records the watch.
    app.shutdown().await;
    drop(mouse);
    ratatui::restore();
    result
}

/// Wait for the server with the splash up. Quitting is still allowed, since finding a
/// server afresh can take a while; everything else pressed meanwhile is dropped, being
/// meant for a screen that is not there yet. `None` is leaving before it answered.
async fn behind_splash<T>(
    terminal: &mut ratatui::DefaultTerminal,
    logo: bool,
    connecting: impl Future<Output = Result<T>>,
    rx: &mut mpsc::Receiver<Msg>,
    terminate: &mut Signal,
) -> Result<Option<T>> {
    tokio::pin!(connecting);
    let mut tick = 0;
    loop {
        terminal.draw(|frame| draw::splash(frame, tick, logo))?;
        tokio::select! {
            connected = &mut connecting => return connected.map(Some),
            msg = rx.recv() => match msg {
                Some(Msg::Tick) => tick += 1,
                Some(Msg::Input(Event::Key(key))) if quits(key) => return Ok(None),
                None => return Ok(None),
                Some(_) => {}
            },
            _ = terminate.recv() => return Ok(None),
        }
    }
}

fn quits(key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Char('c') => key.modifiers.contains(KeyModifiers::CONTROL),
        KeyCode::Char('q') | KeyCode::Esc => true,
        _ => false,
    }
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
