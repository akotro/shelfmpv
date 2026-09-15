use std::time::Duration;

use ratatui::crossterm::event::{self, Event};
use tokio::sync::mpsc;

use crate::cast;
use crate::playback::Kind;
use crate::plex::client::Resource;
use crate::plex::models::MediaContainer;
use crate::plex::Server;

const TICK: Duration = Duration::from_millis(250);

/// Everything that can drive a redraw.
pub enum Msg {
    Input(Event),
    Loaded(Box<Load>),
    Failed(String),
    Playback(Playback),
    /// Another device is driving us.
    Cast(cast::Remote),
    /// Artwork for a rating key, already decoded so the UI thread only has to encode it
    /// for the terminal.
    Poster(String, Box<image::DynamicImage>),
    /// A write landed on the server, so what home is showing is now out of date.
    Refresh,
    Tick,
}

/// Progress of the mpv session, for the status bar and the watch markers.
#[derive(Debug, Clone, PartialEq)]
pub enum Playback {
    /// A new entry is on screen. Sent again each time the playlist moves on, because
    /// to everything downstream that is the start of a different item.
    Started {
        title: String,
        rating_key: String,
        key: String,
        kind: Kind,
        duration_ms: i64,
    },
    Progress {
        position_ms: i64,
        duration_ms: i64,
        paused: bool,
    },
    /// An episode finished but the player lives on, having moved to the next entry in
    /// the playlist. Distinct from `Ended` because tearing the player down here would
    /// drop the handle that keeps mpv alive.
    Advanced {
        rating_key: String,
        position_ms: i64,
        duration_ms: i64,
    },
    Ended {
        rating_key: String,
        position_ms: i64,
        duration_ms: i64,
    },
    Failed(String),
}

/// Where a screen's rows come from. Doubles as the request description.
#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    Home,
    Section(String),
    Children(String),
    /// A shelf opened out into the full list it was a window onto.
    Hub(String),
    Search(String),
    /// The server list. Not fetched from a server at all, so it never paginates.
    Servers,
}

// Variant sizes differ a lot, but these are one-shot messages.
#[allow(clippy::large_enum_variant)]
pub enum Load {
    // Home's three rows are fetched separately so the quick ones paint straight away
    // instead of waiting on Recently Added, which is by far the slowest.
    ContinueWatching(MediaContainer),
    Recent(MediaContainer),
    Libraries(MediaContainer),
    Screen {
        title: String,
        source: Source,
        container: MediaContainer,
    },
    Library {
        title: String,
        section: String,
        hubs: MediaContainer,
        container: MediaContainer,
    },
    /// The screen that asked, so a page that outlived it can be dropped instead of
    /// appended at an offset the screen on top no longer has.
    Page {
        screen: u64,
        container: MediaContainer,
    },
    /// An item a remote controller asked for, resolved to something playable.
    Cast {
        container: MediaContainer,
        offset_ms: i64,
    },
    /// The account's servers, for the switcher.
    Servers {
        resources: Vec<Resource>,
        current: Option<String>,
    },
    /// A different server, already reached and written down.
    Switched {
        server: Box<Server>,
        id: String,
        name: String,
    },
}

/// `event::read` blocks, so it gets its own OS thread rather than a runtime worker.
pub fn spawn_input(tx: mpsc::Sender<Msg>) {
    std::thread::spawn(move || {
        while let Ok(ev) = event::read() {
            if tx.blocking_send(Msg::Input(ev)).is_err() {
                break;
            }
        }
    });
}

pub fn spawn_ticks(tx: mpsc::Sender<Msg>) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(TICK);
        loop {
            interval.tick().await;
            if tx.send(Msg::Tick).await.is_err() {
                break;
            }
        }
    });
}
