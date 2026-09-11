pub mod app;
pub mod draw;
pub mod poster;
pub mod theme;

use anyhow::Result;
use tokio::sync::mpsc;

use crate::event::{spawn_input, spawn_ticks};
use crate::plex::Server;
use app::App;
use poster::Posters;

pub async fn run(server: Server) -> Result<()> {
    // Before anything else touches stdin: the terminal answers the graphics query on
    // stdin, and the input thread would swallow the reply.
    let posters = Posters::detect();

    let (tx, mut rx) = mpsc::channel(64);
    spawn_input(tx.clone());
    spawn_ticks(tx.clone());

    let mut app = App::new(server, tx);
    app.posters = posters;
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
    ratatui::restore();
    result
}
