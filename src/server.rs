//! The one server the program is talking to, whichever kind it is.
//!
//! An enum rather than a trait object, because both backends are known at compile time.
//! Every verb is an ordinary `async fn` that matches and forwards, so the server stays
//! `Clone` for the tasks that take a copy of it, errors read the way they always have, and
//! a verb one backend has not answered is a compile error rather than a default method
//! quietly doing nothing.
//!
//! Nothing here knows anything about any server. Each arm is the backend's own, and what
//! crosses this file in either direction is `media`'s vocabulary.

use std::time::Duration;

use anyhow::Result;
use tokio::sync::mpsc;

use crate::event::{Msg, Refine};
use crate::jellyfin;
use crate::media::progress::{Playing, Report};
use crate::media::Page;
use crate::media::{
    Art, Change, Choice, Facet, Follow, Letter, Listing, Marker, PageItems, Playable, Queued,
    Section, Session, Shelf, Sort, Wanted,
};
use crate::plex;

/// The same expression against whichever backend this is, for the verbs both answer alike.
macro_rules! each {
    ($server:expr, $backend:ident => $call:expr) => {
        match $server {
            Server::Plex($backend) => $call,
            Server::Jellyfin($backend) => $call,
        }
    };
}

/// A reachable server, bound to whatever it takes to be let in.
#[derive(Debug, Clone)]
pub enum Server {
    Plex(plex::Server),
    Jellyfin(jellyfin::Server),
}

impl From<jellyfin::Server> for Server {
    fn from(server: jellyfin::Server) -> Self {
        Self::Jellyfin(server)
    }
}

impl From<plex::Server> for Server {
    fn from(server: plex::Server) -> Self {
        Self::Plex(server)
    }
}

impl Server {
    /// Where the server lives, for the log and for anyone asking which one this is.
    pub fn base(&self) -> &str {
        each!(self, server => &server.base)
    }

    /// What the server is called, as whoever runs it named it.
    pub async fn name(&self) -> Result<Option<String>> {
        each!(self, server => server.name().await)
    }

    // Browsing.

    pub async fn sections(&self) -> Result<Vec<Section>> {
        each!(self, server => server.sections().await)
    }

    pub async fn section_items(&self, section: &str, page: Page) -> Result<PageItems> {
        each!(self, server => server.section_items(section, page).await)
    }

    /// The shelves at the top of a library.
    pub async fn section_hubs(&self, section: &str) -> Result<Vec<Shelf>> {
        each!(self, server => server.section_hubs(section).await)
    }

    /// Open a list this server named earlier, handed back exactly as it was given.
    pub async fn listing(&self, listing: &Listing, page: Option<Page>) -> Result<PageItems> {
        each!(self, server => server.listing(listing, page).await)
    }

    pub fn playlists_listing(&self) -> Listing {
        each!(self, server => server.playlists_listing())
    }

    pub fn sessions_listing(&self) -> Listing {
        each!(self, server => server.sessions_listing())
    }

    /// Whatever sits at an address this server handed out.
    pub async fn at(&self, path: &str) -> Result<PageItems> {
        each!(self, server => server.at(path).await)
    }

    /// Something a controller asked to have played, as it named it: a key on Plex, an id
    /// on Jellyfin. Described in full either way, since a controller's choice of version
    /// and tracks is made against the files and needs them known before playing starts.
    pub async fn named(&self, key: &str) -> Result<PageItems> {
        match self {
            Self::Plex(plex) => plex.at(key).await,
            Self::Jellyfin(jellyfin) => jellyfin.metadata(key).await,
        }
    }

    pub async fn metadata(&self, id: &str) -> Result<PageItems> {
        each!(self, server => server.metadata(id).await)
    }

    pub async fn metadata_many(&self, ids: &[&str]) -> Result<PageItems> {
        each!(self, server => server.metadata_many(ids).await)
    }

    pub async fn children(&self, id: &str) -> Result<PageItems> {
        each!(self, server => server.children(id).await)
    }

    /// The same, with enough about each child to describe it.
    pub async fn children_described(&self, id: &str) -> Result<PageItems> {
        each!(self, server => server.children_described(id).await)
    }

    pub async fn playlist(&self, id: &str, page: Option<Page>) -> Result<PageItems> {
        each!(self, server => server.playlist(id, page).await)
    }

    pub async fn sessions(&self) -> Result<PageItems> {
        each!(self, server => server.sessions().await)
    }

    pub async fn continue_watching(&self) -> Result<PageItems> {
        each!(self, server => server.continue_watching().await)
    }

    /// Home's shelves, in the order the server wants them.
    pub async fn promoted(&self, count: i64) -> Result<Vec<Shelf>> {
        each!(self, server => server.promoted(count).await)
    }

    pub async fn search(&self, query: &str) -> Result<Vec<Shelf>> {
        each!(self, server => server.search(query).await)
    }

    /// Whatever the server answers at `path`, as JSON, for looking at by hand.
    pub async fn raw(&self, path: &str) -> Result<serde_json::Value> {
        each!(self, server => server.raw(path).await)
    }

    /// A url mpv can open for a file this server named - a subtitle sidecar, chiefly.
    pub fn file_url(&self, path: &str) -> String {
        match self {
            Self::Plex(plex) => plex.part_url(path),
            Self::Jellyfin(jellyfin) => jellyfin.file_url(path),
        }
    }

    pub async fn photo(&self, art: &Art, width: u32, height: u32) -> Result<Vec<u8>> {
        each!(self, server => server.photo(art, width, height).await)
    }

    // The menus over a library.

    pub async fn sorts(&self, section: &str) -> Result<Vec<Sort>> {
        each!(self, server => server.sorts(section).await)
    }

    pub async fn filters(&self, section: &str) -> Result<Vec<Facet>> {
        each!(self, server => server.filters(section).await)
    }

    pub async fn letters(&self, section: &str) -> Result<Vec<Letter>> {
        each!(self, server => server.letters(section).await)
    }

    pub async fn values(&self, values: &Listing) -> Result<Vec<Choice>> {
        each!(self, server => server.values(values).await)
    }

    pub async fn refined(&self, refine: &Refine, page: Option<Page>) -> Result<PageItems> {
        each!(self, server => server.refined(refine, page).await)
    }

    // Playing.

    /// What to play after the chosen item, the item itself among it and in place.
    pub async fn queue(&self, follow: &Follow, id: &str) -> Result<Queued> {
        each!(self, server => server.queue(follow, id).await)
    }

    /// Ask to play something, and be told how - or be refused.
    pub async fn resolve(&self, wanted: &Wanted<'_>) -> Result<Playable> {
        each!(self, server => server.resolve(wanted).await)
    }

    /// How to play something queued behind what was chosen, without asking.
    pub async fn follower(&self, wanted: &Wanted<'_>) -> Result<Playable> {
        each!(self, server => server.follower(wanted).await)
    }

    pub async fn stop(&self, session: &Session) -> Result<()> {
        each!(self, server => server.stop(session).await)
    }

    /// End a conversion that playback has moved off while it goes on - the one a change of
    /// tracks leaves behind. On Plex that is the same as the end of a play. Jellyfin ends a
    /// conversion on the stopped report, and none is sent for this one, so it is ended by
    /// name, as jellyfin-web does on the same change.
    pub async fn abandon(&self, session: &Session) -> Result<()> {
        match self {
            Self::Plex(plex) => plex.stop(session).await,
            Self::Jellyfin(jellyfin) => jellyfin.abandon(session).await,
        }
    }

    /// Remember a track choice, where the server can.
    pub async fn select_streams(&self, change: &Change) -> Result<()> {
        match self {
            Self::Plex(plex) => plex.select_streams(change).await,
            // Jellyfin learns the choice from the progress reports, which name the tracks.
            Self::Jellyfin(_) => Ok(()),
        }
    }

    /// The skippable stretches of a file, for a server that keeps them apart from the
    /// item. `None` from one that already said, in the item itself.
    pub async fn markers(&self, id: &str) -> Result<Option<Vec<Marker>>> {
        match self {
            Self::Plex(_) => Ok(None),
            Self::Jellyfin(jellyfin) => jellyfin.markers(id).await.map(Some),
        }
    }

    /// How often to tell the server about a play that has not changed. Jellyfin's own
    /// clients say every few seconds, and its dashboard moves at the pace it is told.
    pub fn heartbeat(&self) -> Duration {
        match self {
            Self::Plex(_) => Duration::from_secs(10),
            Self::Jellyfin(_) => Duration::from_secs(5),
        }
    }

    /// Whether the server itself passes controllers' commands on to this player, which
    /// Jellyfin's does once we are offered to them. A Plex controller never goes through
    /// the server: it talks to a cast target of our own.
    pub fn relays_casting(&self) -> bool {
        match self {
            Self::Plex(_) => false,
            Self::Jellyfin(jellyfin) => jellyfin.casting,
        }
    }

    /// Follow the server's own news of what changed, until nobody is listening.
    pub async fn listen(self, tx: mpsc::Sender<Msg>) {
        match self {
            Self::Plex(plex) => plex::events::listen(plex, tx).await,
            Self::Jellyfin(jellyfin) => jellyfin::events::listen(jellyfin, tx).await,
        }
    }

    // Progress.

    pub async fn report(&self, item: &Playing, report: Report) -> Result<()> {
        each!(self, server => server.report(item, report).await)
    }

    /// An item played to its end, told to a server that would not otherwise count it
    /// watched. Plex marks a play watched by a rule of its own over the reports, and a
    /// real one was seen not to for a film reported stopped a fifth of a second from its
    /// end - so a player has to say, as plex-mpv-shim does. Jellyfin's stopped report is
    /// enough: it counts anything stopped near the end.
    pub async fn finished(&self, id: &str) -> Result<()> {
        match self {
            Self::Plex(plex) => plex.mark(id, true).await,
            Self::Jellyfin(_) => Ok(()),
        }
    }

    pub async fn mark(&self, id: &str, watched: bool) -> Result<()> {
        each!(self, server => server.mark(id, watched).await)
    }
}
