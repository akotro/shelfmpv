use anyhow::{bail, Context, Result};
use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use tokio::signal::unix::Signal;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::cast;
use crate::config::Config;
use crate::details::{Detail, Details};
use crate::event::{Epoch, Load, Menu, Msg, Narrowing, Playback, Refine, Source};
use crate::media::{Choice, Facet, Item, Letter, Listing, PageItems, Shelf, Sort};
use crate::playback::{self, Kind};
use crate::plex::timeline::Slot;
use crate::plex::{self, Http, Page};
use crate::quality::{Quality, LADDER};
use crate::screen::{Backend, Pick, Prompt, PromptKind, Row, Screen};
use crate::server::Server;
use crate::ui::poster::{self, Posters};

const PAGE_SIZE: i64 = 50;
/// How close to the end of the loaded rows the cursor gets before the next page is
/// requested.
const PREFETCH_MARGIN: usize = 10;

pub struct App {
    server: Server,
    tx: mpsc::Sender<Msg>,
    player: Option<playback::Handle>,
    /// Detached work whose side effect is the whole point, so quitting has to wait for
    /// it. Plain data fetches stay off this set - dropping those on exit is free.
    writes: JoinSet<()>,
    pub stack: Vec<Screen>,
    pub status: Option<String>,
    pub prompt: Option<Prompt>,
    pub help: bool,
    /// Where the last frame put the things a click can land on. Filled in by the drawing
    /// code, since nothing else knows how wide the window turned out to be.
    pub hits: Hits,
    /// The recent logs, and the pane that shows them. A log printed to the terminal
    /// would sit on top of the frame until something drew over it, so this is where
    /// they are read instead.
    pub logs: crate::logging::Records,
    pub logs_open: bool,
    /// How far back through the logs the pane has been scrolled, in rows from the
    /// newest. Nought follows whatever is being said now.
    pub logs_scroll: usize,
    /// Warnings counted as of the last look, so the header can say that something has
    /// gone wrong since without saying it forever afterwards.
    pub logs_seen: u64,
    pub playing: Option<Playing>,
    /// What the server in use is called, once it has said. Kept apart from `server`
    /// because the name arrives after it: asked for at the start, or brought by a switch.
    pub server_name: Option<String>,
    pub pending: usize,
    pub tick: usize,
    pub quit: bool,
    /// Replaced with `Posters::detect()` once the terminal has been asked what it can
    /// draw. Disabled until then, so nothing fetches artwork it cannot show.
    pub posters: Posters,
    /// The whole of items whose listing described only part of them, so the detail panel
    /// says the same things wherever a row was reached from.
    pub details: Details,
    /// Set when shelfmpv is castable. Everything that happens to playback is mirrored
    /// here so remote controllers see it.
    pub cast: Option<std::sync::Arc<cast::plex::Shared>>,
    /// How to be cast to, kept so that switching server can offer us from the new one.
    /// `None` when casting is turned off.
    pub casting: Option<cast::plex::Setup>,
    /// The Plex cast target `cast` belongs to, while there is one. Held here rather than
    /// by whoever started it because a switch away from Plex has to take us out of Plex's
    /// cast menus, and a switch back has to put us in again.
    plex_target: Option<cast::plex::Cast>,
    /// Which playback is the current one. Bumped every time one is started, so that a
    /// replaced playback's parting messages can be told from its successor's.
    epoch: Epoch,
    /// Shelves to keep off home, named as the server names them. What belongs on home is
    /// the server's to say; this is the one say we keep over it.
    pub hidden_shelves: Vec<String>,
    /// How to play: which mpv, whether to step over intros, and how much of a file to
    /// ask the server for. Defaulted here so tests need not care, and replaced by
    /// `ui::run` with what the config, environment and command line settled on.
    pub how: playback::How,
    /// Live only once a front end has asked to be told about changes, which keeps tests
    /// off the network.
    events: Option<tokio::task::AbortHandle>,
    home: HomeRows,
}

impl App {
    pub fn new(server: Server, tx: mpsc::Sender<Msg>) -> Self {
        Self {
            server,
            tx,
            player: None,
            writes: JoinSet::new(),
            stack: Vec::new(),
            status: None,
            prompt: None,
            help: false,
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
            home: HomeRows::default(),
            cast: None,
            casting: None,
            plex_target: None,
            hidden_shelves: Vec::new(),
            how: playback::How::default(),
            epoch: 0,
            events: None,
            server_name: None,
        }
    }

    /// Take the server's change feed, so what someone does elsewhere reaches the screen
    /// without anyone pressing anything. Nothing pushes until this is called.
    pub fn watch_server(&mut self) {
        let listening = tokio::spawn(self.server.clone().listen(self.tx.clone()));
        if let Some(previous) = self.events.replace(listening.abort_handle()) {
            previous.abort();
        }
    }

    /// Which kind of server is in use.
    pub fn backend(&self) -> Backend {
        match self.server {
            Server::Plex(_) => Backend::Plex,
            Server::Jellyfin(_) => Backend::Jellyfin,
        }
    }

    /// Ask the server what it is called, for the header. Only the start has to ask: a
    /// switch arrives with the name the server was picked by. Nothing is said when it
    /// will not tell, since the kind of server still goes up without it.
    pub fn name_server(&self) {
        let (server, tx) = (self.server.clone(), self.tx.clone());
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

    /// Stop mpv and wait for the final progress ping. Must be awaited before exit.
    pub async fn shutdown(&mut self) {
        if let Some(events) = self.events.take() {
            events.abort();
        }
        if let Some(player) = self.player.take() {
            player.shutdown().await;
        }
        while self.writes.join_next().await.is_some() {}
        if let Some(target) = self.plex_target.take() {
            target.shutdown().await;
        }
    }

    /// Be a Plex cast target: mirror playback to it, and say goodbye through it on the
    /// way out.
    pub fn hold(&mut self, target: cast::plex::Cast) {
        self.cast = Some(target.shared.clone());
        // Two switches in quick succession can each start one; only the last is wanted.
        if let Some(before) = self.plex_target.replace(target) {
            tokio::spawn(before.shutdown());
        }
    }

    /// Stop being a Plex cast target, now that the media no longer comes from Plex. A
    /// Plex controller that found us would otherwise send us items we cannot play.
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
        match msg {
            Msg::Tick => self.tick = self.tick.wrapping_add(1),
            Msg::Refresh => self.catch_up(),
            // Asked of the server in use at the start, which a quick switch can have
            // replaced by the time it answers.
            Msg::Named { base, name } => {
                if self.server.base() == base {
                    self.server_name = Some(name);
                }
            }
            // A session reports itself every few seconds for as long as it runs. That is
            // worth acting on only where sessions are what is on screen: anywhere else it
            // would rebuild the screen under the viewer for the length of a film. The
            // cursor survives because a refresh takes the place of the screen it refreshes.
            Msg::Sessions => {
                if matches!(
                    self.screen().map(|screen| &screen.source),
                    Some(Source::Sessions)
                ) {
                    self.refresh();
                }
            }
            Msg::Input(Event::Key(key)) if key.kind == KeyEventKind::Press => self.on_key(key),
            Msg::Input(Event::Mouse(mouse)) => self.on_mouse(mouse),
            Msg::Input(_) => {}
            Msg::Loaded(load) => {
                self.pending = self.pending.saturating_sub(1);
                self.status = None;
                self.apply(*load);
            }
            Msg::Failed(error) => {
                self.pending = self.pending.saturating_sub(1);
                self.status = Some(error);
                if let Some(screen) = self.stack.last_mut() {
                    screen.loading_more = false;
                }
            }
            Msg::Playback(playback) => self.on_playback(playback),
            Msg::Cast(remote) => self.on_cast(remote),
            Msg::Poster(key, image) => self.posters.insert(key, *image),
            Msg::Details(detail) => self.details.insert(*detail),
        }
        // Every message that can move the cursor lands here, so this is the one place
        // the selection's artwork and full description have to be kept in step with it.
        self.fetch_poster();
        self.fetch_details();
    }

    /// Fetches the whole of the selected item when the listing it came from described
    /// only part of it.
    ///
    /// Which listings carry the streams is the server's business and is not consistent,
    /// so what is missing is checked for rather than inferred from where the row came
    /// from. Deliberately not counted in `pending`: the listing's own description already
    /// draws, and this only ever adds to it.
    fn fetch_details(&mut self) {
        let Some(Row::Item(item)) = self.screen().and_then(|s| s.selected()) else {
            return;
        };
        // A session already describes itself, and the library's answer would be discarded.
        if item.is_session() {
            return;
        }
        // Worth asking only where the listing is known to have left something out. A file
        // whose streams are missing cannot say what kind of picture or sound it is; an
        // item with no file is described by what is inside it instead, and albums are
        // the kind that arrive without that count while shows and seasons carry theirs.
        let missing = match item.best_media() {
            Some(_) => item.video_stream().is_none() && item.audio_stream().is_none(),
            None => item.leaves.is_none(),
        };
        if !missing {
            return;
        }
        let Some(key) = item.id.clone() else {
            return;
        };
        if !self.details.claim(&key) {
            return;
        }

        let (server, tx) = (self.server.clone(), self.tx.clone());
        tokio::spawn(async move {
            let item = match server.metadata(&key).await {
                Ok(container) => container.items.into_iter().next(),
                // What the listing gave is still on screen; a fuller description is an
                // addition to it, not a precondition for it.
                Err(e) => return tracing::warn!(key, "details: {e:#}"),
            };
            let Some(item) = item else {
                return tracing::warn!(key, "details: the server returned no item");
            };

            // An album is not a file, so there is nothing about it to describe except what
            // it is made of - asked for with its streams, which children otherwise leave
            // out. Only where the item says it holds something: an album counts its
            // tracks, an artist does not count its songs.
            let contents = match item.best_media().is_none() && item.leaves.is_some() {
                true => match server.children_described(&key).await {
                    Ok(container) => container.items,
                    Err(e) => {
                        tracing::warn!(key, "details: contents: {e:#}");
                        Vec::new()
                    }
                },
                false => Vec::new(),
            };

            let detail = Detail {
                key,
                item,
                contents,
            };
            let _ = tx.send(Msg::Details(Box::new(detail))).await;
        });
    }

    fn fetch_poster(&mut self) {
        let Some(Row::Item(item)) = self.screen().and_then(|s| s.selected()) else {
            return;
        };
        let (Some(key), Some(art)) = (item.id.clone(), item.artwork().cloned()) else {
            return;
        };
        if !self.posters.claim(&key) {
            return;
        }

        let (server, tx) = (self.server.clone(), self.tx.clone());
        tokio::spawn(async move {
            let decoded = server
                .photo(&art, poster::WIDTH, poster::HEIGHT)
                .await
                .and_then(|bytes| Ok(image::load_from_memory(&bytes)?));
            match decoded {
                Ok(image) => {
                    let _ = tx.send(Msg::Poster(key, Box::new(image))).await;
                }
                // Artwork is decoration; a missing poster is not worth a status line.
                Err(e) => tracing::warn!(key, "poster: {e:#}"),
            }
        });
    }

    fn open_servers(&mut self) {
        if let Some(reason) = self.busy_playing() {
            self.status = Some(reason);
            return;
        }
        self.spawn(|_| async move {
            let cfg = Config::load()?;
            let plex = match cfg.plex.token.as_deref() {
                Some(token) => Some(Http::new(&cfg.client_id)?.resources(token).await),
                None => None,
            };
            Ok(Load::Servers(servers(&cfg, plex)?))
        });
    }

    /// Reach the chosen server and write it down, so the next run starts there too. The
    /// switch itself only happens once this lands, so a failure leaves the run untouched.
    ///
    /// Casting comes along. A Jellyfin server is offered us as it is reached; a Plex one
    /// gets a cast target started here when there is none to point at it, so that it is
    /// announcing by the time the switch lands.
    fn switch_to(&mut self, kind: Backend, id: String, name: String) {
        if let Some(reason) = self.busy_playing() {
            self.status = Some(reason);
            return;
        }
        self.status = Some(format!("switching to {name}..."));
        let casting = self.casting.clone();
        let targeting = self.plex_target.is_some();
        let tx = self.tx.clone();
        self.spawn(move |_| async move {
            let mut cfg = Config::load()?;
            let (server, cast) = reach(&mut cfg, kind, &id, casting, targeting, tx).await?;
            cfg.save()?;
            Ok(Load::Switched {
                server: Box::new(server),
                id,
                name,
                cast,
            })
        });
    }

    fn maybe_load_more(&mut self) {
        let Some(screen) = self.stack.last() else {
            return;
        };
        let near_end = screen.state.selected().unwrap_or(0) + PREFETCH_MARGIN >= screen.view.len();
        // Scrolling towards the end is the usual reason to want more rows. A filter is the
        // other one: it matches only what we are already holding, so it cannot see a page
        // that was never fetched, and it wants the section whole.
        if near_end || screen.filter.is_some() {
            self.load_more();
        }
    }

    fn load_more(&mut self) {
        let Some(screen) = self.stack.last() else {
            return;
        };
        let paginated = matches!(
            screen.source,
            Source::Section(_) | Source::Listing(_) | Source::Refined(_)
        );
        let more_available = (screen.paged as i64) < screen.total;

        if !paginated || screen.loading_more || !more_available {
            return;
        }

        let source = screen.source.clone();
        let start = screen.paged as i64;
        let screen_id = screen.id;

        self.stack.last_mut().expect("screen exists").loading_more = true;
        self.spawn(move |server| async move {
            let page = Page {
                start,
                size: PAGE_SIZE,
            };
            Ok(Load::Page {
                screen: screen_id,
                page: page_of(&server, &source, page).await?,
            })
        });
    }

    /// Something on the server changed. Whatever is in front of the viewer has to catch
    /// up, and so does home underneath it: Continue Watching is the row a finished episode
    /// falls out of, and the viewer will be back there soon enough.
    fn catch_up(&mut self) {
        self.refresh();
        if self.stack.len() > 1 {
            self.load_home();
        }
    }

    /// Re-fetch what this screen is showing. It goes out through the same call that
    /// opened the screen, so a refreshed screen is built exactly like a fresh one.
    fn refresh(&mut self) {
        let Some(screen) = self.stack.last() else {
            return;
        };
        // A refresh is the server saying something changed. A description fetched before
        // that is preferred over the listing when the panel draws, so keeping it would
        // hide the very correction being fetched - a film watched to the end would go on
        // showing the progress it had when it was first looked at.
        self.details.clear();
        let title = screen.title.clone();
        match screen.source.clone() {
            Source::Home => self.load_home(),
            Source::Servers => self.open_servers(),
            // Built from what is in force right now, which is the only thing about it
            // that can have changed.
            Source::Quality => self.open_quality(),
            Source::Section(section) => self.open_library(title, section),
            source @ (Source::Children(_)
            | Source::Search(_)
            | Source::Listing(_)
            | Source::Playlist(_)
            | Source::Refined(_)
            | Source::Sorts(_)
            | Source::Filters(_)
            | Source::Letters(_)
            | Source::Values { .. }
            | Source::Sessions) => self.open(title, source),
        }
    }

    /// A screen reporting the source already on top is a refresh of it, so it takes that
    /// screen's place and its cursor. Anything else is somewhere new to be.
    fn place(&mut self, screen: Screen) {
        match self.stack.last_mut() {
            Some(top) if top.source == screen.source => {
                let position = top.state.selected();
                *top = screen;
                if let Some(position) = position {
                    top.select_near(position);
                }
            }
            _ => self.stack.push(screen),
        }
    }

    fn open_library(&mut self, title: String, section: String) {
        self.status = None;
        self.spawn(move |server| async move {
            let page = Page {
                start: 0,
                size: PAGE_SIZE,
            };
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

    fn open(&mut self, title: String, source: Source) {
        self.status = None;
        self.spawn(move |server| async move { fetch(&server, title, source).await });
    }

    fn spawn<F, Fut>(&mut self, build: F)
    where
        F: FnOnce(Server) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<Load>> + Send,
    {
        self.pending += 1;
        let server = self.server.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let msg = match build(server).await {
                Ok(load) => Msg::Loaded(Box::new(load)),
                Err(e) => Msg::Failed(format!("{e:#}")),
            };
            let _ = tx.send(msg).await;
        });
    }

    fn apply(&mut self, load: Load) {
        match load {
            Load::ContinueWatching(page) => {
                self.home.continue_watching = group("Continue Watching", None, page.items);
                self.rebuild_home();
            }
            Load::Promoted(shelves) => {
                self.home.shelves = self.shelves_of(shelves);
                self.rebuild_home();
            }
            Load::Libraries(sections) => {
                self.home.libraries = if sections.is_empty() {
                    Vec::new()
                } else {
                    let mut rows = vec![Row::Header {
                        title: "Libraries".into(),
                        key: None,
                    }];
                    rows.extend(sections.into_iter().map(|section| Row::Section {
                        key: section.id,
                        title: section.title,
                        kind: section.kind,
                    }));
                    rows
                };
                self.rebuild_home();
            }
            Load::Screen {
                title,
                source,
                page,
            } => {
                let total = page.total();
                let rows = page.items.into_iter().map(Row::Item).collect();
                self.place(Screen::new(title, source, rows, total));
            }
            Load::Results {
                title,
                source,
                shelves,
            } => {
                // A search arrives whole, like a menu, so what is on screen is all there
                // is to count and nothing here ever pages.
                let rows = search_rows(shelves);
                let total = rows.len() as i64;
                self.place(Screen::new(title, source, rows, total));
            }
            Load::Menu {
                title,
                source,
                menu,
            } => {
                // A menu arrives whole, so what is on screen is all there is: the count is
                // the list's own length rather than anything the server said about it, and
                // nothing here ever pages.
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
                    Menu::Sorts(sorts) => sort_rows(sorts, &refine),
                    Menu::Facets(facets) => filter_rows(facets, &refine),
                    Menu::Letters(letters) => letter_rows(letters, &refine),
                    Menu::Values(choices) => match &source {
                        Source::Values { param, .. } => value_rows(choices, &refine, param),
                        _ => Vec::new(),
                    },
                };
                let total = rows.len() as i64;
                self.place(Screen::new(title, source, rows, total));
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
                    // Only a shelf the server says it has more of is worth opening.
                    let key = shelf.more.then_some(shelf.key).flatten();
                    push_group(&mut rows, &shelf_title, key, shelf.items);
                }

                let total = page.total();
                let paged = page.items.len();
                push_group(&mut rows, &format!("All {title}"), None, page.items);

                let mut screen = Screen::new(title, Source::Section(section), rows, total);
                screen.paged = paged;
                self.place(screen);
            }
            Load::Chosen { page, chosen } => self.play_chosen(page, &chosen),
            Load::StartAt { page, offset_ms } => {
                let Some(item) = page.items.first() else {
                    self.status = Some("that item is not on this server".into());
                    return;
                };
                match playback::Request::starting_at(&self.server, item, offset_ms) {
                    Err(reason) => self.status = Some(reason),
                    Ok(request) => self.launch(request),
                }
            }
            Load::Servers(rows) => {
                let total = rows.len() as i64;
                self.place(Screen::new("Servers".into(), Source::Servers, rows, total));
            }
            Load::Switched {
                server,
                id,
                name,
                cast,
            } => {
                self.server = *server;
                self.server_name = Some(name.clone());
                // The feed only ever speaks for the server it was opened against. For a
                // Jellyfin server it is also how controllers find us.
                if self.events.is_some() {
                    self.watch_server();
                }
                match (&self.server, cast) {
                    (_, Some(cast)) => self.hold(cast),
                    (Server::Plex(_), None) => {
                        if let Some(cast) = &self.cast {
                            cast.retarget(cast::plex::Target::new(&id, self.server.base()));
                        }
                    }
                    (Server::Jellyfin(_), None) => self.leave_plex_casting(),
                }
                // Rating keys only mean anything on the server they came from.
                self.posters.clear();
                self.details.clear();
                self.stack.clear();
                self.home = HomeRows::default();
                self.status = Some(format!("on {name}"));
                self.load_home();
            }
            Load::Page { screen: id, page } => {
                // Navigating away, refreshing or switching servers all leave a page in
                // flight that would append rows from an offset this screen never had.
                let mut filtering = false;
                if let Some(screen) = self.stack.last_mut().filter(|screen| screen.id == id) {
                    let arrived = page.items.len();
                    screen.paged += arrived;
                    screen.rows.extend(page.items.into_iter().map(Row::Item));
                    screen.loading_more = false;
                    screen.refresh_view();
                    // A page that brings nothing back ends the chain whatever the total
                    // claims, or a stale one would have us asking the same offset for ever.
                    filtering = arrived > 0 && screen.filter.is_some();
                }
                // Pages arrive one at a time, so while a filter is up the page that just
                // landed is what asks for the next, until the section is all here.
                if filtering {
                    self.maybe_load_more();
                }
            }
        }
    }
}

/// One page of whatever a source lists. A library and a shelf opened out are both
/// windows onto a longer list, and differ only in the address of that list.
async fn page_of(server: &Server, source: &Source, page: Page) -> Result<PageItems> {
    match source {
        Source::Section(id) => server.section_items(id, page).await,
        Source::Listing(key) => server.listing(key, Some(page)).await,
        Source::Playlist(id) => server.playlist(id, Some(page)).await,
        Source::Refined(refine) => server.refined(refine, Some(page)).await,
        other => bail!("{other:?} is not a list that can be paged through"),
    }
}

/// Whatever one screen is made of, fetched. A menu comes back typed rather than as a
/// response to be picked over, so which of the two a source produces is settled here and
/// nowhere else.
async fn fetch(server: &Server, title: String, source: Source) -> Result<Load> {
    // The menus are short lists the server hands over whole.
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
        Source::Section(_) | Source::Listing(_) | Source::Playlist(_) | Source::Refined(_) => {
            page_of(
                server,
                &source,
                Page {
                    start: 0,
                    size: PAGE_SIZE,
                },
            )
            .await
        }
        Source::Children(rating_key) => server.children(rating_key).await,
        Source::Sessions => server.sessions().await,
        Source::Home => bail!("home is not fetched through this path"),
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

fn push_group(rows: &mut Vec<Row>, title: &str, key: Option<Listing>, items: Vec<Item>) {
    rows.extend(group(title, key, items));
}

/// A heading plus its items, or nothing at all: an empty group must not leave a heading
/// stranded on screen.
fn group(title: &str, key: Option<Listing>, items: Vec<Item>) -> Vec<Row> {
    if items.is_empty() {
        return Vec::new();
    }
    let mut rows = vec![Row::Header {
        title: title.into(),
        key,
    }];
    rows.extend(items.into_iter().map(Row::Item));
    rows
}

fn search_rows(shelves: Vec<Shelf>) -> Vec<Row> {
    let mut rows = Vec::new();
    for shelf in shelves {
        let title = shelf.title.unwrap_or_else(|| "Results".into());
        push_group(&mut rows, &title, None, shelf.items);
    }
    rows
}

/// The message loop both front ends run: handle whatever arrives until the channel
/// closes, a signal lands, or the app asks to quit. `before_each` is the front end's
/// chance to put something on screen, and does nothing when there is no screen.
///
/// `terminate` is passed in rather than registered here because a service manager that
/// gives up on a slow start must not find the default disposition still in place; the
/// headless front end installs it before it does any real work.
pub async fn pump(
    app: &mut App,
    rx: &mut mpsc::Receiver<Msg>,
    terminate: &mut Signal,
    mut before_each: impl FnMut(&mut App) -> Result<()>,
) -> Result<()> {
    loop {
        before_each(app)?;
        tokio::select! {
            msg = rx.recv() => match msg {
                Some(msg) => app.handle(msg),
                None => return Ok(()),
            },
            // Raw mode turns Ctrl-C into a key event, so this is for the signal
            // arriving some other way. Either path must still report progress.
            _ = tokio::signal::ctrl_c() => return Ok(()),
            _ = terminate.recv() => return Ok(()),
        }
        if app.quit {
            return Ok(());
        }
    }
}

mod home;
mod keys;
mod mouse;
pub use mouse::Hits;
mod playing;
mod remote;
/// Reach a server from the Tab list, choosing it in `cfg` for the caller to write down.
/// `casting` is how to be cast to, if at all; `targeting` says a Plex cast target is
/// already running, and only wants pointing at the new server once this lands.
async fn reach(
    cfg: &mut Config,
    kind: Backend,
    id: &str,
    casting: Option<cast::plex::Setup>,
    targeting: bool,
    tx: mpsc::Sender<Msg>,
) -> Result<(Server, Option<cast::plex::Cast>)> {
    match kind {
        Backend::Plex => {
            cfg.choose_plex(id);
            let http = Http::new(&cfg.client_id)?;
            let (server, token) = plex::discover::discover(&http, &cfg.plex).await?;
            cfg.plex.cache_connection(&server.base, &token);
            let Some(setup) = casting.filter(|_| !targeting) else {
                return Ok((server.into(), None));
            };
            let target = cast::plex::Target::new(id, &server.base);
            match cast::plex::start(setup, target, http, tx).await {
                Ok((cast, address)) => {
                    tracing::info!("listening for cast commands on {address}");
                    Ok((server.into(), Some(cast)))
                }
                // As at startup: a failure costs casting, never the switch.
                Err(e) => {
                    tracing::warn!("casting is unavailable: {e:#}");
                    Ok((server.into(), None))
                }
            }
        }
        Backend::Jellyfin => {
            let known = (cfg.jellyfin.iter())
                .find(|known| known.id == id)
                .cloned()
                .context("that Jellyfin server is no longer signed in to")?;
            let mut server = crate::connect::jellyfin(cfg, &known).await?;
            if let Some(setup) = &casting {
                server = server.castable(&setup.player.name);
            }
            cfg.choose_jellyfin(known);
            Ok((Server::Jellyfin(server), None))
        }
    }
}

/// Everything Tab can switch to: the Plex account's servers, then each Jellyfin server
/// signed in to, with the one in use marked. `plex` is plex.tv's answer, if there is an
/// account to ask about. Its not answering costs only its own rows - unless they would
/// have been all there was.
fn servers(cfg: &Config, plex: Option<Result<Vec<plex::client::Resource>>>) -> Result<Vec<Row>> {
    let jellyfin_in_use = cfg.chosen_jellyfin().map(|known| known.id.as_str());
    let mut rows = Vec::new();
    match plex {
        Some(Ok(resources)) => rows.extend(
            resources
                .into_iter()
                .filter(|resource| resource.provides.contains("server"))
                .map(|resource| Row::Server {
                    kind: Backend::Plex,
                    current: jellyfin_in_use.is_none()
                        && cfg.plex.server_id.as_deref()
                            == Some(resource.client_identifier.as_str()),
                    id: resource.client_identifier,
                    name: resource.name,
                }),
        ),
        Some(Err(e)) if cfg.jellyfin.is_empty() => return Err(e),
        Some(Err(e)) => tracing::warn!("plex.tv did not say which servers there are: {e:#}"),
        None => {}
    }
    rows.extend(cfg.jellyfin.iter().map(|known| Row::Server {
        kind: Backend::Jellyfin,
        current: jellyfin_in_use == Some(known.id.as_str()),
        id: known.id.clone(),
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
    use super::fixtures::*;
    use super::*;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn search_results_are_grouped_by_hub_and_empty_hubs_vanish() {
        let rows = search_rows(shelves(
            r#"{"MediaContainer":{"Hub":[
                {"title":"Movies","Metadata":[]},
                {"title":"Shows","Metadata":[{"type":"show","title":"The Bear"}]},
                {"Metadata":[{"type":"movie","title":"Bear Island","year":1979}]}
            ]}}"#,
        ));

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

    /// Building a queue is a round trip, so it lands after playback was announced and
    /// has already moved on. Applying it must add the queue and nothing else - re-sending
    /// the whole of what is playing would walk the position back to the start.
    #[tokio::test]
    async fn the_queue_catches_up_without_rewinding_what_is_playing() {
        let (mut app, _rx) = test_app();
        app.cast = Some(castable());
        app.handle(started("Kassa"));
        app.handle(Msg::Playback(Playback::Progress {
            position_ms: 61_000,
            duration_ms: 9_660_000,
            paused: false,
        }));

        app.handle(Msg::Playback(Playback::Queued(Some(Slot {
            queue_id: 1684,
            version: 1,
            item_id: 22_277,
        }))));

        let playing = app.playing.as_ref().expect("still playing");
        assert_eq!(playing.position_ms, 61_000);
        assert_eq!(playing.queued.map(|queued| queued.item_id), Some(22_277));

        let video = line(&app.cast.as_ref().unwrap().timeline(None), "video");
        assert!(video.contains("playQueueID=\"1684\""), "{video}");
        assert!(video.contains("time=\"61000\""), "{video}");
    }

    /// It is a heading with a key like any other, so it opens onto a screen of its own -
    /// which is what makes it safe to rebuild as often as the server reports a change.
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
        // The cursor starts on content, and the only landable row above it is the way in.
        press(&mut app, KeyCode::Char('k'));
        press(&mut app, KeyCode::Enter);

        settle(&mut app, &mut rx, "the sessions screen", |app| {
            matches!(app.screen().map(|s| &s.source), Some(Source::Sessions))
        })
        .await;

        assert_eq!(labels(&app), ["Big Thief - Change"]);
    }

    /// A session reports itself every few seconds. Acting on that is right where sessions
    /// are what is on screen - it is a live list, and the cursor survives the rebuild.
    #[tokio::test]
    async fn a_session_reporting_itself_refreshes_the_sessions_screen() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.handle(Msg::Loaded(Box::new(sessions_load())));
        app.pending = 0;

        app.handle(Msg::Sessions);

        assert_eq!(app.pending, 1, "the list was asked for again");
    }

    /// Anywhere else the same notification would rebuild the screen under the viewer every
    /// few seconds for the length of a film.
    #[tokio::test]
    async fn a_session_reporting_itself_leaves_every_other_screen_alone() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.handle(Msg::Loaded(Box::new(library_load())));
        app.pending = 0;

        app.handle(Msg::Sessions);

        assert_eq!(app.pending, 0, "the library was left as it was");
    }

    /// Whatever comes back for a session is unusable by construction: `described` will
    /// discard it in favour of the session itself, because only the session knows who is
    /// watching and where they have got to. So asking is waste whatever the answer.
    ///
    /// A session usually arrives fully described and so would not be asked about anyway.
    /// This one is missing its streams, which is the shape that would otherwise ask.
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

        // Claiming succeeds only for a key nothing has asked about yet.
        assert!(
            app.details.claim("9499"),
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

        app.handle(Msg::Refresh);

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

        app.handle(Msg::Refresh);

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

        app.handle(Msg::Refresh);

        assert_eq!(app.pending, 3, "home is both the screen and the backdrop");
    }

    #[tokio::test]
    async fn refreshing_home_after_playback_leaves_the_viewer_where_they_were() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        press(&mut app, KeyCode::Enter);
        app.handle(Msg::Loaded(Box::new(library_load())));
        let browsing = app.screen().expect("a library screen").title.clone();

        app.handle(Msg::Playback(Playback::Ended {
            id: "55".into(),
            position_ms: 300,
            duration_ms: 1000,
            epoch: 0,
        }));
        // The refetch that Ended kicked off comes back.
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
            page: page(
                r#"{"MediaContainer":{"size":2,"totalSize":3,"Metadata":[
                    {"type":"movie","title":"Solaris","year":1972,"ratingKey":"4"},
                    {"type":"movie","title":"Stalker","year":1979,"ratingKey":"5"}
                ]}}"#,
            ),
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

        // The total still says three, so on that alone we would ask for this offset again.
        let id = app.screen().unwrap().id;
        app.handle(Msg::Loaded(Box::new(Load::Page {
            screen: id,
            page: page(r#"{"MediaContainer":{"size":0,"totalSize":3}}"#),
        })));

        assert_eq!(
            app.pending, 0,
            "an empty page means there is nothing more to have"
        );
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
        app.handle(Msg::Failed("boom".into()));

        assert_eq!(app.pending, 0);
        assert_eq!(app.status.as_deref(), Some("boom"));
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

        // Sitting on the last loaded row should have asked for more.
        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.pending, 1);
        assert!(app.screen().unwrap().loading_more);

        app.handle(Msg::Loaded(Box::new(Load::Page {
            screen: app.screen().unwrap().id,
            page: page(
                r#"{"MediaContainer":{"Metadata":[
                    {"type":"movie","title":"Second","year":2001}
                ]}}"#,
            ),
        })));

        assert_eq!(labels(&app), ["First (2000)", "Second (2001)"]);
        assert!(!app.screen().unwrap().loading_more);

        // Everything is loaded now, so further movement must not refetch.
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

        // Five rows are on screen but only one belongs to the paginated tail, so the
        // next page starts at 1. Counting rows instead would skip past the real items.
        assert_eq!(app.screen().unwrap().paged, 1);

        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.pending, 1, "the tail is short of the total, so fetch");

        app.handle(Msg::Loaded(Box::new(Load::Page {
            screen: app.screen().unwrap().id,
            page: page(
                r#"{"MediaContainer":{"Metadata":[
                    {"type":"movie","title":"Solaris","year":1972,"ratingKey":"4"},
                    {"type":"movie","title":"Stalker","year":1979,"ratingKey":"5"}
                ]}}"#,
            ),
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
    async fn a_page_that_outlives_the_screen_that_asked_for_it_is_dropped() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));
        press(&mut app, KeyCode::Char('G'));
        let stale = app.screen().expect("a screen is open").id;
        assert_eq!(app.pending, 1, "the tail is short of the total, so fetch");

        // The refresh lands first. The page still in flight was asked for at an offset
        // the replacement screen never had.
        press(&mut app, KeyCode::Char('r'));
        app.handle(Msg::Loaded(Box::new(library_load())));
        let rows = labels(&app);
        let paged = app.screen().expect("a screen is open").paged;

        app.handle(Msg::Loaded(Box::new(Load::Page {
            screen: stale,
            page: page(
                r#"{"MediaContainer":{"Metadata":[
                    {"type":"movie","title":"Solaris","year":1972,"ratingKey":"4"}
                ]}}"#,
            ),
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

        assert_eq!(labels(&app), vec!["<poemu>", "<spare>", "<pharos>"]);
        assert_eq!(in_use(&servers_of(&app)), vec!["server-1"]);
    }

    /// Which rows of the list are marked as the server in use, by id.
    fn in_use(rows: &[Row]) -> Vec<&str> {
        rows.iter()
            .filter_map(|row| match row {
                Row::Server {
                    id, current: true, ..
                } => Some(id.as_str()),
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
        let cfg = signed_in(serde_json::json!({ "kind": "jellyfin", "id": "jf-1" }));
        let rows = servers(&cfg, Some(Ok(plex_resources()))).unwrap();

        use Backend::{Jellyfin, Plex};
        assert_eq!(kinds(&rows), vec![Plex, Plex, Jellyfin]);
        assert_eq!(
            in_use(&rows),
            vec!["jf-1"],
            "a Plex server is not in use while Jellyfin is"
        );
    }

    #[test]
    fn plex_tv_not_answering_costs_only_the_plex_servers() {
        let cfg = signed_in(serde_json::json!({ "kind": "jellyfin", "id": "jf-1" }));
        let rows = servers(&cfg, Some(Err(anyhow::anyhow!("plex.tv is down")))).unwrap();
        assert_eq!(kinds(&rows), vec![Backend::Jellyfin]);

        let mut plex_only = cfg;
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
        let mut cfg = signed_in(serde_json::json!(null));
        cfg.jellyfin.clear();
        let Err(error) = servers(&cfg, None) else {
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
        assert!(app.posters.claim("20472"), "first ask goes through");
        assert_eq!(app.stack.len(), 2);

        app.handle(switched_to("spare", "server-2", "http://spare:32400"));

        assert_eq!(app.server.base(), "http://spare:32400");
        assert!(app.stack.is_empty(), "screens belonged to the old server");
        assert_eq!(app.status.as_deref(), Some("on spare"));
        assert!(
            app.posters.claim("20472"),
            "the same rating key means something else now, so it must be asked about again"
        );
    }

    /// The header names the server in use. A switch brings the name along; the one asked
    /// for at the start belongs to the server it was asked of, and a switch made while
    /// waiting for it has already said what the new one is called.
    #[tokio::test]
    async fn the_server_named_is_the_one_in_use() {
        let (mut app, _rx) = test_app();
        assert_eq!(
            (app.backend(), app.server_name.as_deref()),
            (Backend::Plex, None)
        );
        let keiko = || Msg::Named {
            base: "http://server:32400".into(),
            name: "keiko".into(),
        };

        app.handle(keiko());
        assert_eq!(app.server_name.as_deref(), Some("keiko"));

        app.handle(switched_to_jellyfin("pharos", "jf-1", "http://pharos:8096"));
        assert_eq!(
            (app.backend(), app.server_name.as_deref()),
            (Backend::Jellyfin, Some("pharos"))
        );

        app.handle(keiko());
        assert_eq!(
            app.server_name.as_deref(),
            Some("pharos"),
            "a late answer from the server switched away from"
        );
    }

    #[tokio::test]
    async fn switching_between_plex_servers_sends_controllers_to_the_new_one() {
        let (mut app, _rx) = test_app();
        app.cast = Some(castable());

        app.handle(switched_to("spare", "server-2", "http://spare:32400"));
        app.handle(started("Andor"));

        let video = line(&app.cast.as_ref().unwrap().timeline(None), "video");
        assert!(video.contains("machineIdentifier=\"server-2\""), "{video}");
    }

    /// Where Plex casting is, as launched: listening on loopback, on any free port.
    fn loopback() -> cast::plex::Setup {
        cast::plex::Setup {
            player: cast::plex::Player::new("player-1", "workshop", 0),
            bind: std::net::Ipv4Addr::LOCALHOST.into(),
            interface: std::net::Ipv4Addr::UNSPECIFIED,
        }
    }

    /// Launched on Jellyfin there is no Plex cast target. Switching to Plex brings one,
    /// and switching away again takes it down, so Plex's cast menus only ever offer us
    /// while Plex is where the media comes from.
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
        app.handle(started("Andor"));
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

    /// A Jellyfin server offers us to its controllers only if told to, and a switch has
    /// to tell the new one just as launching told the first.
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
        let mut cfg = signed_in(serde_json::json!({ "kind": "plex" }));
        cfg.jellyfin[0].base = mock.uri();
        let (tx, _rx) = mpsc::channel(4);

        let (server, cast) = reach(
            &mut cfg,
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
            cfg.chosen_jellyfin().map(|known| known.name.as_str()),
            Some("pharos")
        );

        let (server, _) = reach(&mut cfg, Backend::Jellyfin, "jf-1", None, false, tx)
            .await
            .expect("reached");
        assert!(!server.relays_casting(), "casting turned off stays off");
    }

    /// The way in to playlists, end to end: the entry that is always on home, the list of
    /// playlists behind it, and what is on one of them. A playlist does not answer to the
    /// children route everything else uses, so opening one has to ask for its items.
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
        // The route the rest of the library opens by answers nothing for a playlist, so
        // taking it would leave an empty screen rather than an error.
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

    /// Which listings carry the streams is the server's business and is not consistent,
    /// so what the panel can say must not depend on which shelf a row was reached from.
    /// The rest of the item is fetched for whatever is being looked at.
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
            .get("21192")
            .and_then(|held| held.item.video_stream())
            .and_then(|stream| stream.range.clone());
        assert_eq!(
            range.as_deref(),
            Some("DoVi/HDR10+"),
            "what the listing left out is what the fetch is for"
        );
    }

    /// Music is described by its streams as much as film is, and no music listing carries
    /// them either, so a track is asked about on the same terms.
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
            .get("8432")
            .and_then(|held| held.item.audio_stream())
            .and_then(|stream| stream.bit_depth);
        assert_eq!(
            depth,
            Some(24),
            "what the listing left out is the recording"
        );
    }

    /// An album has no file, so nothing about streams applies - but no listing says how
    /// many tracks are on one either, so it is still worth asking. Shows and seasons do
    /// carry that count, and an artist has nothing to count at all.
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
        // Children leave the streams out unless asked, and without them there is nothing
        // to say about the tracks - so the request that is made has to be the asking one.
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
            app.details.get("229").and_then(|held| held.item.leaves),
            Some(11),
            "what the listing left out is the count of what is inside"
        );
        assert_eq!(
            app.details
                .get("229")
                .map(|held| held.contents.len())
                .unwrap_or_default(),
            2,
            "an album is not a file, so it is described by the files it is made of"
        );
        assert_eq!(
            app.details
                .get("229")
                .and_then(|held| held.contents.first())
                .and_then(|track| track.audio_stream())
                .and_then(|stream| stream.sample_rate),
            Some(44_100),
            "and the tracks have to arrive with their streams to be any use"
        );
    }

    /// A listing that already carried the streams has nothing left to ask about, an item
    /// whose count the listing gave has nothing left either, and an item with no file
    /// behind it has nothing to ask about at all.
    #[tokio::test]
    async fn an_item_already_described_in_full_is_left_alone() {
        let mock = MockServer::start().await;
        // Any request at all is the failure this is looking for.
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
                    {"type":"episode","title":"Cautionary Tale","ratingKey":"31000",
                     "Media":[{"width":3840,"height":1920,"videoCodec":"hevc",
                               "container":"mkv","Part":[{"size":6553600000,"Stream":[
                                   {"streamType":1,"codec":"hevc","DOVIPresent":true,
                                    "HDR10PlusPresent":true,"colorTrc":"smpte2084"}
                               ]}]}]}
                ]}}"#,
            ),
        })));

        assert!(
            app.details.claim("31000"),
            "the item was never asked about, so the question is still open"
        );

        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: "TV Shows".into(),
            source: Source::Section("2".into()),
            page: page(
                r#"{"MediaContainer":{"size":1,"totalSize":1,"Metadata":[
                    {"type":"show","title":"Slow Horses","ratingKey":"40000",
                     "leafCount":36,"viewedLeafCount":30}
                ]}}"#,
            ),
        })));
        assert!(
            app.details.claim("40000"),
            "a listing that counted the episodes left nothing to ask"
        );

        // A track has no video stream by its nature, so having none cannot be what makes
        // a file look unfinished - what matters is whether any stream arrived at all.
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
            app.details.claim("230"),
            "a track whose streams the listing carried has nothing left to ask"
        );
    }

    /// A refresh is the server saying that something has changed, which is exactly when a
    /// description fetched before it stops being trustworthy. It would otherwise be
    /// preferred over the very listing that just corrected it - so a film watched to the
    /// end would keep drawing the progress it had when it was first looked at.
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
        // What the refresh itself goes out and asks for, so the screen comes back rather
        // than failing and leaving the test reading a different message.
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
        assert!(app.details.get("77").is_some(), "it arrived");

        press(&mut app, KeyCode::Char('r'));
        assert!(
            app.details.get("77").is_none(),
            "what was fetched before the refresh cannot speak for what is after it"
        );

        // Dropped is only half of it: the row under the cursor has to be asked about
        // again, or the panel would simply say less than it did a moment ago. The
        // refreshed screen arrives down the same channel, so take whatever comes.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.details.get("77").is_none() {
            let msg = tokio::time::timeout_at(deadline, rx.recv())
                .await
                .expect("the film is described again")
                .expect("the channel stays open");
            app.handle(msg);
        }
    }

    /// An artist counts nothing, so there is nothing for a list of its contents to say -
    /// and asking for one anyway would be a request per artist walked past.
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
                .get("300")
                .is_some_and(|held| held.contents.is_empty()),
            "nothing was asked for and nothing came back"
        );
    }
}
