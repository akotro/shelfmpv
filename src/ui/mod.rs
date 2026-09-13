pub mod app;
pub mod draw;
pub mod poster;
pub mod theme;

use anyhow::Result;
use tokio::sync::mpsc;

use crate::cast;
use crate::event::{spawn_input, spawn_ticks};
use crate::plex::Server;
use app::App;
use poster::Posters;

pub async fn run(
    server: Server,
    castable: Option<cast::Setup>,
    settings: crate::settings::Settings,
) -> Result<()> {
    // Before anything else touches stdin: the terminal answers the graphics query on
    // stdin, and the input thread would swallow the reply.
    let posters = Posters::detect(settings.posters);

    let (tx, mut rx) = mpsc::channel(64);
    spawn_input(tx.clone());
    spawn_ticks(tx.clone());

    let http = server.http().clone();
    let mut app = App::new(server, tx.clone());
    app.mpv = settings.mpv;
    app.posters = posters;

    // Started before the first draw so a controller that is already looking for us
    // finds us, but a failure here only costs casting, never the UI.
    let cast = match castable {
        None => None,
        Some(setup) => match cast::start(setup, http, tx).await {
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

    app.load_home();
    let mut terminal = ratatui::init();

    let result = loop {
        if let Err(e) = terminal.draw(|frame| draw::draw(frame, &mut app)) {
            break Err(e.into());
        }
        tokio::select! {
            msg = rx.recv() => match msg {
                Some(msg) => app.handle(msg),
                None => break Ok(()),
            },
            // Raw mode turns Ctrl-C into a key event, so this is for the signal
            // arriving some other way. Either path must still report progress.
            _ = tokio::signal::ctrl_c() => break Ok(()),
        }
        if app.quit {
            break Ok(());
        }
    };

    // Before restoring the terminal: this is what records the watch.
    app.shutdown().await;
    if let Some(cast) = cast {
        cast.shutdown().await;
    }
    ratatui::restore();
    result
}
