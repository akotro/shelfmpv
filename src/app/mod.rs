use anyhow::{anyhow, bail, Context, Result};
use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::sync::Arc;
use tokio::sync::{mpsc, Semaphore};
use tokio::task::JoinSet;

use crate::cast;
use crate::details::{Detail, Details};
use crate::event::{
    Epoch, HomePart, Load, Menu, Msg, Narrowing, PerServer, Playback, Refine, Source,
};
use crate::media::{
    fold, Choice, Facet, Item, Key, Letter, Listing, PageItems, Section, ServerId, Shelf, Sort,
};
use crate::playback::{self, Kind};
use crate::plex::timeline::Slot;
use crate::plex::{self, Http, Page};
use crate::quality::{Quality, LADDER};
use crate::screen::{with_name, Backend, Pick, Prompt, PromptKind, Row, Screen};
use crate::server::Server;
use crate::state::{PinChange, PlexAccount, State};
use crate::ui::poster::{self, Posters};

const PAGE_SIZE: i64 = 50;
const PREFETCH_MARGIN: usize = 10;

// Held down, a key passes rows faster than they can be fetched. With this many on their way
// the row is left for the next message, by which time it is the one the viewer stopped on.
const LOOKUPS: usize = 4;

pub struct Terminate(
    #[cfg(unix)] tokio::signal::unix::Signal,
    #[cfg(windows)] tokio::signal::windows::CtrlClose,
);

impl Terminate {
    pub fn new() -> Result<Self> {
        #[cfg(unix)]
        let s = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate());
        #[cfg(windows)]
        let s = tokio::signal::windows::ctrl_close();
        Ok(Self(s.context("could not listen for termination")?))
    }

    pub async fn recv(&mut self) {
        self.0.recv().await;
    }
}

/// Not a place in the list: for work that is no server's, or whose server is not there yet.
const NOBODY: ServerId = ServerId(usize::MAX);

#[derive(Default)]
struct Known {
    id: String,
    name: Option<String>,
    /// A shared server does not say what is playing on it. One used alone counts as owned,
    /// and is asked anyway.
    owned: bool,
    /// Missing until it is connected to.
    server: Option<Server>,
    home: HomeRows,
    /// Holds the listener, which ends when this is dropped.
    events: JoinSet<()>,
}

/// What to ask for again when this status is shown.
struct Retry {
    status: String,
    server: ServerId,
    source: Source,
    /// A further page is only asked for again under a filter.
    further: bool,
}

pub struct App {
    servers: Vec<Known>,
    all_plex: bool,
    /// As it was when opened, but for the pins.
    account: PlexAccount,
    /// Changes to the pins that are not in the state file yet.
    unsaved_pins: Vec<PinChange>,
    tx: mpsc::Sender<Msg>,
    player: Option<playback::Handle>,
    writes: JoinSet<()>,
    marks: std::collections::HashMap<Key, playing::PendingMark>,
    pub stack: Vec<Screen>,
    pub status: Option<String>,
    retry: Option<Retry>,
    pub prompt: Option<Prompt>,
    pub help: bool,
    pub versions: Option<Versions>,
    pub hits: Hits,
    pub logs: crate::logging::Records,
    pub logs_open: bool,
    pub logs_scroll: usize,
    pub logs_seen: u64,
    pub playing: Option<Playing>,
    pub pending: usize,
    pub tick: usize,
    pub quit: bool,
    pub posters: Posters,
    pub details: Details,
    pub cast: Option<std::sync::Arc<cast::plex::Shared>>,
    pub casting: Option<cast::plex::Setup>,
    plex_target: Option<cast::plex::Cast>,
    epoch: Epoch,
    switched_at: u64,
    asked: u64,
    switches: u64,
    again: Option<u64>,
    lookups: Arc<Semaphore>,
    pub hidden_shelves: Vec<String>,
    pub how: playback::How,
    watching: bool,
}

impl App {
    pub fn new(server: Server, tx: mpsc::Sender<Msg>) -> Self {
        let id = match &server {
            Server::Plex(plex) => plex.machine_id.clone(),
            Server::Jellyfin(_) => None,
        };
        let alone = Known {
            id: id.unwrap_or_default(),
            owned: true,
            server: Some(server),
            ..Known::default()
        };
        Self::with(vec![alone], tx)
    }

    fn with(servers: Vec<Known>, tx: mpsc::Sender<Msg>) -> Self {
        Self {
            servers,
            all_plex: false,
            account: PlexAccount::default(),
            unsaved_pins: Vec::new(),
            tx,
            player: None,
            writes: JoinSet::new(),
            marks: Default::default(),
            stack: Vec::new(),
            status: None,
            retry: None,
            prompt: None,
            help: false,
            versions: None,
            hits: Hits::default(),
            logs: crate::logging::Records::default(),
            logs_open: false,
            logs_scroll: 0,
            logs_seen: 0,
            playing: None,
            pending: 0,
            tick: 0,
            quit: false,
            posters: Posters::disabled(),
            details: Details::default(),
            cast: None,
            casting: None,
            plex_target: None,
            hidden_shelves: Vec::new(),
            how: playback::How::default(),
            epoch: Epoch::default(),
            switched_at: 0,
            asked: 0,
            switches: 0,
            again: None,
            lookups: Arc::new(Semaphore::new(LOOKUPS)),
            watching: false,
        }
    }

    fn server(&self, id: ServerId) -> Option<&Server> {
        self.servers.get(id.0)?.server.as_ref()
    }

    /// The server of the screen in front of the viewer, unless it is of all of them.
    fn only_server(&self) -> Option<ServerId> {
        let of_one = self.screen().filter(|screen| {
            !matches!(
                screen.source,
                Source::Home | Source::Servers | Source::Quality
            ) && screen.server != NOBODY
        });
        match of_one {
            Some(screen) => Some(screen.server),
            None if self.servers.len() > 1 => None,
            None => Some(ServerId::default()),
        }
    }

    /// What the screen in front of the viewer comes from.
    pub fn server_name(&self) -> Option<&str> {
        match self.only_server() {
            Some(server) => self.name_of(server),
            None => Some("all servers"),
        }
    }

    /// Whether the rows of the screen in front of the viewer can differ in server.
    pub fn is_mixed(&self) -> bool {
        self.only_server().is_none()
    }

    fn name_of(&self, id: ServerId) -> Option<&str> {
        self.servers.get(id.0)?.name.as_deref()
    }

    fn name_among_several(&self, id: ServerId) -> Option<&str> {
        self.name_of(id).filter(|_| self.servers.len() > 1)
    }

    /// The servers that have this title, if there are several to tell apart.
    pub fn sharing(&self, item: &Item) -> Vec<&str> {
        (0..self.servers.len())
            .map(ServerId)
            .filter(|id| item.server == *id || item.copies.iter().any(|key| key.server == *id))
            .filter_map(|id| self.name_among_several(id))
            .collect()
    }

    fn blaming(&self, id: ServerId, error: String) -> String {
        match self.name_among_several(id) {
            Some(name) => format!("{name}: {error}"),
            None => error,
        }
    }

    /// What the status line says of an error, all of which goes to the log. One that is
    /// shortened keeps its outermost context only if asked to.
    fn failure(&self, id: ServerId, error: &anyhow::Error, in_context: bool) -> String {
        tracing::warn!("{}", self.blaming(id, format!("{error:#}")));
        let said = match in_context && is_unconnected(error) {
            true => format!("{error}: {}", brief(error)),
            false => brief(error),
        };
        self.blaming(id, said)
    }

    fn failed(&mut self, id: ServerId, source: Option<Source>, error: anyhow::Error) {
        self.pending = self.pending.saturating_sub(1);
        // Where no server is named, what was tried has to be.
        self.status = Some(self.failure(id, &error, id == NOBODY));
        self.retry = None;
        if let Some(source) = source.filter(|_| is_unconnected(&error)) {
            self.offer_retry(id, source, false);
        }
    }

    fn offer_retry(&mut self, server: ServerId, source: Source, further: bool) {
        self.retry = self.status.clone().map(|status| Retry {
            status,
            server,
            source,
            further,
        });
    }

    /// The status, and that `r` helps while it does.
    pub fn status_line(&self) -> Option<String> {
        let status = self.status.clone()?;
        let retry = self.retry.as_ref().filter(|retry| retry.status == status);
        let helps = retry.is_some_and(|retry| match self.asked_again() {
            _ if self.help || self.logs_open || self.versions.is_some() => false,
            Some(front) => {
                front.server == retry.server
                    && front.source == retry.source
                    && (!retry.further || front.filter.is_some())
            }
            None => retry.source == Source::Home,
        });
        Some(match helps {
            true => format!("{status}, r to retry"),
            false => status,
        })
    }

    pub fn watch_server(&mut self) {
        self.watching = true;
        for id in (0..self.servers.len()).map(ServerId) {
            self.listen_to(id);
        }
    }

    fn listen_to(&mut self, id: ServerId) {
        let known = &mut self.servers[id.0];
        known.events = JoinSet::new();
        if let Some(server) = known.server.clone() {
            known.events.spawn(server.listen(id, self.tx.clone()));
        }
    }

    pub fn backend(&self) -> Backend {
        match self.server(ServerId::default()) {
            _ if self.all_plex => Backend::Plex,
            Some(Server::Jellyfin(_)) => Backend::Jellyfin,
            _ => Backend::Plex,
        }
    }

    pub fn name_server(&self) {
        let Some(server) = self.server(ServerId::default()).cloned() else {
            return;
        };
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let name = match server.name().await {
                Ok(Some(name)) => name,
                Ok(None) => return tracing::debug!("the server did not say what it is called"),
                Err(e) => return tracing::debug!("could not ask the server its name: {e:#}"),
            };
            let base = server.base().to_string();
            let _ = tx.send(Msg::Named { base, name }).await;
        });
    }

    pub async fn shutdown(&mut self, rx: mpsc::Receiver<Msg>) {
        // The pump has stopped. Wake senders before waiting for them to finish.
        drop(rx);
        for known in &mut self.servers {
            known.events.abort_all();
        }
        if let Some(player) = self.player.take() {
            player.shutdown().await;
        }
        while self.writes.join_next().await.is_some() {}
        if let Some(target) = self.plex_target.take() {
            target.shutdown().await;
        }
    }

    pub fn hold(&mut self, target: cast::plex::Cast) {
        self.cast = Some(target.shared.clone());
        if let Some(before) = self.plex_target.replace(target) {
            tokio::spawn(before.shutdown());
        }
    }

    fn leave_plex_casting(&mut self) {
        self.cast = None;
        if let Some(target) = self.plex_target.take() {
            tokio::spawn(target.shutdown());
        }
    }

    pub fn screen(&self) -> Option<&Screen> {
        self.stack.last()
    }

    pub fn handle(&mut self, msg: Msg) {
        let depth = self.stack.len();
        match msg {
            Msg::Tick => self.tick = self.tick.wrapping_add(1),
            Msg::Refresh(server) => self.catch_up_with(server),
            Msg::Named { base, name } => {
                let answered = self.servers.iter_mut().find(|known| {
                    (known.server.as_ref()).is_some_and(|server| server.base() == base)
                });
                if let Some(known) = answered {
                    known.name = Some(name);
                }
            }
            Msg::Sessions(server) => {
                if (self.screen())
                    .is_some_and(|open| open.source == Source::Sessions && open.server == server)
                {
                    self.forgive(server);
                    self.details.forget(server);
                    self.reload();
                }
            }
            Msg::Input(Event::Key(key)) if key.kind == KeyEventKind::Press => self.on_key(key),
            Msg::Input(Event::Mouse(mouse)) => self.on_mouse(mouse),
            Msg::Input(_) => {}
            // Only a switch is still wanted from a server left behind: the state file names it.
            Msg::From(switches, server, load) => {
                let switched = matches!(&*load, Msg::Loaded(load)
                    if matches!(**load, Load::Switched { .. } | Load::SwitchedToAll { .. }));
                if switches == self.switches || switched {
                    match *load {
                        Msg::Loaded(load) => self.loaded(server, *load),
                        Msg::Failed { source, error } => self.failed(server, source, error),
                        other => return self.handle(other),
                    }
                } else {
                    self.pending = self.pending.saturating_sub(1);
                }
            }
            Msg::Loaded(load) => self.loaded(ServerId::default(), *load),
            Msg::Joined {
                switches,
                known,
                server,
            } => {
                if switches == self.switches {
                    self.join(&known, server);
                }
            }
            Msg::Failed { source, error } => self.failed(ServerId::default(), source, error),
            Msg::Marked { task, copies } => self.marked(task, copies),
            Msg::Playback(epoch, playback) => self.on_playback(epoch, playback),
            Msg::Cast(remote) => self.on_cast(remote),
            Msg::Poster { round, ref key, .. } if round != self.posters.round(key.server) => {}
            Msg::Poster { key, image, .. } => match image {
                Some(image) => self.posters.insert(key, *image),
                None => self.posters.failed(&key),
            },
            Msg::Details { round, ref key, .. } if round != self.details.round(key.server) => {}
            Msg::Details { key, detail, .. } => match detail {
                Some(detail) => self.details.insert(key, *detail),
                None => self.details.failed(&key),
            },
        }
        if self.stack.len() < depth && self.screen().is_some_and(|screen| screen.filter.is_some()) {
            self.load_more();
        }
        self.fetch_poster();
        self.fetch_details();
    }

    fn fetch_details(&mut self) {
        let Some(Row::Item(item)) = self.screen().and_then(|s| s.selected()) else {
            return;
        };
        if item.is_session() {
            return;
        }
        // Ask only where the listing is known to leave something out: a file without
        // streams, a container whose leaf count the listing did not carry (albums do
        // not carry one; shows and seasons do), or credits listings never carry whole.
        let credited = matches!(item.kind.as_deref(), Some("movie" | "show" | "episode"));
        let missing = credited
            || match item.best_media() {
                Some(_) => item.video_stream().is_none() && item.audio_stream().is_none(),
                None => item.leaves.is_none(),
            };
        if !missing {
            return;
        }
        let (Some(key), Some(server)) = (item.key(), self.server(item.server).cloned()) else {
            return;
        };
        let Ok(turn) = self.lookups.clone().try_acquire_owned() else {
            return;
        };
        if !self.details.claim(&key) {
            return;
        }

        let tx = self.tx.clone();
        let round = self.details.round(key.server);
        tokio::spawn(async move {
            let _turn = turn;
            let item = server.metadata(&key.id).await.and_then(|container| {
                let item = container.items.into_iter().next();
                item.context("the server returned no item")
            });
            let item = match item {
                Ok(item) => Item {
                    server: key.server,
                    ..item
                },
                Err(e) => {
                    tracing::warn!(key = key.id, "details: {e:#}");
                    let detail = None;
                    let _ = tx.send(Msg::Details { round, key, detail }).await;
                    return;
                }
            };

            // Children leave the streams out unless asked for, and an item with no file
            // is described by what it is made of.
            let contents = match item.best_media().is_none()
                && item.leaves.is_some()
                && item.kind.as_deref() != Some("show")
            {
                true => match server.children_described(&key.id).await {
                    Ok(container) => owned_by(key.server, container.items).collect(),
                    Err(e) => {
                        tracing::warn!(key = key.id, "details: contents: {e:#}");
                        Vec::new()
                    }
                },
                false => Vec::new(),
            };

            let detail = Some(Box::new(Detail { item, contents }));
            let _ = tx.send(Msg::Details { round, key, detail }).await;
        });
    }

    fn fetch_poster(&mut self) {
        let Some(Row::Item(item)) = self.screen().and_then(|s| s.selected()) else {
            return;
        };
        let (Some(key), Some(art)) = (item.key(), item.artwork().cloned()) else {
            return;
        };
        let Some(server) = self.server(item.server).cloned() else {
            return;
        };
        let Ok(turn) = self.lookups.clone().try_acquire_owned() else {
            return;
        };
        if !self.posters.claim(&key) {
            return;
        }

        let tx = self.tx.clone();
        let round = self.posters.round(key.server);
        tokio::spawn(async move {
            let _turn = turn;
            let decoded = async {
                let bytes = server.photo(&art, poster::WIDTH, poster::HEIGHT).await?;
                tokio::task::spawn_blocking(|| poster::decode(bytes)).await?
            };
            let image = decoded
                .await
                .inspect_err(|e| tracing::warn!(key = key.id, "poster: {e:#}"))
                .ok()
                .map(Box::new);
            let _ = tx.send(Msg::Poster { round, key, image }).await;
        });
    }

    fn open_servers(&mut self) {
        if let Some(reason) = self.busy_playing() {
            self.status = Some(reason);
            return;
        }
        self.run(NOBODY, Some(Source::Servers), async move {
            let state = State::load()?;
            let plex = match state.plex.token.as_deref() {
                Some(token) => Some(Http::new(&state.client_id)?.resources(token).await),
                None => None,
            };
            Ok(Load::Servers(servers(&state, plex)?))
        });
    }

    fn switch_to(&mut self, kind: Backend, id: Option<String>, name: String) {
        if let Some(reason) = self.busy_playing() {
            self.status = Some(reason);
            return;
        }
        self.status = Some(format!("switching to {name}..."));
        let casting = self.casting.clone();
        let targeting = self.plex_target.is_some();
        let tx = self.tx.clone();
        self.run(NOBODY, None, async move {
            let state = State::load()?;
            let Some(id) = id else {
                return reach_all(state, casting.filter(|_| !targeting), tx).await;
            };
            let mut next = state.clone();
            let (server, cast) = reach(&mut next, kind, &id, casting, targeting, tx).await?;
            let saved = state.update(|current| {
                current.server = next.server;
                if kind == Backend::Plex {
                    // These may have been saved anew since `next` was read.
                    let latest = std::mem::replace(&mut current.plex, next.plex);
                    current.plex.servers = latest.servers;
                    current.plex.pins = latest.pins;
                }
            })?;
            Ok(Load::Switched {
                server: Box::new(server),
                id,
                name,
                account: Box::new(saved.plex),
                cast,
            })
        });
    }

    fn maybe_load_more(&mut self) {
        let Some(screen) = self.stack.last() else {
            return;
        };
        let near_end = screen.state.selected().unwrap_or(0) + PREFETCH_MARGIN >= screen.view.len();
        if near_end || screen.filter.is_some() {
            self.load_more();
        }
    }

    fn load_more(&mut self) {
        let Some(screen) = self.stack.last() else {
            return;
        };
        if !screen.source.is_paged() || screen.loading_more || screen.paged as i64 >= screen.total {
            return;
        }

        let (server, source) = (screen.server, screen.source.clone());
        let start = screen.paged as i64;
        let screen_id = screen.id;

        self.stack.last_mut().expect("screen exists").loading_more = true;
        self.spawn(server, None, move |server| async move {
            let page = Page {
                start,
                size: PAGE_SIZE,
            };
            Ok(Load::Page {
                screen: screen_id,
                start,
                page: page_of(&server, &source, page).await,
            })
        });
    }

    fn catch_up(&mut self) {
        let front = self.asked_again().map(|screen| screen.id);
        // What was watched may no longer belong on a narrowed list, even one further down.
        let mut narrowed: Vec<u64> = (self.stack.iter().enumerate())
            .filter(|(_, screen)| matches!(screen.source, Source::Refined(_)))
            .filter_map(|(at, _)| Some(asked_for(&self.stack[..=at])?.id))
            .filter(|id| Some(*id) != front)
            .collect();
        narrowed.dedup();
        self.refresh();
        for id in narrowed {
            self.reload_screen(id);
        }
        let on_home = (self.asked_again()).is_some_and(|screen| screen.source == Source::Home);
        if self.stack.len() > 1 && !on_home {
            self.load_home();
        }
    }

    /// News can still be on its way from a server that was left behind.
    fn catch_up_with(&mut self, id: ServerId) {
        let Some(screen) = (self.asked_again()).filter(|_| self.server(id).is_some()) else {
            return;
        };
        let missing =
            (self.name_of(id)).is_some_and(|name| screen.missing.iter().any(|m| m == name));
        let shows =
            |row: &Row| matches!(row, Row::Item(item) if item.keys().any(|key| key.server == id));
        let stale = screen.source != Source::Home
            && (screen.server == id || missing || screen.rows.iter().any(shows));
        self.forgive(id);
        self.details.forget(id);
        if stale {
            self.reload();
        }
        self.load_home_of(id);
    }

    /// What went wrong with another server still stands.
    fn forgive(&mut self, id: ServerId) {
        let blamed = (self.name_among_several(id).zip(self.status.as_deref()))
            .is_some_and(|(name, status)| status.starts_with(&format!("{name}: ")));
        if blamed {
            self.status = None;
        }
    }

    /// With several servers, asking again because of news must not hide a failure of another.
    fn clear_to_open(&mut self) {
        if self.again.is_none() || self.servers.len() == 1 {
            self.status = None;
        }
    }

    fn refresh(&mut self) {
        // A description fetched before the change is preferred over the listing when
        // drawing, so keeping it would hide the very correction being fetched.
        self.details.clear();
        // With several, what a refresh brings leaves the status alone, so asking clears it.
        if self.servers.len() > 1 {
            self.status = None;
        }
        self.reload();
    }

    fn reload(&mut self) {
        if let Some(screen) = self.asked_again() {
            self.reload_screen(screen.id);
        }
    }

    fn reload_screen(&mut self, id: u64) {
        let Some(screen) = self.stack.iter().find(|screen| screen.id == id) else {
            return;
        };
        let (server, title, source) = (screen.server, screen.title.clone(), screen.source.clone());
        // As much as was paged in, or the row the viewer is on may not come back.
        let size = PAGE_SIZE.max(screen.paged as i64);
        self.again = (source != Source::Home).then_some(id);
        match source {
            Source::Home | Source::MoreLibraries => self.load_home(),
            Source::Servers => self.open_servers(),
            Source::Quality => self.open_quality(),
            Source::Search(query) => self.search(query),
            source @ (Source::Everywhere(_) | Source::ShelfEverywhere(_)) => {
                self.list_everywhere(title, source)
            }
            Source::Section(section) => self.open_library(server, title, section, size),
            source @ (Source::Children(_)
            | Source::Listing(_)
            | Source::Playlist(_)
            | Source::Refined(_)
            | Source::Sorts(_)
            | Source::Filters(_)
            | Source::Letters(_)
            | Source::Values { .. }
            | Source::Sessions) => self.open_sized(server, title, source, size),
        }
        self.again = None;
    }

    fn place(&mut self, screen: Screen) {
        let old = match self.again {
            Some(id) => self.stack.iter_mut().find(|old| old.id == id),
            None => self
                .stack
                .last_mut()
                .filter(|top| top.server == screen.server && top.source == screen.source),
        };
        match old {
            Some(old) => {
                let mut screen = screen;
                screen.succeed(old, &[]);
                *old = screen;
            }
            None => self.stack.push(screen),
        }
        if self.screen().is_some_and(|screen| screen.filter.is_some()) {
            self.load_more();
        }
    }

    fn open_library(&mut self, server: ServerId, title: String, section: String, size: i64) {
        self.clear_to_open();
        let asked = Some(Source::Section(section.clone()));
        self.spawn(server, asked, move |server| async move {
            let page = Page { start: 0, size };
            let (shelves, page) = tokio::try_join!(
                server.section_hubs(&section),
                server.section_items(&section, page),
            )?;
            Ok(Load::Library {
                title,
                section,
                shelves,
                page,
            })
        });
    }

    fn open(&mut self, server: ServerId, title: String, source: Source) {
        if server == NOBODY {
            return self.refine_everywhere(title, source);
        }
        self.open_sized(server, title, source, PAGE_SIZE);
    }

    fn open_sized(&mut self, server: ServerId, title: String, source: Source, size: i64) {
        self.clear_to_open();
        let asked = Some(source.clone());
        self.spawn(server, asked, move |server| async move {
            fetch(&server, title, source, size).await
        });
    }

    fn spawn<F, Fut>(&mut self, id: ServerId, asked: Option<Source>, build: F)
    where
        F: FnOnce(Server) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<Load>> + Send + 'static,
    {
        match self.server(id).cloned() {
            Some(server) => self.run(id, asked, build(server)),
            // Rows only lead to servers that are connected, so this is about the primary or one
            // a controller named.
            None => {
                let name = self.name_of(id).unwrap_or("the primary server");
                self.status = Some(format!("{name} is not connected"));
            }
        }
    }

    fn run<Fut>(&mut self, id: ServerId, source: Option<Source>, work: Fut)
    where
        Fut: std::future::Future<Output = Result<Load>> + Send + 'static,
    {
        self.pending += 1;
        let tx = self.tx.clone();
        let (switches, again) = (self.switches, self.again);
        tokio::spawn(async move {
            let msg = match work.await {
                Ok(load) => Msg::Loaded(Box::new(match again {
                    Some(screen) => Load::Again {
                        screen,
                        load: Box::new(load),
                    },
                    None => load,
                })),
                Err(error) => Msg::Failed { source, error },
            };
            let _ = tx.send(Msg::From(switches, id, Box::new(msg))).await;
        });
    }

    fn loaded(&mut self, server: ServerId, load: Load) {
        self.pending = self.pending.saturating_sub(1);
        let keeps_status = match load {
            Load::Page { .. } | Load::Reached(_) | Load::PromotedIn(..) => true,
            Load::ContinueWatching(_)
            | Load::Promoted(_)
            | Load::Libraries(_)
            | Load::Missing(..)
            | Load::Again { .. } => self.servers.len() > 1,
            _ => false,
        };
        if !keeps_status {
            self.status = None;
        }
        self.apply(server, load);
    }

    /// What `from` sent is marked as its own here, since no backend knows which server it is.
    fn apply(&mut self, from: ServerId, load: Load) {
        match load {
            Load::ContinueWatching(page) => {
                self.servers[from.0].home.continue_watching = owned_by(from, page.items).collect();
                self.rebuild_home(Some((from, HomePart::ContinueWatching)));
            }
            Load::Promoted(shelves) => {
                self.servers[from.0].home.keep_shelves(from, shelves);
                self.rebuild_home(Some((from, HomePart::Shelves)));
            }
            Load::PromotedIn(library, shelves) => {
                let home = &mut self.servers[from.0].home;
                home.keep_library(from, library.clone(), shelves);
                self.rebuild_home(Some((from, HomePart::Library(library))));
            }
            Load::Libraries(sections) => {
                self.servers[from.0].home.libraries = sections;
                self.load_libraries_of(from);
                self.rebuild_home(Some((from, HomePart::Libraries)));
            }
            Load::Missing(part, error) => {
                self.servers[from.0].home.missed(part);
                let said = self.failure(from, &error, false);
                if self.status.is_none() {
                    self.status = Some(said);
                    if is_unconnected(&error) {
                        self.offer_retry(ServerId::default(), Source::Home, false);
                    }
                }
            }
            Load::Screen {
                title,
                source,
                page,
            } => {
                let total = page.total();
                let rows = item_rows(from, page.items).collect();
                self.place(Screen::new(from, title, source, rows, total));
            }
            Load::Results {
                title,
                source,
                shelves,
            } => {
                let rows = search_rows(from, shelves);
                let total = rows.len() as i64;
                self.place(Screen::new(from, title, source, rows, total));
            }
            Load::Found { query, answers } => self.found(query, answers),
            Load::Listed {
                title,
                source,
                answers,
            } => self.listed(title, source, answers),
            Load::Menu {
                title,
                source,
                menu,
            } => {
                let refine = match &source {
                    Source::Sorts(refine)
                    | Source::Filters(refine)
                    | Source::Letters(refine)
                    | Source::Values { refine, .. } => refine.clone(),
                    other => {
                        self.status = Some(format!("{other:?} is not a menu"));
                        return;
                    }
                };
                let rows = match menu {
                    Menu::Sorts(sorts) if from == NOBODY => sort_rows("Title", sorts, &refine),
                    Menu::Sorts(sorts) => sort_rows("Server's own order", sorts, &refine),
                    Menu::Facets(facets) => filter_rows(facets, &refine),
                    Menu::Letters(letters) => letter_rows(letters, &refine),
                    Menu::Values(choices) => match &source {
                        Source::Values { param, .. } => value_rows(choices, &refine, param),
                        _ => Vec::new(),
                    },
                };
                let total = rows.len() as i64;
                self.place(Screen::new(from, title, source, rows, total));
            }
            Load::Library {
                title,
                section,
                shelves,
                page,
            } => {
                let mut rows = Vec::new();
                for shelf in shelves {
                    let Some(shelf_title) = shelf.title else {
                        continue;
                    };
                    let key = shelf.more.then_some(shelf.key).flatten();
                    rows.extend(group(from, &shelf_title, key, shelf.items));
                }

                let total = page.total();
                let paged = page.items.len();
                rows.extend(group(from, &format!("All {title}"), None, page.items));

                let mut screen = Screen::new(from, title, Source::Section(section), rows, total);
                screen.paged = paged;
                self.place(screen);
            }
            // Something else was played, stopped or asked for while this was looked up.
            Load::Chosen { asked, .. } | Load::StartAt { asked, .. } if asked != self.asked => {}
            Load::Chosen { page, chosen, .. } => self.play_chosen(from, page, &chosen),
            Load::StartAt {
                page,
                version,
                offset_ms,
                ..
            } => {
                let Some(mut item) = page.items.into_iter().next() else {
                    self.status = Some("that item is not on this server".into());
                    return;
                };
                item.version = version.and_then(|part| item.version_with(&part));
                let Some(server) = self.server(from) else {
                    return;
                };
                match playback::Request::starting_at(server, &item, offset_ms) {
                    Err(reason) => self.status = Some(reason),
                    Ok(request) => self.launch(from, request),
                }
            }
            Load::Servers(rows) => {
                let total = rows.len() as i64;
                self.place(Screen::new(
                    from,
                    "Servers".into(),
                    Source::Servers,
                    rows,
                    total,
                ));
            }
            Load::Switched {
                server,
                id,
                name,
                account,
                cast,
            } => {
                self.leave_servers();
                match (&*server, cast) {
                    (_, Some(cast)) => self.hold(cast),
                    (Server::Plex(_), None) => {
                        if let Some(cast) = &self.cast {
                            cast.retarget(cast::plex::Target::new(&id, server.base()));
                        }
                    }
                    (Server::Jellyfin(_), None) => self.leave_plex_casting(),
                }
                self.servers = vec![Known {
                    id,
                    name: Some(name.clone()),
                    owned: true,
                    server: Some(*server),
                    ..Known::default()
                }];
                self.all_plex = false;
                self.use_account(*account);
                if self.watching {
                    self.watch_server();
                }
                self.status = Some(format!("on {name}"));
                self.load_home();
            }
            Load::SwitchedToAll { reaching, cast } => {
                self.leave_servers();
                match (cast, &self.cast) {
                    (Some(cast), _) => self.hold(cast),
                    (None, Some(cast)) => cast.retarget(reaching.cast_target()),
                    (None, None) => {}
                }
                self.open_all(*reaching);
            }
            Load::Reached(listed) => self.reached(listed),
            Load::Again { screen, load } => {
                if self.stack.iter().any(|open| open.id == screen) {
                    self.again = Some(screen);
                    self.apply(from, *load);
                    self.again = None;
                }
            }
            Load::Page {
                screen: id,
                start,
                page,
            } => {
                let visible = self.screen().is_some_and(|screen| screen.id == id);
                let failure = (page.as_ref().err()).map(|error| self.failure(from, error, false));
                let Some(screen) = self.stack.iter_mut().find(|screen| screen.id == id) else {
                    return;
                };
                if !screen.loading_more || screen.paged as i64 != start {
                    return;
                }
                screen.loading_more = false;
                if visible {
                    self.status = failure;
                }
                let source = screen.source.clone();
                let page = match page {
                    Ok(page) => page,
                    Err(error) => {
                        if visible && is_unconnected(&error) {
                            self.offer_retry(from, source, true);
                        }
                        return;
                    }
                };
                if page.items.is_empty() {
                    screen.total = start;
                    return;
                }
                screen.paged += page.items.len();
                screen.rows.extend(item_rows(from, page.items));
                screen.refresh_view();
                if visible && screen.filter.is_some() {
                    self.load_more();
                }
            }
        }
    }
}

fn is_unconnected(error: &anyhow::Error) -> bool {
    let mut causes = error.chain().filter_map(|cause| cause.downcast_ref());
    causes.any(reqwest::Error::is_connect)
}

fn brief(error: &anyhow::Error) -> String {
    match is_unconnected(error) {
        true => "could not connect".into(),
        false => format!("{error:#}"),
    }
}

async fn page_of(server: &Server, source: &Source, page: Page) -> Result<PageItems> {
    match source {
        Source::Section(id) => server.section_items(id, page).await,
        Source::Listing(key) => server.listing(key, Some(page)).await,
        Source::Playlist(id) => server.playlist(id, Some(page)).await,
        Source::Refined(refine) => server.refined(refine, Some(page)).await,
        other => bail!("{other:?} is not a list that can be paged through"),
    }
}

async fn fetch(server: &Server, title: String, source: Source, size: i64) -> Result<Load> {
    let menu = match &source {
        Source::Sorts(refine) => Some(Menu::Sorts(server.sorts(&refine.section).await?)),
        Source::Filters(refine) => Some(Menu::Facets(server.filters(&refine.section).await?)),
        Source::Letters(refine) => Some(Menu::Letters(server.letters(&refine.section).await?)),
        Source::Values { key, .. } => Some(Menu::Values(server.values(key).await?)),
        _ => None,
    };
    if let Some(menu) = menu {
        return Ok(Load::Menu {
            title,
            source,
            menu,
        });
    }

    if let Source::Search(query) = &source {
        let shelves = server.search(query).await?;
        return Ok(Load::Results {
            title,
            source,
            shelves,
        });
    }

    let page = match &source {
        source if source.is_paged() => page_of(server, source, Page { start: 0, size }).await,
        Source::Children(rating_key) => server.children(rating_key).await,
        Source::Sessions => server.sessions().await,
        Source::Home | Source::MoreLibraries => bail!("home is not fetched through this path"),
        Source::Servers => bail!("the server list does not come from a server"),
        Source::Quality => bail!("the quality ladder does not come from a server"),
        other => bail!("{other:?} is a menu, not a list"),
    }?;
    Ok(Load::Screen {
        title,
        source,
        page,
    })
}

fn owned_by(server: ServerId, items: Vec<Item>) -> impl Iterator<Item = Item> {
    items.into_iter().map(move |item| Item { server, ..item })
}

fn item_rows(server: ServerId, items: Vec<Item>) -> impl Iterator<Item = Row> {
    owned_by(server, items).map(Row::Item)
}

fn group(server: ServerId, title: &str, key: Option<Listing>, items: Vec<Item>) -> Vec<Row> {
    let key = key.map(|key| (server, key));
    under(title, None, key, item_rows(server, items).collect())
}

fn under(
    title: &str,
    name: Option<String>,
    key: Option<(ServerId, Listing)>,
    mut rows: Vec<Row>,
) -> Vec<Row> {
    if !rows.is_empty() {
        let title = title.into();
        rows.insert(0, Row::Header { title, name, key });
    }
    rows
}

fn search_rows(server: ServerId, shelves: Vec<Shelf>) -> Vec<Row> {
    shelves
        .into_iter()
        .flat_map(|shelf| {
            group(
                server,
                shelf.title.as_deref().unwrap_or("Results"),
                None,
                shelf.items,
            )
        })
        .collect()
}

pub async fn pump(
    app: &mut App,
    rx: &mut mpsc::Receiver<Msg>,
    terminate: &mut Terminate,
    mut before_each: impl FnMut(&mut App) -> Result<()>,
) -> Result<()> {
    loop {
        before_each(app)?;
        tokio::select! {
            msg = rx.recv() => match msg {
                Some(msg) => {
                    let unsaved = app.unsaved_pins.len();
                    app.handle(msg);
                    if app.unsaved_pins.len() > unsaved {
                        app.save_pins();
                    }
                }
                None => return Ok(()),
            },
            // Raw mode turns Ctrl-C into a key event; this arm is for the signal
            // arriving some other way.
            _ = tokio::signal::ctrl_c() => return Ok(()),
            _ = terminate.recv() => return Ok(()),
        }
        if app.quit {
            return Ok(());
        }
    }
}

mod all;
use all::reach_all;
mod everywhere;
use everywhere::asked_for;
mod home;
mod keys;
mod mouse;
pub use mouse::Hits;
mod pins;
mod playing;
mod remote;
mod search;
mod versions;
pub use versions::{Version, Versions};
async fn reach(
    state: &mut State,
    kind: Backend,
    id: &str,
    casting: Option<cast::plex::Setup>,
    targeting: bool,
    tx: mpsc::Sender<Msg>,
) -> Result<(Server, Option<cast::plex::Cast>)> {
    match kind {
        Backend::Plex => {
            state.choose_plex(id);
            let http = Http::new(&state.client_id)?;
            let (server, token) = plex::discover::discover(&http, &state.plex).await?;
            state.plex.cache_connection(&server.base, &token);
            let Some(setup) = casting.filter(|_| !targeting) else {
                return Ok((server.into(), None));
            };
            let target = cast::plex::Target::new(id, &server.base);
            let cast = cast::plex::try_start(setup, target, http, tx).await;
            Ok((server.into(), cast))
        }
        Backend::Jellyfin => {
            let known = (state.jellyfin.iter())
                .find(|known| known.id == id)
                .cloned()
                .context("that Jellyfin server is no longer signed in to")?;
            let mut server = crate::connect::jellyfin(state, &known).await?;
            if let Some(setup) = &casting {
                server = server.castable(&setup.player.name);
            }
            state.choose_jellyfin(known);
            Ok((Server::Jellyfin(server), None))
        }
    }
}

fn servers(state: &State, plex: Option<Result<Vec<plex::client::Resource>>>) -> Result<Vec<Row>> {
    let jellyfin_in_use = state.chosen_jellyfin().map(|known| known.id.as_str());
    let all = state.uses_all_plex();
    let mut rows = Vec::new();
    match plex {
        Some(Ok(resources)) => {
            rows.extend(
                resources
                    .into_iter()
                    .filter(|resource| resource.provides.contains("server"))
                    .map(|resource| Row::Server {
                        kind: Backend::Plex,
                        current: jellyfin_in_use.is_none()
                            && !all
                            && state.plex.server_id.as_deref()
                                == Some(resource.client_identifier.as_str()),
                        id: Some(resource.client_identifier),
                        name: resource.name,
                    }),
            );
            if rows.len() > 1 {
                let every = Row::Server {
                    kind: Backend::Plex,
                    id: None,
                    name: "All Plex servers".into(),
                    current: all,
                };
                rows.insert(0, every);
            }
        }
        Some(Err(e)) if state.jellyfin.is_empty() => return Err(e),
        Some(Err(e)) => tracing::warn!("plex.tv did not say which servers there are: {e:#}"),
        None => {}
    }
    rows.extend(state.jellyfin.iter().map(|known| Row::Server {
        kind: Backend::Jellyfin,
        current: jellyfin_in_use == Some(known.id.as_str()),
        id: Some(known.id.clone()),
        name: known.name.clone(),
    }));
    if rows.is_empty() {
        bail!("not signed in anywhere - run `shelfmpv login plex` or `shelfmpv login jellyfin`");
    }
    Ok(rows)
}

use home::HomeRows;
pub use playing::Playing;
mod refine;
use refine::{filter_rows, letter_rows, sort_rows, value_rows};

#[cfg(test)]
pub(crate) mod fixtures;

#[cfg(test)]
mod tests {
    use super::all::tests::{choosing_all, home_settles, joined, DEAD};
    use super::fixtures::*;
    use super::*;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn search_results_are_grouped_by_hub_and_empty_hubs_vanish() {
        let rows = search_rows(
            ServerId::default(),
            shelves(
                r#"{"MediaContainer":{"Hub":[
                {"title":"Movies","Metadata":[]},
                {"title":"Shows","Metadata":[{"type":"show","title":"The Bear"}]},
                {"Metadata":[{"type":"movie","title":"Bear Island","year":1979}]}
            ]}}"#,
            ),
        );

        let rendered: Vec<String> = rows
            .iter()
            .map(|row| match row {
                Row::Header { title, .. } => format!("# {title}"),
                Row::Item(item) => item.display_title(),
                Row::Section { title, .. } => title.clone(),
                Row::Server { name, .. } => name.clone(),
                Row::Choice { title, .. } => title.clone(),
            })
            .collect();

        assert_eq!(
            rendered,
            ["# Shows", "The Bear", "# Results", "Bear Island (1979)",]
        );
    }

    #[tokio::test]
    async fn opening_a_library_issues_a_request() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        press(&mut app, KeyCode::Char('G'));
        press(&mut app, KeyCode::Enter);

        assert_eq!(app.pending, 1);
    }

    #[tokio::test]
    async fn the_queue_catches_up_without_rewinding_what_is_playing() {
        let (mut app, _rx) = test_app();
        app.cast = Some(castable());
        app.handle(started("Kassa"));
        app.handle(Msg::Playback(
            Epoch::default(),
            Playback::Progress {
                position_ms: 61_000,
                duration_ms: 9_660_000,
                paused: false,
            },
        ));

        app.handle(Msg::Playback(
            Epoch::default(),
            Playback::Queued(Some(Slot {
                queue_id: 1684,
                version: 1,
                item_id: 22_277,
            })),
        ));

        let playing = app.playing.as_ref().expect("still playing");
        assert_eq!(playing.position_ms, 61_000);
        assert_eq!(playing.queued.map(|queued| queued.item_id), Some(22_277));

        let video = line(&app.cast.as_ref().unwrap().timeline(None), "video");
        assert!(video.contains("playQueueID=\"1684\""), "{video}");
        assert!(video.contains("time=\"61000\""), "{video}");
    }

    #[tokio::test]
    async fn opening_it_asks_the_server_what_is_playing() {
        let mock = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/status/sessions"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"MediaContainer":{"size":1,"Metadata":[
                    {"type":"track","title":"Change","ratingKey":"9499",
                     "grandparentTitle":"Big Thief",
                     "User":{"title":"kotro"},
                     "Player":{"title":"keiko","product":"shelfmpv","state":"playing"}}
                ]}}"#,
            ))
            .expect(1)
            .mount(&mock)
            .await;

        let (mut app, mut rx) = app_against(&mock);
        fill_home(&mut app);
        press(&mut app, KeyCode::Char('k'));
        press(&mut app, KeyCode::Enter);

        settle(&mut app, &mut rx, "the sessions screen", |app| {
            matches!(app.screen().map(|s| &s.source), Some(Source::Sessions))
        })
        .await;

        assert_eq!(labels(&app), ["Big Thief - Change"]);
    }

    #[tokio::test]
    async fn a_session_reporting_itself_refreshes_the_sessions_screen() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.handle(Msg::Loaded(Box::new(sessions_load())));
        app.pending = 0;

        app.handle(Msg::Sessions(ServerId::default()));

        assert_eq!(app.pending, 1, "the list was asked for again");
    }

    #[tokio::test]
    async fn a_session_reporting_itself_leaves_every_other_screen_alone() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.handle(Msg::Loaded(Box::new(library_load())));
        app.pending = 0;

        app.handle(Msg::Sessions(ServerId::default()));

        assert_eq!(app.pending, 0, "the library was left as it was");
    }

    #[tokio::test]
    async fn what_is_playing_is_not_looked_up_again() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: "Now Playing".into(),
            source: Source::Sessions,
            page: page(
                r#"{"MediaContainer":{"size":1,"Metadata":[
                    {"type":"track","title":"Change","ratingKey":"9499",
                     "grandparentTitle":"Big Thief","duration":295454,"viewOffset":179434,
                     "User":{"id":"1","title":"kotro"},
                     "Player":{"title":"keiko","product":"shelfmpv","state":"playing"},
                     "Media":[{"audioCodec":"flac","Part":[{"size":9200000}]}]}
                ]}}"#,
            ),
        })));

        let selected = app
            .screen()
            .and_then(|s| s.selected())
            .expect("a selection");
        assert!(
            matches!(selected, Row::Item(item) if item.id.as_deref() == Some("9499")),
            "the cursor is not on the session"
        );

        assert!(
            app.details.claim(&Key::on_first("9499")),
            "the session row was looked up anyway"
        );
    }

    #[tokio::test]
    async fn refreshing_home_keeps_the_cursor_where_the_viewer_left_it() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('j'));
        let before = app.screen().expect("home").state.selected();
        assert_eq!(before, Some(5), "parked on a library row");

        fill_home(&mut app);

        assert_eq!(
            app.screen().expect("home").state.selected(),
            before,
            "a refresh must not throw the cursor back to the top"
        );
    }

    #[tokio::test]
    async fn a_refresh_message_refetches_home() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        let before = app.pending;

        app.handle(Msg::Refresh(ServerId::default()));

        assert_eq!(
            app.pending,
            before + 3,
            "every one of home's parts is refetched"
        );
    }

    #[tokio::test]
    async fn a_change_refetches_the_screen_in_front_of_the_viewer_as_well_as_home() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        press(&mut app, KeyCode::Enter);
        app.handle(Msg::Loaded(Box::new(library_load())));
        app.pending = 0;

        app.handle(Msg::Refresh(ServerId::default()));

        assert_eq!(
            app.pending, 4,
            "the library in front of the viewer, plus home's three parts"
        );
    }

    #[tokio::test]
    async fn a_change_while_on_home_refetches_it_once_and_not_twice() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.pending = 0;

        app.handle(Msg::Refresh(ServerId::default()));

        assert_eq!(app.pending, 3, "home is both the screen and the backdrop");
    }

    #[tokio::test]
    async fn refreshing_home_after_playback_leaves_the_viewer_where_they_were() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        press(&mut app, KeyCode::Enter);
        app.handle(Msg::Loaded(Box::new(library_load())));
        let browsing = app.screen().expect("a library screen").title.clone();

        app.handle(Msg::Playback(
            Epoch::default(),
            Playback::Ended {
                id: "55".into(),
                position_ms: 300,
                duration_ms: 1000,
            },
        ));

        fill_home(&mut app);

        assert_eq!(
            app.screen().expect("still somewhere").title,
            browsing,
            "a background refresh must not yank the viewer back to home"
        );
        assert_eq!(app.stack.len(), 2, "home was refreshed, not pushed again");
    }

    #[tokio::test]
    async fn filtering_pulls_in_the_rest_of_the_section_behind_the_prompt() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));

        press(&mut app, KeyCode::Char('/'));
        type_in(&mut app, "solaris");

        assert!(
            labels(&app).is_empty(),
            "nothing paged in so far matches it"
        );
        assert_eq!(
            app.pending, 1,
            "so the pages it cannot see yet are asked for"
        );

        let id = app.screen().unwrap().id;
        app.handle(Msg::Loaded(Box::new(Load::Page {
            screen: id,
            start: 1,
            page: Ok(page(
                r#"{"MediaContainer":{"size":2,"totalSize":3,"Metadata":[
                    {"type":"movie","title":"Solaris","year":1972,"ratingKey":"4"},
                    {"type":"movie","title":"Stalker","year":1979,"ratingKey":"5"}
                ]}}"#,
            )),
        })));

        assert_eq!(
            labels(&app),
            ["# All Movies", "Solaris (1972)"],
            "a match out of a page that was not there when it was typed"
        );
        assert_eq!(
            app.pending, 0,
            "and the section is whole now, so the chain stops"
        );
    }

    #[tokio::test]
    async fn a_page_that_brings_nothing_back_ends_the_chain() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));

        press(&mut app, KeyCode::Char('/'));
        type_in(&mut app, "solaris");
        assert_eq!(app.pending, 1);

        let id = app.screen().unwrap().id;
        app.handle(Msg::Loaded(Box::new(Load::Page {
            screen: id,
            start: 1,
            page: Ok(page(r#"{"MediaContainer":{"size":0,"totalSize":3}}"#)),
        })));

        assert_eq!(
            app.pending, 0,
            "an empty page means there is nothing more to have"
        );
    }

    #[tokio::test]
    async fn shutdown_releases_a_finishing_player_even_with_no_room_for_its_report() {
        let (mut app, rx) = test_app();
        while app.tx.try_send(Msg::Tick).is_ok() {}
        let tx = app.tx.clone();
        app.writes.spawn(async move {
            let _ = tx
                .send(Msg::Playback(
                    Epoch::default(),
                    Playback::Ended {
                        id: "55".into(),
                        position_ms: 500,
                        duration_ms: 1000,
                    },
                ))
                .await;
        });
        tokio::time::timeout(std::time::Duration::from_secs(2), app.shutdown(rx))
            .await
            .expect("a finishing player must not wait for the stopped pump");
        assert!(app.tx.is_closed());
        assert!(app.writes.is_empty());
    }

    #[tokio::test]
    async fn quitting_sets_the_flag() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        press(&mut app, KeyCode::Char('q'));
        assert!(app.quit);
    }

    #[tokio::test]
    async fn a_failed_request_surfaces_as_status_and_clears_the_spinner() {
        let (mut app, _rx) = test_app();
        app.pending = 1;
        app.handle(Msg::Failed {
            source: None,
            error: anyhow!("boom"),
        });

        assert_eq!(app.pending, 0);
        assert_eq!(app.status.as_deref(), Some("boom"));
    }

    #[tokio::test]
    async fn retrying_is_offered_only_while_r_would_ask_again_for_what_failed() {
        let (mut app, mut rx) = choosing_all(&["a", "b"]);
        app.handle(joined(0, "b", DEAD));
        home_settles(&mut app, &mut rx).await;
        let _guard = logging(&app);

        let source = Source::Children("5".into());
        app.open(ServerId(1), "Set".into(), source.clone());
        home_settles(&mut app, &mut rx).await;
        let shown = app.status_line();
        assert_eq!(shown.as_deref(), Some("name-b: could not connect"));

        app.place(Screen::new(ServerId(1), "Set".into(), source, vec![], 0));
        press(&mut app, KeyCode::Char('r'));
        home_settles(&mut app, &mut rx).await;
        let retry = "name-b: could not connect, r to retry";
        assert_eq!(app.status_line().as_deref(), Some(retry));
        for (opens, closes) in [('L', KeyCode::Esc), ('?', KeyCode::Char('r'))] {
            press(&mut app, KeyCode::Char(opens));
            let shown = app.status_line();
            assert_eq!(shown.as_deref(), Some("name-b: could not connect"));
            press(&mut app, closes);
            assert_eq!(app.status_line().as_deref(), Some(retry));
        }
        press(&mut app, KeyCode::Char('Q'));
        let shown = app.status_line();
        assert_eq!(shown.as_deref(), Some("name-b: could not connect"));
        press(&mut app, KeyCode::Esc);

        app.status = None;
        app.load_home();
        home_settles(&mut app, &mut rx).await;
        let shown = app.status_line();
        let home = shown.as_deref();
        assert_eq!(home, Some("name-b: could not connect"), "home is behind");

        let failed = "search failed on name-b - could not connect";
        app.search("sol".into());
        home_settles(&mut app, &mut rx).await;
        assert_eq!(app.status_line().as_deref(), Some(failed));
        let source = Source::Search("sol".into());
        app.place(Screen::new(NOBODY, "Search".into(), source, vec![], 0));
        app.search("sol".into());
        home_settles(&mut app, &mut rx).await;
        let retry = format!("{failed}, r to retry");
        assert_eq!(app.status_line(), Some(retry), "repeated");
        assert_eq!(logged(&app).len(), 7, "{:?}", logged(&app));
    }

    #[tokio::test]
    async fn retrying_a_further_page_is_offered_only_under_a_filter() {
        let (mut app, mut rx) = choosing_all(&["a"]);
        app.handle(joined(0, "a", DEAD));
        home_settles(&mut app, &mut rx).await;
        app.handle(shelf_load());
        press(&mut app, KeyCode::End);
        home_settles(&mut app, &mut rx).await;
        assert_eq!(app.status_line().as_deref(), Some("could not connect"));

        type_in(&mut app, "/sol");
        press(&mut app, KeyCode::Enter);
        home_settles(&mut app, &mut rx).await;
        let retry = "could not connect, r to retry";
        assert_eq!(app.status_line().as_deref(), Some(retry));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.status_line().as_deref(), Some("could not connect"));
    }

    #[tokio::test]
    async fn the_quality_menu_closes_and_r_loads_home_after_all_of_it_failed() {
        let (mut app, mut rx) = test_app();
        app.handle(switched_to("spare", "server-2", DEAD));
        home_settles(&mut app, &mut rx).await;
        press(&mut app, KeyCode::Char('Q'));
        assert_eq!(app.status_line().as_deref(), Some("could not connect"));
        press(&mut app, KeyCode::Esc);
        assert!(app.stack.is_empty());
        press(&mut app, KeyCode::Char('r'));
        assert_eq!(app.pending, 3);
    }

    #[tokio::test]
    async fn a_switch_that_cannot_connect_says_to_what() {
        let (mut app, _rx) = test_app();
        let error = reqwest::get(DEAD).await.expect_err("nothing listens");
        let error = anyhow!(error).context("could not reach server 'spare'");
        let failed = Msg::Failed {
            source: None,
            error,
        };
        app.handle(Msg::From(0, NOBODY, Box::new(failed)));
        let expected = "could not reach server 'spare': could not connect";
        assert_eq!(app.status.as_deref(), Some(expected));
    }

    #[tokio::test]
    async fn paging_appends_to_the_current_screen_and_stops_at_the_total() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: "Movies".into(),
            source: Source::Section("1".into()),
            page: page(
                r#"{"MediaContainer":{"size":1,"totalSize":2,"Metadata":[
                    {"type":"movie","title":"First","year":2000}
                ]}}"#,
            ),
        })));

        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.pending, 1);
        assert!(app.screen().unwrap().loading_more);

        app.handle(Msg::Loaded(Box::new(Load::Page {
            screen: app.screen().unwrap().id,
            start: 1,
            page: Ok(page(
                r#"{"MediaContainer":{"Metadata":[
                    {"type":"movie","title":"Second","year":2001}
                ]}}"#,
            )),
        })));

        assert_eq!(labels(&app), ["First (2000)", "Second (2001)"]);
        assert!(!app.screen().unwrap().loading_more);

        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.pending, 0);
    }

    #[tokio::test]
    async fn a_library_puts_the_servers_shelves_above_the_full_list() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));

        assert_eq!(
            labels(&app),
            [
                "# Recently Added",
                "Alien (1979)",
                "Aliens (1986)",
                "# All Movies",
                "Andrei Rublev (1966)",
            ],
            "empty shelves should be dropped entirely"
        );
    }

    #[tokio::test]
    async fn shelf_items_do_not_count_towards_the_paging_offset() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));

        assert_eq!(app.screen().unwrap().paged, 1);

        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.pending, 1, "the tail is short of the total, so fetch");

        app.handle(Msg::Loaded(Box::new(Load::Page {
            screen: app.screen().unwrap().id,
            start: 1,
            page: Ok(page(
                r#"{"MediaContainer":{"Metadata":[
                    {"type":"movie","title":"Solaris","year":1972,"ratingKey":"4"},
                    {"type":"movie","title":"Stalker","year":1979,"ratingKey":"5"}
                ]}}"#,
            )),
        })));

        assert_eq!(app.screen().unwrap().paged, 3);
        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.pending, 0, "the whole library is loaded now");
    }

    #[tokio::test]
    async fn unpaginated_screens_never_request_more() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: "The Bear".into(),
            source: Source::Children("10713".into()),
            page: page(
                r#"{"MediaContainer":{"size":1,"totalSize":99,"Metadata":[
                    {"type":"season","title":"Season 1"}
                ]}}"#,
            ),
        })));

        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.pending, 0);
    }

    #[tokio::test]
    async fn refreshing_replaces_the_screen_instead_of_stacking_another_copy() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.handle(children_load());
        press(&mut app, KeyCode::Char('j'));
        let cursor = app.screen().expect("a screen is open").state.selected();
        assert_eq!(app.stack.len(), 2);

        press(&mut app, KeyCode::Char('r'));
        assert_eq!(app.pending, 1, "the refresh went out to the server");
        app.handle(children_load());

        assert_eq!(app.stack.len(), 2, "a refresh is not somewhere new to be");
        assert_eq!(
            app.screen().expect("a screen is open").state.selected(),
            cursor,
            "a refresh must leave the viewer where they were"
        );
    }

    #[tokio::test]
    async fn a_refresh_brings_back_every_page_to_the_screen_that_asked() {
        let plex = MockServer::start().await;
        let film = |n: i64| serde_json::json!({"ratingKey": n.to_string(), "title": n.to_string()});
        Mock::given(path("/playlists/7/items"))
            .and(wiremock::matchers::header("X-Plex-Container-Size", "60"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {
                    "totalSize": 60,
                    "Metadata": (0..60).rev().map(film).collect::<Vec<_>>(),
                }
            })))
            .expect(2)
            .mount(&plex)
            .await;
        let (mut app, mut rx) = app_against(&plex);
        let rows = (0..60)
            .map(|n| {
                Row::Item(Item {
                    id: Some(n.to_string()),
                    title: Some(n.to_string()),
                    ..Item::default()
                })
            })
            .collect();
        let mix = Source::Playlist("7".into());
        app.stack.push(Screen::new(
            ServerId::default(),
            "Mix".into(),
            mix,
            rows,
            60,
        ));
        app.stack[0].select_near(55);

        press(&mut app, KeyCode::Char('r'));
        app.handle(children_load());
        settle(&mut app, &mut rx, "the refresh", |app| {
            app.stack[0].rows[0].label() == "59"
        })
        .await;

        assert_eq!(app.stack.len(), 2, "it went under the screen opened since");
        press(&mut app, KeyCode::Esc);
        let Some(Row::Item(item)) = app.screen().and_then(Screen::selected) else {
            panic!("a film");
        };
        assert_eq!(item.id.as_deref(), Some("55"));

        press(&mut app, KeyCode::Char('r'));
        app.stack.clear();
        settle(&mut app, &mut rx, "the refresh", |app| app.pending == 0).await;
        assert!(app.stack.is_empty(), "a screen that was left stays left");
    }

    #[tokio::test]
    async fn a_refreshed_screen_shows_what_the_server_has_now() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.handle(children_load());
        assert_eq!(labels(&app), ["Season 1", "Season 2"]);

        press(&mut app, KeyCode::Char('r'));
        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: "The Bear".into(),
            source: Source::Children("10713".into()),
            page: page(
                r#"{"MediaContainer":{"size":3,"totalSize":3,"Metadata":[
                    {"type":"season","title":"Season 1","ratingKey":"901"},
                    {"type":"season","title":"Season 2","ratingKey":"902"},
                    {"type":"season","title":"Season 3","ratingKey":"903"}
                ]}}"#,
            ),
        })));

        assert_eq!(app.stack.len(), 2);
        assert_eq!(labels(&app), ["Season 1", "Season 2", "Season 3"]);
    }

    #[tokio::test]
    async fn refreshing_home_asks_for_every_one_of_its_parts() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.pending = 0;

        press(&mut app, KeyCode::Char('r'));

        assert_eq!(app.stack.len(), 1, "home is still the only screen");
        assert_eq!(
            app.pending, 3,
            "continue watching, the shelves, the libraries"
        );
    }

    #[tokio::test]
    async fn a_library_refreshes_through_the_call_that_opened_it_so_it_keeps_its_shelves() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.handle(Msg::Loaded(Box::new(library_load())));
        let before = labels(&app);

        press(&mut app, KeyCode::Char('r'));
        app.handle(Msg::Loaded(Box::new(library_load())));

        assert_eq!(app.stack.len(), 2);
        assert_eq!(
            labels(&app),
            before,
            "the shelves above the list must survive a refresh"
        );
    }

    #[tokio::test]
    async fn a_filtered_list_keeps_its_page_while_covered_and_resumes_on_return() {
        let server = MockServer::start().await;
        let (mut app, mut rx) = app_against(&server);
        app.handle(Msg::Loaded(Box::new(library_load())));
        for (start, title) in [(1, "Solaris"), (2, "Stalker")] {
            Mock::given(path("/library/sections/1/all"))
                .and(wiremock::matchers::header(
                    "X-Plex-Container-Start",
                    start.to_string(),
                ))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "MediaContainer": {"Metadata": [{"title": title, "type": "movie"}]}
                })))
                .expect(1)
                .mount(&server)
                .await;
        }
        press(&mut app, KeyCode::Char('/'));
        type_in(&mut app, "stalker");
        press(&mut app, KeyCode::Enter);
        app.open_quality();
        app.status = Some("child".into());
        settle(&mut app, &mut rx, "covered page", |app| app.pending == 0).await;
        assert_eq!(app.stack[0].paged, 2);
        assert!(!app.stack[0].loading_more);
        assert_eq!(app.status.as_deref(), Some("child"));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.pending, 1);
        settle(&mut app, &mut rx, "last page", |app| app.pending == 0).await;
        assert_eq!(labels(&app), ["# All Movies", "Stalker"]);
    }

    #[tokio::test]
    async fn a_failed_page_only_releases_its_own_screen_for_retry() {
        let server = MockServer::start().await;
        let (mut app, mut rx) = app_against(&server);
        app.handle(Msg::Loaded(Box::new(library_load())));
        press(&mut app, KeyCode::End);
        app.handle(shelf_load());
        app.stack.last_mut().unwrap().loading_more = true;
        settle(&mut app, &mut rx, "the failed page", |app| {
            !app.stack[0].loading_more
        })
        .await;
        assert!(app.screen().unwrap().loading_more);
        assert!(app.status.is_none());
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::End);
        assert_eq!(app.pending, 1);
    }

    #[tokio::test]
    async fn an_unrelated_failure_cannot_release_an_in_flight_page() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));
        press(&mut app, KeyCode::End);
        let id = app.screen().unwrap().id;
        app.handle(Msg::Failed {
            source: None,
            error: anyhow!("another request"),
        });
        assert!(app.screen().unwrap().loading_more);
        app.handle(Msg::Loaded(Box::new(Load::Page {
            screen: id,
            start: 0,
            page: Err(anyhow!("stale")),
        })));
        assert!(app.screen().unwrap().loading_more);
        assert_eq!(app.status.as_deref(), Some("another request"));
        app.handle(Msg::Loaded(Box::new(Load::Page {
            screen: id,
            start: 1,
            page: Err(anyhow!("page failure")),
        })));
        assert!(!app.screen().unwrap().loading_more);
        assert_eq!(app.status.as_deref(), Some("page failure"));
    }

    #[tokio::test]
    async fn a_page_that_outlives_the_screen_that_asked_for_it_is_dropped() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));
        press(&mut app, KeyCode::Char('G'));
        let stale = app.screen().expect("a screen is open").id;
        assert_eq!(app.pending, 1, "the tail is short of the total, so fetch");

        press(&mut app, KeyCode::Char('r'));
        app.handle(Msg::Loaded(Box::new(library_load())));
        let rows = labels(&app);
        let paged = app.screen().expect("a screen is open").paged;

        app.handle(Msg::Loaded(Box::new(Load::Page {
            screen: stale,
            start: 1,
            page: Ok(page(
                r#"{"MediaContainer":{"Metadata":[
                    {"type":"movie","title":"Solaris","year":1972,"ratingKey":"4"}
                ]}}"#,
            )),
        })));

        assert_eq!(labels(&app), rows, "a stale page must not append");
        assert_eq!(app.screen().expect("a screen is open").paged, paged);
    }

    #[tokio::test]
    async fn opening_a_shelf_asks_for_the_list_behind_it() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));
        press(&mut app, KeyCode::Char('k'));
        app.pending = 0;

        press(&mut app, KeyCode::Enter);
        assert_eq!(app.pending, 1);

        app.handle(shelf_load());
        let screen = app.screen().unwrap();
        assert_eq!(screen.title, "Recently Added");
        assert_eq!(
            screen.source,
            Source::Listing(Listing::new("/library/sections/1/all?sort=addedAt:desc"))
        );
        assert_eq!(labels(&app), ["Solaris (1972)", "Stalker (1979)"]);
    }

    #[tokio::test]
    async fn a_shelf_opened_out_pages_on_to_the_end_like_a_library_does() {
        let (mut app, _rx) = test_app();
        app.handle(shelf_load());
        app.pending = 0;

        press(&mut app, KeyCode::Char('G'));

        assert_eq!(app.pending, 1, "reaching the end asks for the next page");
        assert!(app.screen().unwrap().loading_more);
    }

    #[tokio::test]
    async fn the_server_list_offers_servers_only_and_says_which_is_in_use() {
        let (mut app, _rx) = test_app();
        app.handle(server_list());

        assert_eq!(
            labels(&app),
            vec!["<All Plex servers>", "<poemu>", "<spare>", "<pharos>"]
        );
        assert_eq!(in_use(&servers_of(&app)), vec!["server-1"]);
    }

    fn in_use(rows: &[Row]) -> Vec<&str> {
        rows.iter()
            .filter_map(|row| match row {
                Row::Server {
                    id, current: true, ..
                } => Some(id.as_deref().unwrap_or("all")),
                _ => None,
            })
            .collect()
    }

    fn servers_of(app: &App) -> Vec<Row> {
        app.screen().unwrap().visible().cloned().collect()
    }

    fn kinds(rows: &[Row]) -> Vec<Backend> {
        rows.iter()
            .filter_map(|row| match row {
                Row::Server { kind, .. } => Some(*kind),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn jellyfin_servers_are_listed_beside_plex_ones_and_can_be_the_one_in_use() {
        let state = signed_in(serde_json::json!({ "kind": "jellyfin", "id": "jf-1" }));
        let rows = servers(&state, Some(Ok(plex_resources()))).unwrap();

        use Backend::{Jellyfin, Plex};
        assert_eq!(kinds(&rows), vec![Plex, Plex, Plex, Jellyfin]);
        assert_eq!(
            in_use(&rows),
            vec!["jf-1"],
            "a Plex server is not in use while Jellyfin is"
        );
    }

    #[test]
    fn all_plex_servers_can_be_chosen_where_there_are_several() {
        let mut state = signed_in(serde_json::json!({ "kind": "plex" }));
        state.choose_all_plex("server-1");
        let listed = |state: &State, resources| {
            in_use(&servers(state, Some(Ok(resources))).unwrap())
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>()
        };
        assert_eq!(listed(&state, plex_resources()), ["all"]);

        let mut one = plex_resources();
        one.truncate(1);
        let rows = servers(&state, Some(Ok(one))).unwrap();
        assert_eq!(kinds(&rows), [Backend::Plex, Backend::Jellyfin]);

        state.choose_jellyfin(state.jellyfin[0].clone());
        assert_eq!(listed(&state, plex_resources()), ["jf-1"]);
        state.choose_plex("server-2");
        assert_eq!(listed(&state, plex_resources()), ["server-2"]);
    }

    #[test]
    fn plex_tv_not_answering_costs_only_the_plex_servers() {
        let state = signed_in(serde_json::json!({ "kind": "jellyfin", "id": "jf-1" }));
        let rows = servers(&state, Some(Err(anyhow::anyhow!("plex.tv is down")))).unwrap();
        assert_eq!(kinds(&rows), vec![Backend::Jellyfin]);

        let mut plex_only = state;
        plex_only.jellyfin.clear();
        let refused = servers(&plex_only, Some(Err(anyhow::anyhow!("plex.tv is down"))));
        assert!(
            refused.is_err(),
            "with nothing else to show, the failure is the news"
        );
    }

    #[test]
    fn with_no_plex_account_the_list_is_the_jellyfin_servers() {
        let rows = servers(
            &signed_in(serde_json::json!({ "kind": "jellyfin", "id": "jf-1" })),
            None,
        );
        assert_eq!(kinds(&rows.unwrap()), vec![Backend::Jellyfin]);
    }

    #[test]
    fn signed_in_nowhere_says_how_to_sign_in() {
        let mut state = signed_in(serde_json::json!(null));
        state.jellyfin.clear();
        let Err(error) = servers(&state, None) else {
            panic!("nothing to list should be an error");
        };
        let error = error.to_string();
        assert!(error.contains("shelfmpv login"), "{error}");
    }

    #[tokio::test]
    async fn choosing_the_server_already_in_use_just_closes_the_list() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.handle(server_list());
        assert_eq!(app.stack.len(), 2);

        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.stack.len(), 1, "should be back on home");
        assert_eq!(app.status, None, "nothing to report");
    }

    #[tokio::test]
    async fn switching_servers_is_refused_while_something_is_playing() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.handle(started("Andor"));

        press(&mut app, KeyCode::Tab);
        assert_eq!(
            app.status.as_deref(),
            Some("stop playback before switching servers")
        );
        assert_eq!(app.stack.len(), 1, "the list should not have opened");
    }

    #[tokio::test]
    async fn a_switch_drops_everything_that_belonged_to_the_old_server() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.handle(Msg::Loaded(Box::new(library_load())));
        app.posters = Posters::halfblocks();
        assert!(
            app.posters.claim(&Key::on_first("20472")),
            "first ask goes through"
        );
        assert_eq!(app.stack.len(), 2);

        app.handle(switched_to("spare", "server-2", "http://spare:32400"));

        assert_eq!(first_server(&app).base(), "http://spare:32400");
        assert!(app.stack.is_empty(), "screens belonged to the old server");
        assert_eq!(app.status.as_deref(), Some("on spare"));
        assert!(
            app.posters.claim(&Key::on_first("20472")),
            "the same rating key means something else now, so it must be asked about again"
        );
    }

    #[tokio::test]
    async fn the_server_named_is_the_one_in_use() {
        let (mut app, _rx) = test_app();
        assert_eq!((app.backend(), app.server_name()), (Backend::Plex, None));
        let keiko = || Msg::Named {
            base: "http://server:32400".into(),
            name: "keiko".into(),
        };

        app.handle(keiko());
        assert_eq!(app.server_name(), Some("keiko"));

        app.handle(switched_to_jellyfin("pharos", "jf-1", "http://pharos:8096"));
        assert_eq!(
            (app.backend(), app.server_name()),
            (Backend::Jellyfin, Some("pharos"))
        );

        app.handle(keiko());
        assert_eq!(
            app.server_name(),
            Some("pharos"),
            "a late answer from the server switched away from"
        );
    }

    #[tokio::test]
    async fn switching_between_plex_servers_sends_controllers_to_the_new_one() {
        let (mut app, _rx) = test_app();
        app.cast = Some(castable());

        app.handle(switched_to("spare", "server-2", "http://spare:32400"));
        start(&mut app, "Andor");

        let video = line(&app.cast.as_ref().unwrap().timeline(None), "video");
        assert!(video.contains("machineIdentifier=\"server-2\""), "{video}");
    }

    #[tokio::test]
    async fn a_switch_landing_during_playback_stops_it() {
        let (mut app, _rx) = test_app();
        app.cast = Some(castable());
        start(&mut app, "Andor");

        app.handle(switched_to("spare", "server-2", "http://spare:32400"));

        assert!(app.playing.is_none());
        let video = line(&app.cast.as_ref().unwrap().timeline(None), "video");
        assert!(video.contains("state=\"stopped\""), "{video}");
    }

    #[tokio::test]
    async fn a_switch_landing_before_mpv_reports_a_start_stops_it_too() {
        let (mut app, mut rx) = test_app();
        app.how.mpv.binary = "/no/such/mpv".into();
        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: "Films".into(),
            source: Source::Children("9".into()),
            page: page(
                r#"{"MediaContainer":{"Metadata":[
                    {"type":"movie","title":"Stalker","ratingKey":"7",
                     "Media":[{"Part":[{"id":1,"key":"/library/parts/1/file.mkv"}]}]}]}}"#,
            ),
        })));
        press(&mut app, KeyCode::Enter);
        assert!(app.player.is_some() && app.playing.is_none());

        app.handle(switched_to("spare", "server-2", "http://spare:32400"));

        assert!(app.player.is_none());
        while app.writes.join_next().await.is_some() {}
        while let Ok(msg) = rx.try_recv() {
            if matches!(msg, Msg::Playback(..)) {
                app.handle(msg);
            }
        }
        assert!(app.playing.is_none());
        assert_eq!(app.status.as_deref(), Some("on spare"));
    }

    #[tokio::test]
    async fn a_playback_from_before_a_switch_cannot_touch_the_new_servers_rows() {
        let (mut app, _rx) = test_app();
        start(&mut app, "Andor");
        let before = app.epoch;
        app.handle(switched_to("spare", "server-2", "http://spare:32400"));
        fill_home(&mut app);

        app.handle(Msg::Playback(
            before,
            Playback::Ended {
                id: "55".into(),
                position_ms: 950,
                duration_ms: 1000,
            },
        ));

        let Some(Row::Item(item)) = app.screen().and_then(Screen::selected) else {
            panic!("the movie should still be selected");
        };
        assert_eq!((item.is_watched(), item.offset_ms), (false, Some(500)));
    }

    fn loopback() -> cast::plex::Setup {
        cast::plex::Setup {
            player: cast::plex::Player::new("player-1", "workshop", 0),
            bind: std::net::Ipv4Addr::LOCALHOST.into(),
            interface: std::net::Ipv4Addr::UNSPECIFIED,
        }
    }

    #[tokio::test]
    async fn plex_casting_comes_and_goes_with_the_plex_server() {
        let (mut app, _rx) = test_app();
        let (tx, _cast_rx) = mpsc::channel(4);
        let target = cast::plex::Target::new("server-2", "http://spare:32400");
        let (cast, _) =
            cast::plex::start(loopback(), target, Http::new("test-client").unwrap(), tx)
                .await
                .expect("cast starts");
        let Msg::Loaded(mut switched) = switched_to("spare", "server-2", "http://spare:32400")
        else {
            unreachable!()
        };
        if let Load::Switched { cast: slot, .. } = switched.as_mut() {
            *slot = Some(cast);
        }

        app.handle(Msg::Loaded(switched));
        assert!(
            app.plex_target.is_some(),
            "the target started for the switch is kept"
        );
        start(&mut app, "Andor");
        let video = line(
            &app.cast.as_ref().expect("mirrored").timeline(None),
            "video",
        );
        assert!(video.contains("machineIdentifier=\"server-2\""), "{video}");

        app.handle(switched_to_jellyfin("pharos", "jf-1", "http://pharos:8096"));
        assert!(app.cast.is_none(), "nothing is mirrored to Plex any more");
        assert!(
            app.plex_target.is_none(),
            "and the target is gone from Plex's cast menus"
        );
    }

    #[tokio::test]
    async fn reaching_a_jellyfin_server_offers_us_to_its_controllers() {
        let mock = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/System/Info/Public"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "Id": "jf-1", "ServerName": "pharos", "Version": "12.1.0"
            })))
            .mount(&mock)
            .await;
        let mut state = signed_in(serde_json::json!({ "kind": "plex" }));
        state.jellyfin[0].base = mock.uri();
        let (tx, _rx) = mpsc::channel(4);

        let (server, cast) = reach(
            &mut state,
            Backend::Jellyfin,
            "jf-1",
            Some(loopback()),
            true,
            tx.clone(),
        )
        .await
        .expect("reached");
        assert!(server.relays_casting());
        assert!(cast.is_none(), "Jellyfin needs no target of our own");
        assert_eq!(
            state.chosen_jellyfin().map(|known| known.name.as_str()),
            Some("pharos")
        );

        let (server, _) = reach(&mut state, Backend::Jellyfin, "jf-1", None, false, tx)
            .await
            .expect("reached");
        assert!(!server.relays_casting(), "casting turned off stays off");
    }

    #[tokio::test]
    async fn playlists_page_past_fifty_items_on_scroll_and_while_filtering() {
        use wiremock::matchers::header;

        for backend in [Backend::Plex, Backend::Jellyfin] {
            let mock = MockServer::start().await;
            let (mut app, mut rx) = app_against(&mock);
            let (request, reply) = match backend {
                Backend::Plex => (
                    Mock::given(path("/playlists/7/items"))
                        .and(header("X-Plex-Container-Start", "50")),
                    serde_json::json!({"MediaContainer":{"totalSize":51,"Metadata":[{"title":"Last"}]}}),
                ),
                Backend::Jellyfin => {
                    let jellyfin = crate::jellyfin::Server::new(
                        crate::jellyfin::Http::new("test").unwrap(),
                        mock.uri(),
                        "server".into(),
                        "user".into(),
                        "token".into(),
                    );
                    app.servers[0].server = Some(jellyfin.into());
                    (
                        Mock::given(path("/Playlists/7/Items"))
                            .and(query_param("startIndex", "50")),
                        serde_json::json!({"TotalRecordCount":51,"Items":[{"Name":"Last"}]}),
                    )
                }
            };
            request
                .respond_with(ResponseTemplate::new(200).set_body_json(reply))
                .expect(1)
                .mount(&mock)
                .await;
            app.stack.push(Screen::new(
                ServerId::default(),
                "Mix".into(),
                Source::Playlist("7".into()),
                vec![
                    Row::Item(Item {
                        title: Some("First".into()),
                        ..Item::default()
                    });
                    50
                ],
                51,
            ));
            match backend {
                Backend::Plex => press(&mut app, KeyCode::End),
                Backend::Jellyfin => {
                    press(&mut app, KeyCode::Char('/'));
                    type_in(&mut app, "last");
                    press(&mut app, KeyCode::Enter);
                }
            }
            assert_eq!(app.pending, 1);
            settle(&mut app, &mut rx, "playlist tail", |app| app.pending == 0).await;
            assert_eq!(app.screen().unwrap().paged, 51);
            assert_eq!(labels(&app).last().unwrap(), "Last");
            if backend == Backend::Jellyfin {
                assert_eq!(labels(&app), ["Last"]);
            }
            press(&mut app, KeyCode::End);
            assert_eq!(app.pending, 0);
        }
    }

    #[tokio::test]
    async fn a_playlist_opens_onto_what_is_on_it() {
        let mock = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/playlists/all"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"MediaContainer":{"size":1,"totalSize":1,"Metadata":[
                    {"type":"playlist","title":"Black Country, New Road Mix",
                     "ratingKey":"10681","playlistType":"audio","leafCount":114,
                     "composite":"/playlists/10681/composite/1790118065"}
                ]}}"#,
            ))
            .mount(&mock)
            .await;
        Mock::given(method("GET"))
            .and(path("/playlists/10681/items"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"MediaContainer":{"size":2,"totalSize":2,"Metadata":[
                    {"type":"track","title":"Change","ratingKey":"9499"},
                    {"type":"track","title":"Ready or Not","ratingKey":"9145"}
                ]}}"#,
            ))
            .mount(&mock)
            .await;
        Mock::given(method("GET"))
            .and(path("/library/metadata/10681/children"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&mock)
            .await;

        let (mut app, mut rx) = app_against(&mock);
        fill_home(&mut app);

        press(&mut app, KeyCode::Char('G'));
        assert_eq!(
            app.screen().and_then(Screen::selected).map(Row::label),
            Some("Playlists".to_string()),
            "the last thing on home is the way in to playlists"
        );

        press(&mut app, KeyCode::Enter);
        settle(&mut app, &mut rx, "the list of playlists", |app| {
            labels(app) == ["Black Country, New Road Mix"]
        })
        .await;

        press(&mut app, KeyCode::Enter);
        settle(&mut app, &mut rx, "what is on the playlist", |app| {
            labels(app) == ["Change", "Ready or Not"]
        })
        .await;

        assert_eq!(
            app.screen().map(|screen| screen.source.clone()),
            Some(Source::Playlist("10681".into())),
            "the screen remembers which playlist it is, so playing out of it can queue it"
        );
    }

    #[tokio::test]
    async fn an_item_its_listing_described_only_in_part_is_fetched_in_full() {
        let mock = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/metadata/21192"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"MediaContainer":{"Metadata":[
                    {"type":"movie","title":"Tony","ratingKey":"21192",
                     "Media":[{"width":3836,"height":2072,"videoCodec":"hevc",
                               "container":"mkv","Part":[{"size":20187433984,"Stream":[
                                   {"streamType":1,"codec":"hevc","DOVIPresent":true,
                                    "HDR10PlusPresent":true,"colorTrc":"smpte2084"}
                               ]}]}]}
                ]}}"#,
            ))
            .expect(1)
            .mount(&mock)
            .await;

        let (mut app, mut rx) = app_against(&mock);
        app.handle(partial_load());

        let msg = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("the rest of the item should be fetched")
            .expect("the channel stays open");
        app.handle(msg);

        let range = app
            .details
            .get(&Key::on_first("21192"))
            .and_then(|held| held.item.video_stream())
            .and_then(|stream| stream.range.clone());
        assert_eq!(
            range.as_deref(),
            Some("DoVi/HDR10+"),
            "what the listing left out is what the fetch is for"
        );
    }

    #[tokio::test]
    async fn a_track_is_fetched_in_full_the_same_as_anything_else() {
        let mock = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/metadata/8432"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"MediaContainer":{"Metadata":[
                    {"type":"track","title":"Vampire Empire","ratingKey":"8432",
                     "Media":[{"audioCodec":"flac","container":"flac","bitrate":3037,
                       "Part":[{"size":89579660,"Stream":[
                           {"streamType":2,"codec":"flac","bitDepth":24,
                            "samplingRate":96000,"audioChannelLayout":"stereo"}
                       ]}]}]}
                ]}}"#,
            ))
            .expect(1)
            .mount(&mock)
            .await;

        let (mut app, mut rx) = app_against(&mock);
        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: "Mind Palace Music".into(),
            source: Source::Children("229".into()),
            page: page(
                r#"{"MediaContainer":{"size":1,"totalSize":1,"Metadata":[
                    {"type":"track","title":"Vampire Empire","ratingKey":"8432",
                     "Media":[{"audioCodec":"flac","container":"flac","bitrate":3037,
                               "Part":[{"size":89579660}]}]}
                ]}}"#,
            ),
        })));

        let msg = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("a track should be asked about, having no streams either")
            .expect("the channel stays open");
        app.handle(msg);

        let depth = app
            .details
            .get(&Key::on_first("8432"))
            .and_then(|held| held.item.audio_stream())
            .and_then(|stream| stream.bit_depth);
        assert_eq!(
            depth,
            Some(24),
            "what the listing left out is the recording"
        );
    }

    #[tokio::test]
    async fn an_album_is_asked_about_because_no_listing_says_what_is_on_it() {
        let mock = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/metadata/229"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"MediaContainer":{"Metadata":[
                    {"type":"album","title":"Mind Palace Music","ratingKey":"229",
                     "studio":"Carpark Records","leafCount":11,"viewedLeafCount":7}
                ]}}"#,
            ))
            .expect(1)
            .mount(&mock)
            .await;
        Mock::given(method("GET"))
            .and(path("/library/metadata/229/children"))
            .and(query_param("includeElements", "Stream"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"MediaContainer":{"size":2,"Metadata":[
                    {"type":"track","title":"Parapet","ratingKey":"230",
                     "Media":[{"audioCodec":"flac","container":"flac",
                       "Part":[{"Stream":[{"streamType":2,"codec":"flac","bitDepth":16,
                           "samplingRate":44100,"audioChannelLayout":"stereo"}]}]}]},
                    {"type":"track","title":"Nanou2","ratingKey":"231",
                     "Media":[{"audioCodec":"flac","container":"flac",
                       "Part":[{"Stream":[{"streamType":2,"codec":"flac","bitDepth":16,
                           "samplingRate":44100,"audioChannelLayout":"stereo"}]}]}]}
                ]}}"#,
            ))
            .expect(1)
            .mount(&mock)
            .await;

        let (mut app, mut rx) = app_against(&mock);
        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: "Albums".into(),
            source: Source::Section("3".into()),
            page: page(
                r#"{"MediaContainer":{"size":1,"totalSize":1,"Metadata":[
                    {"type":"album","title":"Mind Palace Music","ratingKey":"229","year":2023}
                ]}}"#,
            ),
        })));

        let msg = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("an album should be asked about")
            .expect("the channel stays open");
        app.handle(msg);

        assert_eq!(
            app.details
                .get(&Key::on_first("229"))
                .and_then(|held| held.item.leaves),
            Some(11),
            "what the listing left out is the count of what is inside"
        );
        assert_eq!(
            app.details
                .get(&Key::on_first("229"))
                .map(|held| held.contents.len())
                .unwrap_or_default(),
            2,
            "an album is not a file, so it is described by the files it is made of"
        );
        assert_eq!(
            app.details
                .get(&Key::on_first("229"))
                .and_then(|held| held.contents.first())
                .and_then(|track| track.audio_stream())
                .and_then(|stream| stream.sample_rate),
            Some(44_100),
            "and the tracks have to arrive with their streams to be any use"
        );
    }

    #[tokio::test]
    async fn an_item_already_described_in_full_is_left_alone() {
        let mock = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"MediaContainer":{}}"#))
            .expect(0)
            .mount(&mock)
            .await;

        let (mut app, _rx) = app_against(&mock);
        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: "Continue Watching".into(),
            source: Source::Listing(Listing::new("/hubs/continueWatching")),
            page: page(
                r#"{"MediaContainer":{"size":1,"totalSize":1,"Metadata":[
                    {"type":"clip","title":"Cautionary Tale","ratingKey":"31000",
                     "Media":[{"width":3840,"height":1920,"videoCodec":"hevc",
                               "container":"mkv","Part":[{"size":6553600000,"Stream":[
                                   {"streamType":1,"codec":"hevc","DOVIPresent":true,
                                    "HDR10PlusPresent":true,"colorTrc":"smpte2084"}
                               ]}]}]}
                ]}}"#,
            ),
        })));

        assert!(
            app.details.claim(&Key::on_first("31000")),
            "the item was never asked about, so the question is still open"
        );

        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: "TV Shows".into(),
            source: Source::Section("2".into()),
            page: page(
                r#"{"MediaContainer":{"size":1,"totalSize":1,"Metadata":[
                    {"type":"season","title":"Season 1","ratingKey":"40000",
                     "leafCount":36,"viewedLeafCount":30}
                ]}}"#,
            ),
        })));
        assert!(
            app.details.claim(&Key::on_first("40000")),
            "a listing that counted the episodes left nothing to ask"
        );

        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: "Mind Palace Music".into(),
            source: Source::Children("229".into()),
            page: page(
                r#"{"MediaContainer":{"size":1,"totalSize":1,"Metadata":[
                    {"type":"track","title":"Parapet","ratingKey":"230",
                     "Media":[{"audioCodec":"flac","container":"flac","bitrate":823,
                       "Part":[{"size":9625332,"Stream":[
                           {"streamType":2,"codec":"flac","bitDepth":16,
                            "samplingRate":44100,"audioChannelLayout":"stereo"}
                       ]}]}]}
                ]}}"#,
            ),
        })));
        assert!(
            app.details.claim(&Key::on_first("230")),
            "a track whose streams the listing carried has nothing left to ask"
        );
    }

    #[tokio::test]
    async fn answers_from_the_server_left_behind_are_not_shown_on_the_next() {
        let slow = MockServer::start().await;
        let delay = std::time::Duration::from_millis(150);
        let movie = r#"{"MediaContainer":{"Metadata":[
            {"type":"movie","title":"From the first","ratingKey":"1"}]}}"#;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(movie)
                    .set_delay(delay),
            )
            .mount(&slow)
            .await;
        let next = MockServer::start().await;
        Mock::given(path("/library/metadata/1"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"MediaContainer":{"Metadata":[
                    {"type":"movie","title":"From the second","ratingKey":"1"}]}}"#,
            ))
            .mount(&next)
            .await;

        let (mut app, mut rx) = app_against(&slow);
        app.open(
            ServerId::default(),
            "Film".into(),
            Source::Children("1".into()),
        );
        app.open(
            ServerId::default(),
            "Broken".into(),
            Source::Listing(Listing::new("bad path")),
        );
        let row = |title: &str| {
            Msg::Loaded(Box::new(Load::Screen {
                title: title.into(),
                source: Source::Children("9".into()),
                page: page(
                    r#"{"MediaContainer":{"Metadata":[
                        {"type":"movie","title":"Listed","ratingKey":"1"}]}}"#,
                ),
            }))
        };
        app.handle(row("first"));
        app.handle(switched_to("poemu", "p-1", &next.uri()));
        app.handle(row("second"));

        while let Ok(Some(msg)) = tokio::time::timeout(delay * 3, rx.recv()).await {
            app.handle(msg);
        }
        assert_eq!(app.pending, 0);
        assert!(
            app.stack.iter().all(|screen| screen.title != "Film"),
            "a listing of the first server"
        );
        let told = app
            .details
            .get(&Key::on_first("1"))
            .and_then(|d| d.item.title.as_deref());
        assert_eq!(told, Some("From the second"));
    }

    #[tokio::test]
    async fn a_row_of_the_second_server_leads_only_to_the_second_server() {
        use wiremock::matchers::header;

        let (first, second) = (MockServer::start().await, MockServer::start().await);
        let shows = |ids: std::ops::Range<i64>| {
            let shows: Vec<_> = ids
                .map(|n| {
                    serde_json::json!({"type": "show", "title": format!("Show {n}"),
                        "ratingKey": n.to_string(), "thumb": "/thumb"})
                })
                .collect();
            serde_json::json!({"MediaContainer": {"totalSize": 51, "Metadata": shows}})
        };
        let episode = serde_json::json!({"MediaContainer": {"Metadata": [
            {"type": "episode", "title": "Pilot", "ratingKey": "90",
             "Media": [{"Part": [{"id": 1, "key": "/library/parts/1/file.mkv"}]}]}
        ]}});
        let library = "/library/sections/1/all";
        for (request, reply) in [
            (
                Mock::given(path("/hubs/sections/1")),
                serde_json::json!({"MediaContainer": {}}),
            ),
            (
                Mock::given(path(library)).and(header("X-Plex-Container-Start", "0")),
                shows(0..50),
            ),
            (
                Mock::given(path(library)).and(header("X-Plex-Container-Start", "50")),
                shows(50..51),
            ),
            (
                Mock::given(path("/library/sections/1/sorts")),
                serde_json::json!({"MediaContainer": {}}),
            ),
            (
                Mock::given(path("/library/metadata/50/children")),
                episode.clone(),
            ),
            (Mock::given(path("/library/metadata/90")), episode.clone()),
            (Mock::given(path("/library/metadata/1")), episode),
            (Mock::given(path("/:/scrobble")), serde_json::json!({})),
        ] {
            request
                .respond_with(ResponseTemplate::new(200).set_body_json(reply))
                .mount(&second)
                .await;
        }

        let (mut app, mut rx) = app_against(&first);
        let (other, _) = app_against(&second);
        app.servers.extend(other.servers);
        app.posters = Posters::halfblocks();
        app.how.mpv.binary = "/no/such/mpv".into();
        let [_, _, libraries] = home_loads();
        let libraries = Msg::Loaded(Box::new(libraries));
        app.handle(Msg::From(0, ServerId(1), Box::new(libraries)));

        press(&mut app, KeyCode::Enter);
        settle(&mut app, &mut rx, "the library", |app| app.stack.len() == 2).await;
        press(&mut app, KeyCode::Char('s'));
        settle(&mut app, &mut rx, "the orderings", |app| {
            app.stack.len() == 3
        })
        .await;
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::End);
        settle(&mut app, &mut rx, "the last page", |app| {
            labels(app).last().is_some_and(|label| label == "Show 50")
        })
        .await;
        press(&mut app, KeyCode::End);
        press(&mut app, KeyCode::Enter);
        let pilot = Key {
            server: ServerId(1),
            id: "90".into(),
        };
        settle(&mut app, &mut rx, "the show", |app| {
            app.stack.len() == 3 && app.details.get(&pilot).is_some()
        })
        .await;

        press(&mut app, KeyCode::Char('w'));
        press(&mut app, KeyCode::Enter);
        settle(&mut app, &mut rx, "the mark and playback", |app| {
            app.marks.is_empty() && app.player.is_none()
        })
        .await;

        let Msg::Playback(_, playing) = started("Pilot") else {
            unreachable!()
        };
        app.handle(Msg::Playback(app.epoch, playing));
        app.navigate(cast::Nav::Home);
        app.open_quality();
        app.choose_quality(Quality::Original);
        settle(&mut app, &mut rx, "the restart", |app| {
            app.pending == 0 && app.player.is_none()
        })
        .await;

        let requests = second.received_requests().await.expect("recorded");
        for asked in [
            "/library/sections/1/sorts",
            "/library/metadata/90",
            "/photo/:/transcode",
            "/:/scrobble",
            "/library/metadata/1",
        ] {
            assert!(requests.iter().any(|r| r.url.path() == asked), "{asked}");
        }
        let started = "/video/:/transcode/universal/decision";
        let started = requests.iter().filter(|r| r.url.path() == started);
        assert_eq!(started.count(), 2, "played, then played again");
        // A mark asks every server for home again.
        let home = [
            "/hubs/continueWatching",
            "/hubs/promoted",
            "/library/sections/all",
        ];
        let mut requests = first.received_requests().await.expect("recorded");
        requests.retain(|r| !home.contains(&r.url.path()));
        assert!(requests.is_empty(), "{requests:?}");
    }

    #[tokio::test]
    async fn the_detail_pane_never_shows_the_other_servers_film_of_the_same_id() {
        use ratatui::style::Color;

        async fn describing(story: &str, colour: [u8; 3]) -> MockServer {
            let mock = MockServer::start().await;
            let mut png = std::io::Cursor::new(Vec::new());
            image::RgbImage::from_pixel(40, 60, image::Rgb(colour))
                .write_to(&mut png, image::ImageFormat::Png)
                .expect("encoded");
            Mock::given(path("/photo/:/transcode"))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(png.into_inner()))
                .mount(&mock)
                .await;
            let film = serde_json::json!({"MediaContainer": {"Metadata": [
                {"type": "movie", "title": "Film", "ratingKey": "55", "summary": story}]}});
            Mock::given(path("/library/metadata/55"))
                .respond_with(ResponseTemplate::new(200).set_body_json(film))
                .mount(&mock)
                .await;
            mock
        }
        fn shown(app: &mut App) -> [bool; 4] {
            let backend = ratatui::backend::TestBackend::new(160, 30);
            let mut terminal = ratatui::Terminal::new(backend).expect("a terminal");
            terminal
                .draw(|frame| crate::ui::draw::draw(frame, app))
                .expect("drawn");
            let cells = &terminal.backend().buffer().content;
            let text: String = cells.iter().map(|cell| cell.symbol()).collect();
            let painted = |colour| {
                cells
                    .iter()
                    .any(|cell| [cell.fg, cell.bg].contains(&colour))
            };
            [
                text.contains("Told by the first"),
                painted(Color::Rgb(250, 0, 0)),
                text.contains("Told by the second"),
                painted(Color::Rgb(0, 0, 250)),
            ]
        }

        let first = describing("Told by the first", [250, 0, 0]).await;
        let second = describing("Told by the second", [0, 0, 250]).await;
        let (mut app, mut rx) = app_against(&first);
        let (other, _) = app_against(&second);
        app.servers.extend(other.servers);
        app.posters = Posters::halfblocks();
        let films = r#"{"MediaContainer":{"Metadata":[
            {"type":"movie","title":"Film","ratingKey":"55","thumb":"/thumb"}]}}"#;
        let mut rows: Vec<Row> = item_rows(ServerId::default(), page(films).items).collect();
        rows.extend(item_rows(ServerId(1), page(films).items));
        let source = Source::Children("1".into());
        app.stack = vec![Screen::new(
            ServerId::default(),
            "Films".into(),
            source,
            rows,
            2,
        )];

        for (key, whole) in [
            (KeyCode::Up, [true, true, false, false]),
            (KeyCode::Down, [false, false, true, true]),
        ] {
            press(&mut app, key);
            loop {
                let now = shown(&mut app);
                if now == whole {
                    break;
                }
                assert!(
                    now.iter().zip(whole).all(|(now, own)| !now || own),
                    "{now:?}"
                );
                let msg = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
                    .await
                    .expect("the film is described")
                    .expect("the channel stays open");
                app.handle(msg);
            }
        }
        press(&mut app, KeyCode::Up);
        assert_eq!(shown(&mut app), [true, true, false, false]);

        let key = Key {
            server: ServerId(1),
            id: "55".into(),
        };
        let held = app.details.get(&key).expect("still held");
        assert_eq!(held.item.server, ServerId(1));
    }

    #[tokio::test]
    async fn rows_passed_at_speed_are_not_all_asked_about() {
        let plex = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(r#"{"MediaContainer":{"Metadata":[{"type":"movie"}]}}"#)
                    .set_delay(std::time::Duration::from_millis(100)),
            )
            .mount(&plex)
            .await;
        let (mut app, mut rx) = app_against(&plex);
        let films: Vec<_> = (0..40)
            .map(|n| serde_json::json!({"type": "movie", "ratingKey": n.to_string()}))
            .collect();
        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: "Films".into(),
            source: Source::Children("1".into()),
            page: page(&serde_json::json!({"MediaContainer": {"Metadata": films}}).to_string()),
        })));
        for _ in 0..39 {
            press(&mut app, KeyCode::Char('j'));
        }
        settle(&mut app, &mut rx, "the row stopped on", |app| {
            app.details.get(&Key::on_first("39")).is_some()
        })
        .await;
        let asked = plex.received_requests().await.unwrap().len();
        assert_eq!(asked, LOOKUPS + 1, "the first few, then the last");
    }

    #[tokio::test]
    async fn refreshing_drops_descriptions_fetched_before_it() {
        let mock = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/metadata/77"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"MediaContainer":{"Metadata":[
                    {"type":"movie","title":"Stalker","ratingKey":"77","duration":100,
                     "viewOffset":50,"Media":[{"videoCodec":"h264","Part":[{"Stream":[
                        {"streamType":1,"codec":"h264"}]}]}]}
                ]}}"#,
            ))
            .mount(&mock)
            .await;
        Mock::given(method("GET"))
            .and(path("/library/sections/1/all"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"MediaContainer":{"size":1,"totalSize":1,"Metadata":[
                    {"type":"movie","title":"Stalker","ratingKey":"77","duration":100,
                     "viewOffset":99,"Media":[{"videoCodec":"h264","Part":[{}]}]}
                ]}}"#,
            ))
            .mount(&mock)
            .await;

        let (mut app, mut rx) = app_against(&mock);
        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: "Movies".into(),
            source: Source::Section("1".into()),
            page: page(
                r#"{"MediaContainer":{"size":1,"totalSize":1,"Metadata":[
                    {"type":"movie","title":"Stalker","ratingKey":"77","duration":100,
                     "viewOffset":50,"Media":[{"videoCodec":"h264","Part":[{}]}]}
                ]}}"#,
            ),
        })));

        let msg = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("the film is described in full")
            .expect("the channel stays open");
        app.handle(msg);
        assert!(
            app.details.get(&Key::on_first("77")).is_some(),
            "it arrived"
        );

        press(&mut app, KeyCode::Char('r'));
        assert!(
            app.details.get(&Key::on_first("77")).is_none(),
            "what was fetched before the refresh cannot speak for what is after it"
        );

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.details.get(&Key::on_first("77")).is_none() {
            let msg = tokio::time::timeout_at(deadline, rx.recv())
                .await
                .expect("the film is described again")
                .expect("the channel stays open");
            app.handle(msg);
        }
    }

    #[tokio::test]
    async fn an_artist_is_not_asked_what_it_is_made_of() {
        let mock = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/metadata/300"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"MediaContainer":{"Metadata":[
                    {"type":"artist","title":"Aphex Twin","ratingKey":"300"}
                ]}}"#,
            ))
            .expect(1)
            .mount(&mock)
            .await;
        Mock::given(method("GET"))
            .and(path("/library/metadata/300/children"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&mock)
            .await;

        let (mut app, mut rx) = app_against(&mock);
        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: "Artists".into(),
            source: Source::Section("3".into()),
            page: page(
                r#"{"MediaContainer":{"size":1,"totalSize":1,"Metadata":[
                    {"type":"artist","title":"Aphex Twin","ratingKey":"300"}
                ]}}"#,
            ),
        })));

        let msg = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("the artist itself is still asked about")
            .expect("the channel stays open");
        app.handle(msg);

        assert!(
            app.details
                .get(&Key::on_first("300"))
                .is_some_and(|held| held.contents.is_empty()),
            "nothing was asked for and nothing came back"
        );
    }
}
