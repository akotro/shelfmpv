pub mod draw;
pub mod poster;
pub mod theme;

use std::future::Future;

use anyhow::{Context, Result};
use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use tokio::sync::mpsc;

use crate::app::{self, App, Terminate};
use crate::cast;
use crate::connect::Reaching;
use crate::event::{spawn_input, spawn_ticks, Msg};
use crate::server::Server;
use crate::state::PlexAccount;
use poster::Posters;

pub enum Opened {
    One(Server, Box<PlexAccount>),
    AllPlex(Box<Reaching>),
}

pub async fn run(
    connecting: impl Future<Output = Result<(Opened, Option<cast::plex::Launch>)>>,
    settings: crate::settings::Settings,
    records: crate::logging::Records,
) -> Result<()> {
    let posters = Posters::detect(settings.posters);

    let mut terminate = Terminate::new().context("could not listen for SIGTERM")?;

    let (tx, mut rx) = mpsc::channel(64);
    spawn_input(tx.clone());
    spawn_ticks(tx.clone());

    let mut terminal = ratatui::init();
    let (opened, castable) = match behind_splash(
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

    let http = match &opened {
        Opened::One(Server::Plex(plex), _) => Some(plex.http().clone()),
        Opened::One(Server::Jellyfin(_), _) => None,
        Opened::AllPlex(reaching) => Some(reaching.http.clone()),
    };
    let mut app = match opened {
        Opened::One(server, account) => {
            let mut app = App::new(server, tx.clone());
            app.use_account(*account);
            app
        }
        Opened::AllPlex(reaching) => App::all_plex(*reaching, tx.clone()),
    };
    app.how = settings.how();
    app.hidden_shelves = settings.hide_shelves;
    app.posters = posters;
    app.logs = records;
    app.casting = castable.as_ref().map(|launch| launch.setup.clone());

    let target = castable.and_then(|launch| Some((launch.setup, launch.target?)));
    if let (Some(http), Some((setup, target))) = (http, target) {
        if let Some(cast) = cast::plex::try_start(setup, target, http, tx).await {
            app.hold(cast);
        }
    }

    app.watch_server();
    app.name_server();
    app.load_home();
    let result = async {
        let _mouse = settings.mouse.then(Grabbed::new).transpose()?;
        let mut drawn = false;
        app::pump(&mut app, &mut rx, &mut terminate, |app| {
            terminal.draw(|frame| draw::draw(frame, app))?;
            if !std::mem::replace(&mut drawn, true) {
                tracing::debug!("first frame");
            }
            Ok(())
        })
        .await
    }
    .await;

    ratatui::restore();
    app.shutdown(rx).await;
    result
}

async fn behind_splash<T>(
    terminal: &mut ratatui::DefaultTerminal,
    logo: bool,
    connecting: impl Future<Output = Result<T>>,
    rx: &mut mpsc::Receiver<Msg>,
    terminate: &mut Terminate,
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

// RAII rather than paired enable/disable calls: a panic on the way out must still end
// mouse reporting, or the shell prompt answers every click with escape-sequence rubbish.
struct Grabbed;

impl Grabbed {
    fn new() -> Result<Self> {
        let guard = Self;
        ratatui::crossterm::execute!(
            std::io::stdout(),
            ratatui::crossterm::event::EnableMouseCapture
        )
        .context("could not ask the terminal to report the mouse")?;
        Ok(guard)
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
