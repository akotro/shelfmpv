use anyhow::{bail, Result};
use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use tokio::signal::unix::Signal;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::cast;
use crate::config::Config;
use crate::connect;
use crate::details::{Detail, Details};
use crate::event::{Epoch, Letter, Load, Msg, Narrowing, Playback, Refine, Sorting, Source};
use crate::playback::{self, Kind};
use crate::plex::events;
use crate::plex::models::{MediaContainer, Metadata};
use crate::plex::timeline::{self, Queued};
use crate::plex::{Http, Page, Server, PLAYLISTS, SESSIONS};
use crate::quality::{Quality, LADDER};
use crate::screen::{Pick, Prompt, PromptKind, Row, Screen};
use crate::ui::poster::{self, Posters};

const PAGE_SIZE: i64 = 50;
/// How close to the end of the loaded rows the cursor gets before the next page is
/// requested.
const PREFETCH_MARGIN: usize = 10;
/// How many items to ask for on each of home's shelves. The server decides what the
/// shelves are; this only says how much of each one is worth putting on screen.
const SHELF_LIMIT: i64 = 12;
/// What the server calls the Continue Watching shelf, which is the one shelf whose
/// contents do not come with it.
const CONTINUE_WATCHING: &str = "home.continue";

/// What the status bar shows while mpv runs.
pub struct Playing {
    pub title: String,
    pub rating_key: String,
    pub key: String,
    pub kind: Kind,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub paused: bool,
    /// Where this sits in the server's play queue, for controllers that show one.
    pub queued: Option<Queued>,
}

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
    pub playing: Option<Playing>,
    pub pending: usize,
    pub tick: usize,
    pub quit: bool,
    /// Replaced with `Posters::detect()` once the terminal has been asked what it can
    /// draw. Disabled until then, so nothing fetches artwork it cannot show.
    pub posters: Posters,
    /// The whole of items whose listing described only part of them, so the detail panel
    /// says the same things wherever a row was reached from.
    pub details: Details,
    /// Set when plexmpv is castable. Everything that happens to playback is mirrored
    /// here so remote controllers see it.
    pub cast: Option<std::sync::Arc<cast::Shared>>,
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

/// Home's rows, kept apart so that whichever fetch lands first can be shown without
/// the others, and so a later arrival does not discard what is already on screen.
#[derive(Default)]
struct HomeRows {
    /// Continue Watching arrives on a call of its own. The server names the shelf in its
    /// promoted list but sends it empty, and there is nothing behind its key either, so
    /// the contents come from `/hubs/continueWatching` instead.
    continue_watching: Vec<Row>,
    /// The server's shelves, in the server's order.
    shelves: Vec<Shelf>,
    libraries: Vec<Row>,
}

/// One shelf of home, as the server ordered it.
enum Shelf {
    /// Where Continue Watching goes. Held as a gap rather than as rows so the shelf keeps
    /// the server's place in the order while its contents are still on their way.
    ContinueWatching,
    Rows(Vec<Row>),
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
            playing: None,
            pending: 0,
            tick: 0,
            quit: false,
            posters: Posters::disabled(),
            details: Details::default(),
            home: HomeRows::default(),
            cast: None,
            hidden_shelves: Vec::new(),
            how: playback::How::default(),
            epoch: 0,
            events: None,
        }
    }

    /// Take the server's change feed, so what someone does elsewhere reaches the screen
    /// without anyone pressing anything. Nothing pushes until this is called.
    pub fn watch_server(&mut self) {
        let listening = tokio::spawn(events::listen(self.server.clone(), self.tx.clone()));
        if let Some(previous) = self.events.replace(listening.abort_handle()) {
            previous.abort();
        }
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
    }

    pub fn screen(&self) -> Option<&Screen> {
        self.stack.last()
    }

    pub fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Tick => self.tick = self.tick.wrapping_add(1),
            Msg::Refresh => self.catch_up(),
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
            None => item.leaf_count.is_none(),
        };
        if !missing {
            return;
        }
        let Some(key) = item.rating_key.clone() else {
            return;
        };
        if !self.details.claim(&key) {
            return;
        }

        let (server, tx) = (self.server.clone(), self.tx.clone());
        tokio::spawn(async move {
            let item = match server.metadata(&key).await {
                Ok(container) => container.metadata.into_iter().next(),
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
            let contents = match item.best_media().is_none() && item.leaf_count.is_some() {
                true => match server.children_described(&key).await {
                    Ok(container) => container.metadata,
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
        let (Some(key), Some(art)) = (item.rating_key.clone(), item.artwork().map(str::to_owned))
        else {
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

    fn on_playback(&mut self, playback: Playback) {
        match playback {
            Playback::Started {
                title,
                rating_key,
                key,
                kind,
                duration_ms,
                queued,
            } => {
                self.status = None;
                if let Some(cast) = self.cast.as_ref() {
                    cast.started(cast::Snapshot {
                        kind,
                        rating_key: rating_key.clone(),
                        key: key.clone(),
                        time_ms: 0,
                        duration_ms,
                        paused: false,
                        queued,
                    });
                }
                self.playing = Some(Playing {
                    title,
                    rating_key,
                    key,
                    kind,
                    position_ms: 0,
                    duration_ms,
                    paused: false,
                    queued,
                });
            }
            Playback::Queued(queued) => {
                if let Some(playing) = self.playing.as_mut() {
                    playing.queued = queued;
                }
                if let Some(cast) = self.cast.as_ref() {
                    cast.queued(queued);
                }
            }
            Playback::Progress {
                position_ms,
                duration_ms,
                paused,
            } => {
                if let Some(playing) = self.playing.as_mut() {
                    playing.position_ms = position_ms;
                    playing.duration_ms = duration_ms;
                    playing.paused = paused;
                }
                if let Some(cast) = self.cast.as_ref() {
                    cast.progress(position_ms, duration_ms, paused);
                }
            }
            Playback::Advanced {
                rating_key,
                position_ms,
                duration_ms,
            } => self.mark_progress(&rating_key, position_ms, duration_ms),
            Playback::Ended {
                rating_key,
                position_ms,
                duration_ms,
                epoch,
            } => {
                // Where it reached is worth folding in whichever playback this was; what
                // is playing *now* is only this one's to clear.
                self.mark_progress(&rating_key, position_ms, duration_ms);
                if self.is_current(epoch) {
                    self.player = None;
                    self.clear_playing();
                }
                self.catch_up();
            }
            Playback::Failed { error, epoch } => {
                self.status = Some(error);
                if self.is_current(epoch) {
                    self.player = None;
                    self.clear_playing();
                }
            }
        }
    }

    /// Fold the watched position back into the loaded rows, so markers update without
    /// refetching every screen.
    fn mark_progress(&mut self, rating_key: &str, position_ms: i64, duration_ms: i64) {
        let finished = duration_ms > 0 && position_ms * 100 >= duration_ms * 90;
        self.update_item(rating_key, |item| {
            if finished {
                item.view_offset = None;
                item.view_count = Some(item.view_count.unwrap_or(0) + 1);
            } else {
                item.view_offset = Some(position_ms);
            }
        });
    }

    fn toggle_watched(&mut self) {
        let Some(Row::Item(item)) = self.stack.last().and_then(Screen::selected) else {
            return;
        };
        let Some(rating_key) = item.rating_key.clone() else {
            self.status = Some("item has no ratingKey".into());
            return;
        };
        let watched = !item.is_watched();
        let title = item.display_title();

        self.update_item(&rating_key, |item| {
            item.view_offset = None;
            item.view_count = Some(watched as i64);
            item.viewed_leaf_count = item.leaf_count.map(|total| if watched { total } else { 0 });
        });

        let server = self.server.clone();
        let tx = self.tx.clone();
        // Marking something watched has no playback behind it. It borrows the playback
        // failure only to put a message on screen, so it names the playback in force when
        // it was asked for rather than claiming to be a later one's.
        let epoch = self.epoch;
        self.writes.spawn(async move {
            // Refresh only once the server has it, or the refetch would hand back the
            // very rows we just corrected.
            let msg = match timeline::scrobble(&server, &rating_key, watched).await {
                Ok(()) => Msg::Refresh,
                Err(e) => Msg::Playback(Playback::Failed {
                    error: format!("{title}: {e:#}"),
                    epoch,
                }),
            };
            let _ = tx.send(msg).await;
        });
    }

    /// Apply an edit to every loaded copy of an item; the same item can be on several
    /// screens at once (home, a library, search results).
    fn update_item(&mut self, rating_key: &str, edit: impl Fn(&mut Metadata)) {
        for screen in &mut self.stack {
            for row in &mut screen.rows {
                if let Row::Item(item) = row {
                    if item.rating_key.as_deref() == Some(rating_key) {
                        edit(item);
                    }
                }
            }
        }
    }

    fn on_key(&mut self, key: KeyEvent) {
        if self.prompt.is_some() {
            self.on_prompt_key(key);
            return;
        }

        // Any key dismisses help, so it never traps someone who opened it by accident.
        if self.help {
            self.help = false;
            return;
        }

        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => self.quit = true,
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Tab => self.open_servers(),
            KeyCode::Char('j') | KeyCode::Down => self.move_by(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_by(-1),
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => self.move_by(10),
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_by(-10)
            }
            KeyCode::Char('g') | KeyCode::Home => {
                if let Some(screen) = self.stack.last_mut() {
                    screen.select_first();
                }
            }
            KeyCode::Char('G') | KeyCode::End => {
                if let Some(screen) = self.stack.last_mut() {
                    screen.select_last();
                }
                self.maybe_load_more();
            }
            KeyCode::Enter | KeyCode::Char('l') | KeyCode::Right => self.activate(),
            KeyCode::Char('w') => self.toggle_watched(),
            KeyCode::Char('r') => self.refresh(),
            KeyCode::Esc | KeyCode::Char('h') | KeyCode::Left | KeyCode::Backspace => self.back(),
            KeyCode::Char('/') => self.open_prompt(PromptKind::Filter),
            KeyCode::Char('f') => self.open_prompt(PromptKind::Search),
            KeyCode::Char('s') => self.open_sorts(),
            KeyCode::Char('F') => self.open_filters(),
            KeyCode::Char('i') => self.open_letters(),
            KeyCode::Char('Q') => self.open_quality(),
            KeyCode::Char('?') => self.help = true,
            _ => {}
        }
    }

    fn open_prompt(&mut self, kind: PromptKind) {
        self.prompt = Some(Prompt {
            kind,
            text: String::new(),
        });
        self.status = None;
    }

    fn on_prompt_key(&mut self, key: KeyEvent) {
        let Some(prompt) = self.prompt.as_mut() else {
            return;
        };
        let kind = prompt.kind;
        match key.code {
            KeyCode::Esc => {
                self.prompt = None;
                if kind == PromptKind::Filter {
                    self.filter_screen(None);
                }
            }
            KeyCode::Backspace => {
                prompt.text.pop();
                let text = prompt.text.clone();
                if kind == PromptKind::Filter {
                    self.filter_screen(Some(text));
                }
            }
            KeyCode::Char(c) => {
                prompt.text.push(c);
                let text = prompt.text.clone();
                if kind == PromptKind::Filter {
                    self.filter_screen(Some(text));
                }
            }
            KeyCode::Enter => {
                let text = prompt.text.trim().to_string();
                self.prompt = None;
                // A filter is applied as it is typed, so Enter only closes the prompt
                // and hands the keyboard back to the list.
                if kind == PromptKind::Search && !text.is_empty() {
                    self.open(format!("Search: {text}"), Source::Search(text));
                }
            }
            _ => {}
        }
    }

    fn filter_screen(&mut self, filter: Option<String>) {
        if let Some(screen) = self.stack.last_mut() {
            screen.set_filter(filter);
        }
        // Typing a filter is also the signal to go and fetch what it cannot yet see.
        self.maybe_load_more();
    }

    fn move_by(&mut self, delta: isize) {
        if let Some(screen) = self.stack.last_mut() {
            screen.move_by(delta);
        }
        self.maybe_load_more();
    }

    fn back(&mut self) {
        // A filter is a view of this screen, not a screen of its own, so the first
        // escape lifts it and only the second leaves.
        if let Some(screen) = self.stack.last_mut() {
            if screen.filter.is_some() {
                screen.set_filter(None);
                return;
            }
        }
        if self.stack.len() > 1 {
            self.stack.pop();
            self.status = None;
        }
    }

    fn activate(&mut self) {
        let Some(screen) = self.stack.last() else {
            return;
        };
        match screen.selected() {
            Some(Row::Header {
                title,
                key: Some(key),
            }) => {
                let (title, key) = (title.clone(), key.clone());
                // Every other heading's key is a hub to be paged through. This one names a
                // list the server hands over whole and reports changes to, so it is worth
                // telling apart here rather than everywhere downstream.
                let source = if key == SESSIONS {
                    Source::Sessions
                } else {
                    Source::Hub(key)
                };
                self.open(title, source);
            }
            Some(Row::Section { key, title, .. }) => {
                let (key, title) = (key.clone(), title.clone());
                self.open_library(title, key);
            }
            Some(Row::Server { id, name, current }) => {
                if *current {
                    self.back();
                    return;
                }
                let (id, name) = (id.clone(), name.clone());
                self.switch_to(id, name);
            }
            Some(Row::Choice {
                pick: Pick::Quality(quality),
                ..
            }) => {
                let quality = *quality;
                self.choose_quality(quality);
            }
            Some(Row::Choice { pick, title, .. }) => {
                let (pick, title) = (pick.clone(), title.clone());
                self.pick(pick, title);
            }
            Some(Row::Item(item)) => {
                let Some(rating_key) = item.rating_key.clone() else {
                    self.status = Some("item has no ratingKey".into());
                    return;
                };
                let title = item.display_title();
                match item.kind.as_deref() {
                    Some("show" | "season" | "artist" | "album") => {
                        self.open(title, Source::Children(rating_key))
                    }
                    Some("playlist") => self.open(title, Source::Playlist(rating_key)),
                    _ => self.play(),
                }
            }
            _ => {}
        }
    }

    /// The server list. Switching tears down everything tied to the current server, so
    /// it is refused outright while something is playing rather than half-done.
    /// The ladder, with the file itself at the top and whatever is in force marked.
    ///
    /// Built here rather than fetched: the choices are ours, not the server's, so this is
    /// the one menu that needs nothing from anybody.
    fn open_quality(&mut self) {
        let current = self.how.quality;
        let rows: Vec<Row> = std::iter::once(Quality::Original)
            .chain(LADDER.iter().copied().map(Quality::Capped))
            .map(|quality| Row::Choice {
                title: quality.describe(),
                current: quality == current,
                pick: Pick::Quality(quality),
            })
            .collect();
        let total = rows.len() as i64;
        self.place(Screen::new("Quality".into(), Source::Quality, rows, total));
    }

    /// Ask for this much of a file from here on, and start what is playing again at the
    /// point it had reached.
    ///
    /// A conversion is settled when it is asked for - the server is already running an
    /// encoder at the old ceiling - so the only way to change one is to ask for another
    /// and throw the first away. Seeking within the new stream is what puts the viewer
    /// back where they were, which is why this costs a reload rather than a re-fetch.
    fn choose_quality(&mut self, quality: Quality) {
        self.how.quality = quality;
        self.back();

        let Some(playing) = self.playing.as_ref() else {
            self.status = Some(format!("quality: {}", quality.describe()));
            return;
        };
        let (key, offset_ms) = (playing.key.clone(), playing.position_ms);
        self.status = Some(format!("restarting at {}", quality.describe()));
        self.spawn(move |server| async move {
            Ok(Load::StartAt {
                container: server.container(&key, None).await?,
                offset_ms,
            })
        });
    }

    fn open_servers(&mut self) {
        if let Some(reason) = self.busy_playing() {
            self.status = Some(reason);
            return;
        }
        self.spawn(|_| async move {
            let cfg = Config::load()?;
            let http = Http::new(&cfg.client_id)?;
            let resources = http.resources(cfg.token()?).await?;
            Ok(Load::Servers {
                resources,
                current: cfg.server_id,
            })
        });
    }

    /// `player` covers mpv being up before it has reported anything; `playing` covers a
    /// cast session this run did not launch. Either one means a switch would strand it.
    fn busy_playing(&self) -> Option<String> {
        (self.player.is_some() || self.playing.is_some())
            .then(|| "stop playback before switching servers".into())
    }

    /// Reach the chosen server and write it down, so the next run starts there too. The
    /// switch itself only happens once this lands, so a failure leaves the run untouched.
    fn switch_to(&mut self, id: String, name: String) {
        if let Some(reason) = self.busy_playing() {
            self.status = Some(reason);
            return;
        }
        self.status = Some(format!("switching to {name}..."));
        self.spawn(move |_| async move {
            let mut cfg = Config::load()?;
            cfg.select_server(&id);
            let http = Http::new(&cfg.client_id)?;
            let (server, token) = connect::discover(&http, &cfg).await?;
            cfg.cache_connection(&server.base, &token);
            cfg.save()?;
            Ok(Load::Switched {
                server: Box::new(server),
                id,
                name,
            })
        });
    }

    fn play(&mut self) {
        let Some(screen) = self.stack.last() else {
            return;
        };
        let Some(Row::Item(item)) = screen.selected() else {
            return;
        };
        // Which list the item was chosen from decides what follows it, so a track picked
        // out of a mix queues the mix rather than its album.
        let request = match &screen.source {
            Source::Playlist(id) => {
                playback::Request::from_playlist(&self.server, item, self.how.quality, id.clone())
            }
            _ => playback::Request::new(&self.server, item, self.how.quality),
        };
        match request {
            Err(reason) => self.status = Some(reason),
            Ok(request) => self.launch(request),
        }
    }

    fn launch(&mut self, request: playback::Request) {
        self.status = Some(format!("starting {}", request.entry.title));
        self.stop_player();
        // A new playback, and so a new epoch: whatever the last one still has to say is
        // about a playback that is over.
        self.epoch += 1;
        self.player = Some(playback::play(
            self.server.clone(),
            self.how.clone(),
            request,
            self.tx.clone(),
            self.epoch,
        ));
    }

    /// Do as another device asks. Commands take the same route a keypress does, so the
    /// task that owns the mpv socket remains its only writer.
    fn on_cast(&mut self, remote: cast::Remote) {
        match remote {
            cast::Remote::Play { key, offset_ms } => {
                self.spawn(move |server| async move {
                    Ok(Load::StartAt {
                        container: server.container(&key, None).await?,
                        offset_ms,
                    })
                });
            }
            cast::Remote::Stop => self.stop_player(),
            cast::Remote::Player(command) => {
                // mpv is never asked what its volume is, so the timeline only knows
                // what we set it to and has to be told here.
                if let (playback::Command::Volume(percent), Some(cast)) =
                    (&command, self.cast.as_ref())
                {
                    cast.volume(*percent);
                }
                if let Some(player) = self.player.as_ref() {
                    player.command(command);
                }
            }
            cast::Remote::Navigate(nav) => self.navigate(nav),
        }
    }

    fn navigate(&mut self, nav: cast::Nav) {
        let code = match nav {
            cast::Nav::Up => KeyCode::Up,
            cast::Nav::Down => KeyCode::Down,
            cast::Nav::Left => KeyCode::Left,
            cast::Nav::Right => KeyCode::Right,
            cast::Nav::Select => KeyCode::Enter,
            cast::Nav::Back => KeyCode::Esc,
            // Home is the bottom of the stack, so going there is unwinding rather than
            // a keypress; `KeyCode::Home` means "top of the list" to the keyboard.
            cast::Nav::Home => {
                self.stack.truncate(1);
                return;
            }
        };
        self.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    /// Tear down any running mpv without blocking the draw loop. The task still posts
    /// its `stopped` ping on the way out.
    /// Whether something is the current playback's news, or a replaced one's.
    ///
    /// Replacing a playback does not stop the task behind the old one; it finishes in its
    /// own time and reports as it goes. Taken at face value its ending would clear the
    /// playback that replaced it - and clearing `player` drops the new `Handle`, whose
    /// dropped stop-signal is exactly what tells that session to shut mpv down. So the
    /// symptom of getting this wrong is that starting something while something else is
    /// playing kills the new one a moment after it starts.
    fn is_current(&self, epoch: Epoch) -> bool {
        epoch == self.epoch
    }

    fn stop_player(&mut self) {
        if let Some(player) = self.player.take() {
            self.writes.spawn(player.shutdown());
        }
        self.clear_playing();
    }

    fn clear_playing(&mut self) {
        self.playing = None;
        if let Some(cast) = self.cast.as_ref() {
            cast.stopped();
        }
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
            Source::Section(_) | Source::Hub(_) | Source::Refined(_)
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
                container: page_of(&server, &source, page).await?,
            })
        });
    }

    pub fn load_home(&mut self) {
        self.spawn(|server| async move {
            Ok(Load::ContinueWatching(server.continue_watching().await?))
        });
        self.spawn(|server| async move { Ok(Load::Promoted(server.promoted(SHELF_LIMIT).await?)) });
        self.spawn(|server| async move { Ok(Load::Libraries(server.sections().await?)) });
    }

    /// Turn the server's promoted list into home's shelves, keeping the order it gave.
    ///
    /// A shelf the viewer has hidden is dropped, and so is one that arrived with nothing
    /// on it, which would otherwise be a heading with a gap underneath. Continue Watching
    /// survives being empty because empty is how the server always sends it.
    fn shelves_of(&self, container: MediaContainer) -> Vec<Shelf> {
        container
            .hub
            .into_iter()
            .filter(|hub| !self.hidden_shelves.iter().any(|name| hub.is_called(name)))
            .filter_map(|hub| {
                if hub.is_called(CONTINUE_WATCHING) {
                    return Some(Shelf::ContinueWatching);
                }
                let title = hub.title.clone()?;
                // `key` is the query the shelf's items were taken from, so a heading opens
                // the whole of what it is a window onto without us knowing how.
                let rows = group(&title, hub.key.clone(), hub.metadata);
                (!rows.is_empty()).then_some(Shelf::Rows(rows))
            })
            .collect()
    }

    /// Compose whichever parts of home have arrived. Home is the bottom of the
    /// stack and this also runs as a refresh, so replace only that: rebuilding the whole
    /// stack would throw the viewer out of the season they were browsing.
    fn rebuild_home(&mut self) {
        // First, and always, whether or not anything is playing. A row that came and went
        // with the server's sessions would shift the whole of home downwards the moment
        // anybody anywhere pressed play; a fixed one never moves, which is also what makes
        // it safe to rebuild the list behind it as often as the server reports it.
        let mut rows: Vec<Row> = vec![Row::Header {
            title: "Now Playing".into(),
            key: Some(SESSIONS.into()),
        }];
        if self.home.shelves.is_empty() {
            // No shelf list yet, or a server that would not give one. Whatever else has
            // arrived is still worth showing rather than leaving home blank.
            rows.extend(self.home.continue_watching.iter().cloned());
        } else {
            for shelf in &self.home.shelves {
                match shelf {
                    Shelf::ContinueWatching => {
                        rows.extend(self.home.continue_watching.iter().cloned());
                    }
                    Shelf::Rows(shelf) => rows.extend(shelf.iter().cloned()),
                }
            }
        }
        rows.extend(self.home.libraries.iter().cloned());
        // The server's own Recent Playlists shelf is a window onto six of them, and can be
        // hidden or missing entirely. This is the way in that does not depend on it.
        rows.push(Row::Header {
            title: "Playlists".into(),
            key: Some(PLAYLISTS.into()),
        });

        let mut home = Screen::new("plexmpv".into(), Source::Home, rows, 0);
        if let Some(position) = self.stack.first().and_then(|old| old.state.selected()) {
            home.select_near(position);
        }
        match self.stack.first_mut() {
            Some(bottom) => *bottom = home,
            None => self.stack.push(home),
        }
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
            | Source::Hub(_)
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
            let (hubs, container) = tokio::try_join!(
                server.section_hubs(&section),
                server.section_items(&section, page),
            )?;
            Ok(Load::Library {
                title,
                section,
                hubs,
                container,
            })
        });
    }

    /// The refinement the screen on top is working on, if it is a section's list or one of
    /// the menus over it. A plain library screen has refined nothing yet, so it stands for
    /// the section untouched.
    fn refine(&self) -> Option<Refine> {
        let screen = self.stack.last()?;
        match &screen.source {
            Source::Section(section) => Some(Refine::new(section.clone(), screen.title.clone())),
            Source::Refined(refine)
            | Source::Sorts(refine)
            | Source::Filters(refine)
            | Source::Letters(refine)
            | Source::Values { refine, .. } => Some(refine.clone()),
            _ => None,
        }
    }

    /// A section's orderings. Nothing else has any to offer, so elsewhere the key does
    /// nothing rather than reporting a failure.
    fn open_sorts(&mut self) {
        let Some(refine) = self.refine() else { return };
        self.open(format!("Sort {}", refine.library), Source::Sorts(refine));
    }

    fn open_filters(&mut self) {
        let Some(refine) = self.refine() else { return };
        self.open(
            format!("Filter {}", refine.library),
            Source::Filters(refine),
        );
    }

    fn open_letters(&mut self) {
        let Some(refine) = self.refine() else { return };
        self.open(
            format!("{} by letter", refine.library),
            Source::Letters(refine),
        );
    }

    /// Act on a line picked from one of the menus. Each kind of choice replaces its own
    /// kind and leaves the other alone, so the filter can be changed without losing the
    /// sort.
    fn pick(&mut self, pick: Pick, title: String) {
        let Some(mut refine) = self.refine() else {
            return;
        };
        match pick {
            // Routed before this, by `activate`. A quality is not a refinement of a
            // library and there may not be a library at all.
            Pick::Quality(_) => (),
            Pick::Sort(key) => {
                refine.sort = Some(Sorting { key, label: title });
                self.show(refine);
            }
            Pick::Value { param, value } => {
                refine.filter = Some(Narrowing {
                    param,
                    value,
                    label: title,
                });
                self.show(refine);
            }
            // Not a choice in itself, only the way to the values it stands in front of.
            Pick::Facet { param, key } => {
                self.open(title, Source::Values { refine, param, key });
            }
            Pick::Letter(key) => {
                refine.letter = Some(Letter { key, label: title });
                self.show(refine);
            }
            Pick::ClearSort => {
                refine.sort = None;
                self.show(refine);
            }
            Pick::ClearFilter => {
                refine.filter = None;
                self.show(refine);
            }
            Pick::ClearLetter => {
                refine.letter = None;
                self.show(refine);
            }
        }
    }

    /// Show the list as the refinement now describes it.
    ///
    /// The menus are a detour rather than a place, and one refinement supersedes the last,
    /// so all of that comes off the stack first: escaping from the result lands back on
    /// the library it was a view of, however many menus it took to get here.
    fn show(&mut self, refine: Refine) {
        while self.stack.len() > 1
            && self
                .stack
                .last()
                .is_some_and(|screen| screen.source.is_refinement())
        {
            self.stack.pop();
        }
        // A refinement that narrows nothing and reorders nothing is just the library.
        if refine.sort.is_none() && refine.filter.is_none() && refine.letter.is_none() {
            self.status = None;
            return;
        }
        self.open(refine.title(), Source::Refined(refine));
    }

    fn open(&mut self, title: String, source: Source) {
        self.status = None;
        self.spawn(move |server| async move {
            let container = fetch(&server, &source).await?;
            Ok(Load::Screen {
                title,
                source,
                container,
            })
        });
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
            Load::ContinueWatching(container) => {
                self.home.continue_watching = group("Continue Watching", None, container.metadata);
                self.rebuild_home();
            }
            Load::Promoted(container) => {
                self.home.shelves = self.shelves_of(container);
                self.rebuild_home();
            }
            Load::Libraries(container) => {
                self.home.libraries = if container.directory.is_empty() {
                    Vec::new()
                } else {
                    let mut rows = vec![Row::Header {
                        title: "Libraries".into(),
                        key: None,
                    }];
                    rows.extend(container.directory.into_iter().filter_map(|dir| {
                        Some(Row::Section {
                            key: dir.key?,
                            title: dir.title.unwrap_or_else(|| "Untitled".into()),
                            kind: dir.kind.unwrap_or_default(),
                        })
                    }));
                    rows
                };
                self.rebuild_home();
            }
            Load::Screen {
                title,
                source,
                container,
            } => {
                let total = container.total();
                let rows = match &source {
                    Source::Search(_) => search_rows(container),
                    Source::Sorts(refine) => sort_rows(container, refine),
                    Source::Filters(refine) => filter_rows(container, refine),
                    Source::Letters(refine) => letter_rows(container, refine),
                    Source::Values { refine, param, .. } => value_rows(container, refine, param),
                    _ => container.metadata.into_iter().map(Row::Item).collect(),
                };
                self.place(Screen::new(title, source, rows, total));
            }
            Load::Library {
                title,
                section,
                hubs,
                container,
            } => {
                let mut rows = Vec::new();
                for hub in hubs.hub {
                    let Some(hub_title) = hub.title else { continue };
                    // Only a shelf the server says it has more of is worth opening.
                    let key = hub.more.unwrap_or(false).then_some(hub.key).flatten();
                    push_group(&mut rows, &hub_title, key, hub.metadata);
                }

                let total = container.total();
                let paged = container.metadata.len();
                push_group(&mut rows, &format!("All {title}"), None, container.metadata);

                let mut screen = Screen::new(title, Source::Section(section), rows, total);
                screen.paged = paged;
                self.place(screen);
            }
            Load::StartAt {
                container,
                offset_ms,
            } => {
                let Some(item) = container.metadata.first() else {
                    self.status = Some("that item is not on this server".into());
                    return;
                };
                match playback::Request::starting_at(
                    &self.server,
                    item,
                    self.how.quality,
                    offset_ms,
                ) {
                    Err(reason) => self.status = Some(reason),
                    Ok(request) => self.launch(request),
                }
            }
            Load::Servers { resources, current } => {
                let rows = resources
                    .into_iter()
                    .filter(|resource| resource.provides.contains("server"))
                    .map(|resource| Row::Server {
                        current: current.as_deref() == Some(resource.client_identifier.as_str()),
                        id: resource.client_identifier,
                        name: resource.name,
                    })
                    .collect::<Vec<_>>();
                let total = rows.len() as i64;
                self.place(Screen::new("Servers".into(), Source::Servers, rows, total));
            }
            Load::Switched { server, id, name } => {
                self.server = *server;
                // The feed only ever speaks for the server it was opened against.
                if self.events.is_some() {
                    self.watch_server();
                }
                if let Some(cast) = &self.cast {
                    cast.retarget(cast::Target::new(&id, &self.server.base));
                }
                // Rating keys only mean anything on the server they came from.
                self.posters.clear();
                self.details.clear();
                self.stack.clear();
                self.home = HomeRows::default();
                self.status = Some(format!("on {name}"));
                self.load_home();
            }
            Load::Page {
                screen: id,
                container,
            } => {
                // Navigating away, refreshing or switching servers all leave a page in
                // flight that would append rows from an offset this screen never had.
                let mut filtering = false;
                if let Some(screen) = self.stack.last_mut().filter(|screen| screen.id == id) {
                    let arrived = container.metadata.len();
                    screen.paged += arrived;
                    screen
                        .rows
                        .extend(container.metadata.into_iter().map(Row::Item));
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
async fn page_of(server: &Server, source: &Source, page: Page) -> Result<MediaContainer> {
    match source {
        Source::Section(id) => server.section_items(id, page).await,
        Source::Hub(key) => server.container(key, Some(page)).await,
        Source::Playlist(id) => server.playlist(id, Some(page)).await,
        Source::Refined(refine) => server.container(&refine.path(), Some(page)).await,
        other => bail!("{other:?} is not a list that can be paged through"),
    }
}

/// Everything mpv and the timeline endpoint need for one item, or why it cannot be
/// played. Kept separate from spawning so the decision is testable on its own.
async fn fetch(server: &Server, source: &Source) -> Result<MediaContainer> {
    match source {
        Source::Section(_) | Source::Hub(_) | Source::Playlist(_) | Source::Refined(_) => {
            page_of(
                server,
                source,
                Page {
                    start: 0,
                    size: PAGE_SIZE,
                },
            )
            .await
        }
        Source::Children(rating_key) => server.children(rating_key).await,
        Source::Search(query) => server.search(query).await,
        // The menus are short lists the server hands over whole.
        Source::Sorts(refine) => server.sorts(&refine.section).await,
        Source::Filters(refine) => server.filters(&refine.section).await,
        Source::Letters(refine) => server.letters(&refine.section).await,
        Source::Values { key, .. } => server.container(key, None).await,
        Source::Sessions => server.sessions().await,
        Source::Home => bail!("home is not fetched through this path"),
        Source::Servers => bail!("the server list does not come from a server"),
        Source::Quality => bail!("the quality ladder does not come from a server"),
    }
}

/// The sort menu. Each ordering names the direction it is normally wanted in, so "Date
/// Added" means newest first while "Title" means A to Z, and that is what picking it does.
fn sort_rows(container: MediaContainer, refine: &Refine) -> Vec<Row> {
    let mut rows = vec![Row::Choice {
        pick: Pick::ClearSort,
        title: "Server's own order".into(),
        current: refine.sort.is_none(),
    }];
    rows.extend(container.directory.into_iter().filter_map(|dir| {
        let title = dir.title?;
        let key = match dir.default_direction.as_deref() {
            Some("desc") => dir.desc_key.or(dir.key)?,
            _ => dir.key?,
        };
        let current = refine.sort.as_ref().is_some_and(|sort| sort.key == key);
        Some(Row::Choice {
            pick: Pick::Sort(key),
            title,
            current,
        })
    }));
    rows
}

/// The filter menu. A yes-or-no facet is the whole of its own choice, so picking it
/// narrows straight away; the rest stand in front of a list of values.
fn filter_rows(container: MediaContainer, refine: &Refine) -> Vec<Row> {
    let mut rows = vec![Row::Choice {
        pick: Pick::ClearFilter,
        title: "Everything".into(),
        current: refine.filter.is_none(),
    }];
    rows.extend(container.directory.into_iter().filter_map(|dir| {
        let title = dir.title?;
        let param = dir.filter?;
        let current = refine
            .filter
            .as_ref()
            .is_some_and(|filter| filter.param == param);
        let pick = if dir.filter_type.as_deref() == Some("boolean") {
            Pick::Value {
                param,
                value: "1".into(),
            }
        } else {
            Pick::Facet {
                param,
                key: dir.key?,
            }
        };
        Some(Row::Choice {
            pick,
            title,
            current,
        })
    }));
    rows
}

/// The letter index. The server's key is already escaped for a path segment, so it is
/// carried as given rather than rebuilt from the label.
fn letter_rows(container: MediaContainer, refine: &Refine) -> Vec<Row> {
    let mut rows = vec![Row::Choice {
        pick: Pick::ClearLetter,
        title: "From the top".into(),
        current: refine.letter.is_none(),
    }];
    rows.extend(container.directory.into_iter().filter_map(|dir| {
        let title = dir.title?;
        let key = dir.key?;
        let current = refine
            .letter
            .as_ref()
            .is_some_and(|letter| letter.key == key);
        Some(Row::Choice {
            pick: Pick::Letter(key),
            title,
            current,
        })
    }));
    rows
}

/// One facet's values. Long enough to be worth `/` over, which works on them for free.
fn value_rows(container: MediaContainer, refine: &Refine, param: &str) -> Vec<Row> {
    container
        .directory
        .into_iter()
        .filter_map(|dir| {
            let title = dir.title?;
            let value = dir.key?;
            let current = refine
                .filter
                .as_ref()
                .is_some_and(|filter| filter.param == param && filter.value == value);
            Some(Row::Choice {
                pick: Pick::Value {
                    param: param.to_string(),
                    value,
                },
                title,
                current,
            })
        })
        .collect()
}

fn push_group(rows: &mut Vec<Row>, title: &str, key: Option<String>, items: Vec<Metadata>) {
    rows.extend(group(title, key, items));
}

/// A heading plus its items, or nothing at all: an empty group must not leave a heading
/// stranded on screen.
fn group(title: &str, key: Option<String>, items: Vec<Metadata>) -> Vec<Row> {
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

fn search_rows(container: MediaContainer) -> Vec<Row> {
    let mut rows = Vec::new();
    for hub in container.hub {
        let title = hub.title.unwrap_or_else(|| "Results".into());
        push_group(&mut rows, &title, None, hub.metadata);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plex::models::Envelope;
    use crate::plex::Http;
    use ratatui::crossterm::event::{Event, KeyEvent};
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn container(json: &str) -> MediaContainer {
        serde_json::from_str::<Envelope>(json)
            .expect("fixture should parse")
            .media_container
    }

    fn test_app() -> (App, mpsc::Receiver<Msg>) {
        let (tx, rx) = mpsc::channel(16);
        let server = Server::new(
            Http::new("test-client").expect("client builds"),
            "http://server:32400".into(),
            "token".into(),
            Some("test-machine".into()),
        );
        (App::new(server, tx), rx)
    }

    fn press(app: &mut App, code: KeyCode) {
        app.handle(Msg::Input(Event::Key(KeyEvent::new(
            code,
            KeyModifiers::NONE,
        ))));
    }

    fn fill_home(app: &mut App) {
        for load in home_loads() {
            app.handle(Msg::Loaded(Box::new(load)));
        }
    }

    /// Home's parts arrive separately now, so a test that wants a full home screen has to
    /// hand over all of them. Nothing is playing, which is home's ordinary state.
    fn home_loads() -> [Load; 3] {
        [
            Load::ContinueWatching(container(
                r#"{"MediaContainer":{"Metadata":[
                    {"type":"movie","title":"Half Watched","year":2001,"ratingKey":"55",
                     "duration":1000,"viewOffset":500}
                ]}}"#,
            )),
            Load::Promoted(container(r#"{"MediaContainer":{}}"#)),
            Load::Libraries(container(
                r#"{"MediaContainer":{"Directory":[
                    {"key":"1","title":"Movies","type":"movie"},
                    {"key":"2","title":"TV Shows","type":"show"}
                ]}}"#,
            )),
        ]
    }

    /// The sessions screen holding one session, shaped the way `/status/sessions` really
    /// reports one - streams and all. A session is described as fully as a library row is,
    /// which is why nothing about its shape is what keeps it from being looked up again.
    fn sessions_load() -> Load {
        Load::Screen {
            title: "Now Playing".into(),
            source: Source::Sessions,
            container: container(
                r#"{"MediaContainer":{"size":1,"Metadata":[
                    {"type":"track","title":"Change","ratingKey":"9499",
                     "grandparentTitle":"Big Thief","duration":295454,"viewOffset":179434,
                     "User":{"id":"1","title":"kotro"},
                     "Player":{"title":"keiko","product":"plexmpv","state":"playing"},
                     "Media":[{"audioCodec":"flac","container":"flac","Part":[
                         {"container":"flac","size":9200000,"Stream":[
                             {"streamType":2,"codec":"flac","audioChannelLayout":"stereo"}
                         ]}
                     ]}]}
                ]}}"#,
            ),
        }
    }

    fn started(title: &str) -> Msg {
        Msg::Playback(Playback::Started {
            title: title.into(),
            rating_key: "1".into(),
            key: "/library/metadata/1".into(),
            kind: Kind::Video,
            duration_ms: 0,
            queued: None,
        })
    }

    fn labels(app: &App) -> Vec<String> {
        app.screen()
            .expect("a screen is loaded")
            .visible()
            .map(|row| match row {
                Row::Header { title, .. } => format!("# {title}"),
                Row::Section { title, .. } => format!("[{title}]"),
                Row::Item(item) => item.display_title(),
                Row::Server { name, .. } => format!("<{name}>"),
                Row::Choice { title, current, .. } => {
                    format!("{}{title}", if *current { "* " } else { "" })
                }
            })
            .collect()
    }

    #[tokio::test]
    async fn home_leads_with_continue_watching_and_skips_empty_groups() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        assert_eq!(
            labels(&app),
            [
                "# Now Playing",
                "# Continue Watching",
                "Half Watched (2001)",
                "# Libraries",
                "[Movies]",
                "[TV Shows]",
                "# Playlists",
            ]
        );
    }

    #[tokio::test]
    async fn the_cursor_starts_on_the_first_real_row_not_a_header() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        assert_eq!(app.screen().unwrap().state.selected(), Some(2));
    }

    #[tokio::test]
    async fn moving_down_steps_over_headers() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.screen().unwrap().state.selected(), Some(4));
    }

    #[tokio::test]
    async fn the_cursor_stops_at_the_ends_instead_of_wrapping() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        // Row 0 is the way in to what is playing, which can be landed on, so moving up
        // from the first item stops there - and then stops again rather than wrapping.
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.screen().unwrap().state.selected(), Some(0));
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(
            app.screen().unwrap().state.selected(),
            Some(0),
            "stopped, not wrapped"
        );

        press(&mut app, KeyCode::Char('G'));
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.screen().unwrap().state.selected(), Some(6));
    }

    #[tokio::test]
    async fn first_and_last_jumps_land_on_real_rows() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.screen().unwrap().state.selected(), Some(6));

        press(&mut app, KeyCode::Char('g'));
        assert_eq!(app.screen().unwrap().state.selected(), Some(2));
    }

    #[test]
    fn search_results_are_grouped_by_hub_and_empty_hubs_vanish() {
        let rows = search_rows(container(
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
    async fn drilling_into_a_show_pushes_a_screen_and_going_back_pops_it() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: "The Bear".into(),
            source: Source::Children("10713".into()),
            container: container(
                r#"{"MediaContainer":{"size":2,"Metadata":[
                    {"type":"season","title":"Season 1","ratingKey":"1"},
                    {"type":"season","title":"Season 2","ratingKey":"2"}
                ]}}"#,
            ),
        })));

        assert_eq!(app.stack.len(), 2);
        assert_eq!(labels(&app), ["Season 1", "Season 2"]);

        press(&mut app, KeyCode::Esc);
        assert_eq!(app.stack.len(), 1);
        assert_eq!(app.screen().unwrap().title, "plexmpv");
    }

    #[tokio::test]
    async fn back_at_the_root_is_a_no_op() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        press(&mut app, KeyCode::Esc);
        assert_eq!(app.stack.len(), 1);
        assert!(!app.quit);
    }

    #[tokio::test]
    async fn opening_a_library_issues_a_request() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        press(&mut app, KeyCode::Char('G'));
        press(&mut app, KeyCode::Enter);

        assert_eq!(app.pending, 1);
    }

    fn castable() -> std::sync::Arc<cast::Shared> {
        cast::Shared::new(
            cast::Player::new("player-1", "workshop", 3005),
            cast::Target::new("server-1", "https://pms.example.com:32400"),
        )
    }

    /// The `Timeline` element for this media type, as raw text.
    fn line(document: &str, kind: &str) -> String {
        document
            .split("<Timeline ")
            .find(|part| part.starts_with(&format!("type=\"{kind}\"")))
            .unwrap_or_else(|| panic!("no {kind} timeline in {document}"))
            .to_string()
    }

    #[tokio::test]
    async fn a_remote_asking_for_an_item_sends_us_to_look_it_up() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Cast(cast::Remote::Play {
            key: "/library/metadata/901".into(),
            offset_ms: 61_000,
        }));
        assert_eq!(app.pending, 1);
    }

    #[tokio::test]
    async fn a_remote_asking_for_something_this_server_does_not_have_says_so() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(Load::StartAt {
            container: container(r#"{"MediaContainer":{}}"#),
            offset_ms: 0,
        })));

        assert!(app.player.is_none());
        assert_eq!(
            app.status.as_deref(),
            Some("that item is not on this server")
        );
    }

    #[tokio::test]
    async fn a_remote_asking_for_something_unplayable_reports_why() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(Load::StartAt {
            container: container(
                r#"{"MediaContainer":{"Metadata":[{"type":"show","title":"Andor","ratingKey":"1"}]}}"#,
            ),
            offset_ms: 0,
        })));

        assert!(app.player.is_none());
        assert!(app.status.is_some());
    }

    #[tokio::test]
    async fn a_remote_stopping_playback_clears_what_is_playing() {
        let (mut app, _rx) = test_app();
        app.cast = Some(castable());
        app.handle(started("Stalker"));
        assert!(app.playing.is_some());

        app.handle(Msg::Cast(cast::Remote::Stop));
        assert!(app.playing.is_none());
        assert!(
            line(&app.cast.as_ref().unwrap().timeline(None), "video").contains("state=\"stopped\"")
        );
    }

    #[tokio::test]
    async fn a_remotes_volume_shows_up_on_the_timeline_even_though_mpv_is_never_asked() {
        let (mut app, _rx) = test_app();
        app.cast = Some(castable());
        app.handle(started("Stalker"));

        app.handle(Msg::Cast(cast::Remote::Player(playback::Command::Volume(
            40,
        ))));
        assert!(line(&app.cast.as_ref().unwrap().timeline(None), "video").contains("volume=\"40\""));
    }

    #[tokio::test]
    async fn a_direction_from_a_remote_moves_the_list_like_a_keypress_would() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        let before = app.screen().unwrap().state.selected();

        app.handle(Msg::Cast(cast::Remote::Navigate(cast::Nav::Down)));
        assert_ne!(app.screen().unwrap().state.selected(), before);
    }

    #[tokio::test]
    async fn a_remote_can_go_back_out_of_a_screen() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.handle(Msg::Loaded(Box::new(library_load())));
        assert_eq!(app.stack.len(), 2);

        app.handle(Msg::Cast(cast::Remote::Navigate(cast::Nav::Back)));
        assert_eq!(app.stack.len(), 1);
    }

    /// Home is the bottom of the stack, so one press unwinds however deep we are.
    #[tokio::test]
    async fn a_remote_can_go_home_from_anywhere() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.handle(Msg::Loaded(Box::new(library_load())));
        app.handle(children_load());
        assert_eq!(app.stack.len(), 3);

        app.handle(Msg::Cast(cast::Remote::Navigate(cast::Nav::Home)));
        assert_eq!(app.stack.len(), 1);
    }

    #[tokio::test]
    async fn what_is_playing_locally_is_what_remotes_are_told() {
        let (mut app, _rx) = test_app();
        app.cast = Some(castable());
        app.handle(started("Stalker"));
        app.handle(Msg::Playback(Playback::Progress {
            position_ms: 61_000,
            duration_ms: 9_660_000,
            paused: true,
        }));

        let video = line(&app.cast.as_ref().unwrap().timeline(None), "video");
        assert!(video.contains("state=\"paused\""), "{video}");
        assert!(video.contains("time=\"61000\""), "{video}");
        assert!(video.contains("ratingKey=\"1\""), "{video}");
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

        app.handle(Msg::Playback(Playback::Queued(Some(Queued {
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

    #[tokio::test]
    async fn reaching_the_end_leaves_remotes_showing_nothing_playing() {
        let (mut app, _rx) = test_app();
        app.cast = Some(castable());
        app.handle(started("Stalker"));
        app.handle(Msg::Playback(Playback::Ended {
            rating_key: "1".into(),
            position_ms: 9_660_000,
            duration_ms: 9_660_000,
            epoch: 0,
        }));

        assert!(
            line(&app.cast.as_ref().unwrap().timeline(None), "video").contains("state=\"stopped\"")
        );
    }

    #[tokio::test]
    async fn playback_failing_leaves_remotes_showing_nothing_playing() {
        let (mut app, _rx) = test_app();
        app.cast = Some(castable());
        app.handle(started("Stalker"));
        app.handle(Msg::Playback(Playback::Failed {
            error: "no such file".into(),
            epoch: 0,
        }));

        assert!(
            line(&app.cast.as_ref().unwrap().timeline(None), "video").contains("state=\"stopped\"")
        );
    }

    /// Casting is optional, so every path that touches the timeline has to cope with
    /// there not being one.
    #[tokio::test]
    async fn playback_works_the_same_when_nothing_is_castable() {
        let (mut app, _rx) = test_app();
        assert!(app.cast.is_none());
        app.handle(started("Stalker"));
        app.handle(Msg::Playback(Playback::Progress {
            position_ms: 1_000,
            duration_ms: 9_660_000,
            paused: false,
        }));
        app.handle(Msg::Cast(cast::Remote::Player(playback::Command::Volume(
            40,
        ))));
        app.handle(Msg::Cast(cast::Remote::Stop));
        assert!(app.playing.is_none());
    }

    #[tokio::test]
    async fn an_item_with_no_file_explains_itself_rather_than_starting_mpv() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        press(&mut app, KeyCode::Enter);

        assert_eq!(app.pending, 0);
        assert!(app.playing.is_none());
        assert_eq!(
            app.status.as_deref(),
            Some("no playable file for Half Watched (2001)")
        );
    }

    #[tokio::test]
    async fn playback_progress_drives_the_status_bar() {
        let (mut app, _rx) = test_app();

        app.handle(started("Stalker (1979)"));
        assert!(app.playing.is_some());

        app.handle(Msg::Playback(Playback::Progress {
            position_ms: 61_000,
            duration_ms: 9_660_000,
            paused: true,
        }));

        let playing = app.playing.as_ref().expect("still playing");
        assert_eq!(playing.title, "Stalker (1979)");
        assert_eq!(playing.position_ms, 61_000);
        assert!(playing.paused);
    }

    #[tokio::test]
    async fn moving_to_the_next_episode_records_the_last_one_without_stopping_the_player() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.handle(started("Andor - S01E01"));

        app.handle(Msg::Playback(Playback::Advanced {
            rating_key: "55".into(),
            position_ms: 950,
            duration_ms: 1000,
        }));

        // Clearing `playing` here would drop the handle that keeps mpv alive, so
        // pressing `>` would kill the player instead of stepping an episode.
        assert!(
            app.playing.is_some(),
            "the player is still running, on the next episode"
        );

        let Some(Row::Item(item)) = app.screen().and_then(Screen::selected) else {
            panic!("the movie should still be selected");
        };
        assert!(
            item.is_watched(),
            "the episode we left still counts as seen"
        );
    }

    // Ending playback refetches the home screen, which needs a runtime to spawn on.
    #[tokio::test]
    async fn progress_updates_are_ignored_once_playback_has_ended() {
        let (mut app, _rx) = test_app();

        app.handle(Msg::Playback(Playback::Ended {
            rating_key: "55".into(),
            position_ms: 1,
            duration_ms: 2,
            epoch: 0,
        }));
        app.handle(Msg::Playback(Playback::Progress {
            position_ms: 61_000,
            duration_ms: 9_660_000,
            paused: false,
        }));

        assert!(app.playing.is_none());
    }

    // Ending playback refetches the home screen, which needs a runtime to spawn on.
    #[tokio::test]
    async fn finishing_an_item_marks_it_watched_in_the_loaded_rows() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        app.handle(Msg::Playback(Playback::Ended {
            rating_key: "55".into(),
            position_ms: 950,
            duration_ms: 1000,
            epoch: 0,
        }));

        let Some(Row::Item(item)) = app.screen().and_then(Screen::selected) else {
            panic!("the movie should still be selected");
        };
        assert!(item.is_watched());
        assert_eq!(
            item.view_offset, None,
            "a finished item has no resume point"
        );
    }

    #[tokio::test]
    async fn each_home_row_paints_without_waiting_for_the_others() {
        let (mut app, _rx) = test_app();
        let [continue_watching, _, _] = home_loads();

        app.handle(Msg::Loaded(Box::new(continue_watching)));

        assert_eq!(
            labels(&app),
            vec![
                "# Now Playing".to_string(),
                "# Continue Watching".to_string(),
                "Half Watched (2001)".to_string(),
                "# Playlists".to_string(),
            ],
            "the fast row is on screen before the slow one has landed"
        );
    }

    #[tokio::test]
    async fn home_rows_hold_their_order_whichever_arrives_first() {
        let (mut app, _rx) = test_app();
        let promoted = Load::Promoted(container(
            r#"{"MediaContainer":{"Hub":[
                {"title":"Continue Watching","hubIdentifier":"home.continue",
                 "context":"hub.home.continue","size":0},
                {"title":"Recently Added","hubIdentifier":"movie.recentlyadded.1",
                 "context":"hub.movie.recentlyadded",
                 "key":"/library/sections/1/all?sort=addedAt:desc",
                 "Metadata":[{"type":"movie","title":"Solaris","year":1972,"ratingKey":"9"}]}
            ]}}"#,
        ));
        let [continue_watching, _, libraries] = home_loads();

        app.handle(Msg::Loaded(Box::new(libraries)));
        app.handle(Msg::Loaded(Box::new(promoted)));
        app.handle(Msg::Loaded(Box::new(continue_watching)));

        assert_eq!(
            labels(&app),
            vec![
                "# Now Playing".to_string(),
                "# Continue Watching".to_string(),
                "Half Watched (2001)".to_string(),
                "# Recently Added".to_string(),
                "Solaris (1972)".to_string(),
                "# Libraries".to_string(),
                "[Movies]".to_string(),
                "[TV Shows]".to_string(),
                "# Playlists".to_string(),
            ],
            "arrival order must not decide the layout"
        );
    }

    #[tokio::test]
    async fn a_late_home_row_does_not_discard_the_ones_already_shown() {
        let (mut app, _rx) = test_app();
        let [continue_watching, _, libraries] = home_loads();
        app.handle(Msg::Loaded(Box::new(continue_watching)));

        app.handle(Msg::Loaded(Box::new(libraries)));

        let shown = labels(&app);
        assert!(
            shown.contains(&"Half Watched (2001)".to_string()),
            "continue watching survived: {shown:?}"
        );
        assert!(shown.contains(&"[Movies]".to_string()), "libraries arrived");
    }

    /// A promoted list shaped like the real one: Continue Watching named but sent empty,
    /// and two shelves that carry both their items and the query they came from.
    fn promoted_load() -> Load {
        Load::Promoted(container(
            r#"{"MediaContainer":{"Hub":[
                {"title":"Continue Watching","hubIdentifier":"home.continue",
                 "context":"hub.home.continue","size":0},
                {"title":"On Deck","hubIdentifier":"home.ondeck",
                 "context":"hub.home.ondeck","key":"/hubs/home/onDeck",
                 "Metadata":[{"type":"movie","title":"Stalker","year":1979,"ratingKey":"7"}]},
                {"title":"Recently Added","hubIdentifier":"movie.recentlyadded.1",
                 "context":"hub.movie.recentlyadded",
                 "key":"/library/sections/1/all?sort=addedAt:desc",
                 "Metadata":[{"type":"movie","title":"Solaris","year":1972,"ratingKey":"9"}]}
            ]}}"#,
        ))
    }

    /// What belongs on home is the server's to say, with one exception: a shelf the viewer
    /// has asked not to see stays off it however the server feels.
    #[tokio::test]
    async fn a_shelf_the_viewer_hid_is_left_off_home() {
        let (mut app, _rx) = test_app();
        // Named by its context rather than its identifier, which is the form that has no
        // library number in it.
        app.hidden_shelves = vec!["home.ondeck".into()];
        app.handle(Msg::Loaded(Box::new(promoted_load())));

        let labels = labels(&app);
        assert!(
            !labels.contains(&"# On Deck".to_string()),
            "the hidden shelf is gone: {labels:?}"
        );
        assert!(
            labels.contains(&"# Recently Added".to_string()),
            "and only that one: {labels:?}"
        );
    }

    /// Each shelf arrives with the query its items were taken from, so a heading opens the
    /// whole of it by following the server's own link rather than a path we assembled.
    #[tokio::test]
    async fn a_shelf_heading_carries_the_query_the_server_took_its_items_from() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(promoted_load())));

        let key = app
            .screen()
            .expect("home")
            .rows
            .iter()
            .find_map(|row| match row {
                Row::Header { title, key } if title == "Recently Added" => Some(key.clone()),
                _ => None,
            })
            .expect("the shelf has a heading");

        assert_eq!(
            key.as_deref(),
            Some("/library/sections/1/all?sort=addedAt:desc")
        );
    }

    /// Continue Watching is the one shelf the server names without filling, so it has to
    /// keep its place in the order while its contents are still on their way.
    #[tokio::test]
    async fn continue_watching_lands_in_the_slot_the_server_left_for_it() {
        let (mut app, _rx) = test_app();
        let [continue_watching, _, _] = home_loads();

        app.handle(Msg::Loaded(Box::new(promoted_load())));
        assert!(
            !labels(&app).contains(&"# Continue Watching".to_string()),
            "nothing to show for it yet"
        );

        app.handle(Msg::Loaded(Box::new(continue_watching)));

        assert_eq!(
            labels(&app),
            vec![
                "# Now Playing".to_string(),
                "# Continue Watching".to_string(),
                "Half Watched (2001)".to_string(),
                "# On Deck".to_string(),
                "Stalker (1979)".to_string(),
                "# Recently Added".to_string(),
                "Solaris (1972)".to_string(),
                "# Playlists".to_string(),
            ],
            "filled into the server's slot, not stuck on the front"
        );
    }

    /// The way in to what is playing is the first thing on home and is always there,
    /// whether or not anything is playing. A row that came and went with the server's
    /// sessions would shift the whole of home downwards the moment anybody pressed play.
    #[tokio::test]
    async fn the_way_in_to_what_is_playing_is_always_the_first_row_on_home() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        assert_eq!(labels(&app)[0], "# Now Playing");

        // And on a home screen with nothing else on it at all, in the same place.
        let (mut bare, _rx) = test_app();
        bare.handle(Msg::Loaded(Box::new(Load::Promoted(container(
            r#"{"MediaContainer":{}}"#,
        )))));
        assert_eq!(
            labels(&bare),
            ["# Now Playing", "# Playlists"],
            "the row does not depend on anything else having arrived"
        );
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
                     "Player":{"title":"keiko","product":"plexmpv","state":"playing"}}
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
            container: container(
                r#"{"MediaContainer":{"size":1,"Metadata":[
                    {"type":"track","title":"Change","ratingKey":"9499",
                     "grandparentTitle":"Big Thief","duration":295454,"viewOffset":179434,
                     "User":{"id":"1","title":"kotro"},
                     "Player":{"title":"keiko","product":"plexmpv","state":"playing"},
                     "Media":[{"audioCodec":"flac","Part":[{"size":9200000}]}]}
                ]}}"#,
            ),
        })));

        let selected = app
            .screen()
            .and_then(|s| s.selected())
            .expect("a selection");
        assert!(
            matches!(selected, Row::Item(item) if item.rating_key.as_deref() == Some("9499")),
            "the cursor is not on the session"
        );

        // Claiming succeeds only for a key nothing has asked about yet.
        assert!(
            app.details.claim("9499"),
            "the session row was looked up anyway"
        );
    }

    #[tokio::test]
    async fn an_empty_home_row_leaves_no_heading_behind() {
        let (mut app, _rx) = test_app();

        app.handle(Msg::Loaded(Box::new(Load::Promoted(container(
            r#"{"MediaContainer":{"Hub":[
                {"title":"Recently Added","hubIdentifier":"movie.recentlyadded.1",
                 "key":"/library/sections/1/all?sort=addedAt:desc","size":0}
            ]}}"#,
        )))));

        assert_eq!(
            labels(&app),
            ["# Now Playing", "# Playlists"],
            "the empty shelf left no heading, and both ways in are always there"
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
    async fn marking_an_item_watched_refetches_home_once_plex_has_it() {
        let (mut app, mut rx) = test_app();
        fill_home(&mut app);

        press(&mut app, KeyCode::Char('w'));
        // The scrobble cannot reach a real server, so it reports instead of refreshing.
        app.shutdown().await;

        let mut reported = 0;
        while let Ok(msg) = rx.try_recv() {
            if matches!(msg, Msg::Refresh | Msg::Playback(Playback::Failed { .. })) {
                reported += 1;
            }
        }
        assert_eq!(
            reported, 1,
            "the write has to report its outcome either way"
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
            rating_key: "55".into(),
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

    // Ending playback refetches the home screen, which needs a runtime to spawn on.
    #[tokio::test]
    async fn stopping_partway_records_the_resume_point() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        app.handle(Msg::Playback(Playback::Ended {
            rating_key: "55".into(),
            position_ms: 300,
            duration_ms: 1000,
            epoch: 0,
        }));

        let Some(Row::Item(item)) = app.screen().and_then(Screen::selected) else {
            panic!("the movie should still be selected");
        };
        assert!(!item.is_watched());
        assert_eq!(item.view_offset, Some(300));
    }

    #[tokio::test]
    async fn a_playback_failure_surfaces_in_the_status_bar() {
        let (mut app, _rx) = test_app();
        app.handle(started("Stalker"));

        app.handle(Msg::Playback(Playback::Failed {
            error: "could not start mpv".into(),
            epoch: 0,
        }));

        assert!(app.playing.is_none());
        assert_eq!(app.status.as_deref(), Some("could not start mpv"));
    }

    #[tokio::test]
    async fn w_toggles_watched_state_immediately() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        press(&mut app, KeyCode::Char('w'));
        let Some(Row::Item(item)) = app.screen().and_then(Screen::selected) else {
            panic!("the movie should be selected");
        };
        assert!(item.is_watched(), "a half-watched movie toggles to watched");
        assert_eq!(item.view_offset, None);

        press(&mut app, KeyCode::Char('w'));
        let Some(Row::Item(item)) = app.screen().and_then(Screen::selected) else {
            panic!("the movie should be selected");
        };
        assert!(!item.is_watched(), "and back again");
    }

    #[tokio::test]
    async fn an_item_without_a_rating_key_cannot_be_opened() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: "Broken".into(),
            source: Source::Children("1".into()),
            container: container(
                r#"{"MediaContainer":{"Metadata":[{"type":"show","title":"X"}]}}"#,
            ),
        })));

        press(&mut app, KeyCode::Enter);
        assert_eq!(app.status.as_deref(), Some("item has no ratingKey"));
    }

    fn typed(app: &App) -> Option<&str> {
        app.prompt.as_ref().map(|p| p.text.as_str())
    }

    fn type_in(app: &mut App, text: &str) {
        for c in text.chars() {
            press(app, KeyCode::Char(c));
        }
    }

    #[tokio::test]
    async fn the_search_prompt_edits_and_cancels() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        press(&mut app, KeyCode::Char('f'));
        assert_eq!(typed(&app), Some(""));

        type_in(&mut app, "bearz");
        press(&mut app, KeyCode::Backspace);
        assert_eq!(typed(&app), Some("bear"));

        press(&mut app, KeyCode::Esc);
        assert_eq!(typed(&app), None);
    }

    #[tokio::test]
    async fn keys_typed_into_the_search_prompt_do_not_reach_the_list() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        let before = app.screen().unwrap().state.selected();

        press(&mut app, KeyCode::Char('f'));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('q'));

        assert_eq!(typed(&app), Some("jq"));
        assert!(!app.quit);
        assert_eq!(app.screen().unwrap().state.selected(), before);
    }

    #[tokio::test]
    async fn an_empty_search_does_not_open_a_screen() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        press(&mut app, KeyCode::Char('f'));
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Enter);

        assert_eq!(typed(&app), None);
        assert_eq!(app.pending, 0);
        assert_eq!(app.stack.len(), 1);
    }

    #[tokio::test]
    async fn filtering_narrows_the_rows_on_the_keystroke_not_on_a_reply() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));

        press(&mut app, KeyCode::Char('/'));
        type_in(&mut app, "ali");

        // Nothing has been handled between those keystrokes and this assertion, so the
        // narrowing can only have come from matching locally against the rows we hold.
        assert_eq!(
            labels(&app),
            ["# Recently Added", "Alien (1979)", "Aliens (1986)"],
            "the unmatched group and its header should both go"
        );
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
            container: container(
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
            container: container(r#"{"MediaContainer":{"size":0,"totalSize":3}}"#),
        })));

        assert_eq!(
            app.pending, 0,
            "an empty page means there is nothing more to have"
        );
    }

    #[tokio::test]
    async fn a_filter_keeps_the_cursor_on_a_real_row() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));

        press(&mut app, KeyCode::Char('/'));
        type_in(&mut app, "rublev");

        // Only one item survives, under its header, so the cursor has to move to it.
        assert_eq!(labels(&app), ["# All Movies", "Andrei Rublev (1966)"]);
        let Some(Row::Item(item)) = app.screen().and_then(Screen::selected) else {
            panic!("the surviving item should be selected");
        };
        assert_eq!(item.title.as_deref(), Some("Andrei Rublev"));
    }

    #[tokio::test]
    async fn enter_keeps_the_filter_but_escape_lifts_it_before_leaving() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.handle(Msg::Loaded(Box::new(library_load())));

        press(&mut app, KeyCode::Char('/'));
        type_in(&mut app, "ali");
        press(&mut app, KeyCode::Enter);
        assert_eq!(typed(&app), None, "enter closes the prompt");
        assert_eq!(app.screen().unwrap().filter.as_deref(), Some("ali"));

        press(&mut app, KeyCode::Esc);
        assert_eq!(app.screen().unwrap().filter, None);
        assert_eq!(app.stack.len(), 2, "the first escape only lifts the filter");

        press(&mut app, KeyCode::Esc);
        assert_eq!(app.stack.len(), 1, "the second one leaves");
    }

    #[tokio::test]
    async fn cancelling_the_filter_prompt_restores_every_row() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));
        let all = labels(&app);

        press(&mut app, KeyCode::Char('/'));
        type_in(&mut app, "ali");
        press(&mut app, KeyCode::Esc);

        assert_eq!(typed(&app), None);
        assert_eq!(labels(&app), all);
    }

    #[tokio::test]
    async fn help_opens_on_question_mark_and_any_key_dismisses_it() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        press(&mut app, KeyCode::Char('?'));
        assert!(app.help);

        // The dismissing key is swallowed rather than acted on.
        press(&mut app, KeyCode::Char('q'));
        assert!(!app.help);
        assert!(!app.quit);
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
            container: container(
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
            container: container(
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

    fn library_load() -> Load {
        Load::Library {
            title: "Movies".into(),
            section: "1".into(),
            hubs: container(
                r#"{"MediaContainer":{"Hub":[
                    {"title":"Recently Added","more":true,
                     "key":"/library/sections/1/all?sort=addedAt:desc","Metadata":[
                        {"type":"movie","title":"Alien","year":1979,"ratingKey":"1"},
                        {"type":"movie","title":"Aliens","year":1986,"ratingKey":"2"}
                    ]},
                    {"title":"Nothing Here","Metadata":[]}
                ]}}"#,
            ),
            container: container(
                r#"{"MediaContainer":{"size":1,"totalSize":3,"Metadata":[
                    {"type":"movie","title":"Andrei Rublev","year":1966,"ratingKey":"3"}
                ]}}"#,
            ),
        }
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
            container: container(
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
            container: container(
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
            container: container(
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
            container: container(
                r#"{"MediaContainer":{"Metadata":[
                    {"type":"movie","title":"Solaris","year":1972,"ratingKey":"4"}
                ]}}"#,
            ),
        })));

        assert_eq!(labels(&app), rows, "a stale page must not append");
        assert_eq!(app.screen().expect("a screen is open").paged, paged);
    }

    fn children_load() -> Msg {
        Msg::Loaded(Box::new(Load::Screen {
            title: "The Bear".into(),
            source: Source::Children("10713".into()),
            container: container(
                r#"{"MediaContainer":{"size":2,"totalSize":2,"Metadata":[
                    {"type":"season","title":"Season 1","ratingKey":"901"},
                    {"type":"season","title":"Season 2","ratingKey":"902"}
                ]}}"#,
            ),
        }))
    }

    fn shelf_load() -> Msg {
        Msg::Loaded(Box::new(Load::Screen {
            title: "Recently Added".into(),
            source: Source::Hub("/library/sections/1/all?sort=addedAt:desc".into()),
            container: container(
                r#"{"MediaContainer":{"size":2,"totalSize":40,"Metadata":[
                    {"type":"movie","title":"Solaris","year":1972,"ratingKey":"11"},
                    {"type":"movie","title":"Stalker","year":1979,"ratingKey":"12"}
                ]}}"#,
            ),
        }))
    }

    #[tokio::test]
    async fn only_a_shelf_the_server_has_more_of_is_somewhere_you_can_go() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));

        let shelves: Vec<Option<&str>> = app
            .screen()
            .unwrap()
            .rows
            .iter()
            .filter(|row| matches!(row, Row::Header { .. }))
            .map(Row::shelf)
            .collect();

        assert_eq!(
            shelves,
            [Some("/library/sections/1/all?sort=addedAt:desc"), None],
            "the shelf with more behind it opens; `All Movies` is already the whole list"
        );
    }

    #[tokio::test]
    async fn browsing_starts_on_something_to_watch_rather_than_on_a_heading() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));

        assert_eq!(
            app.screen().unwrap().selected().map(Row::label),
            Some("Alien (1979)".into())
        );
    }

    #[tokio::test]
    async fn a_heading_that_opens_can_be_moved_onto_and_one_that_does_not_cannot() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));

        press(&mut app, KeyCode::Char('k'));
        assert_eq!(
            app.screen().unwrap().selected().map(Row::label),
            Some("Recently Added".into())
        );

        press(&mut app, KeyCode::Char('G'));
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(
            app.screen().unwrap().selected().map(Row::label),
            Some("Aliens (1986)".into()),
            "moving up off the full list skips the heading that goes nowhere"
        );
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
            Source::Hub("/library/sections/1/all?sort=addedAt:desc".into())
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

    fn resource(name: &str, id: &str, provides: &str) -> crate::plex::client::Resource {
        crate::plex::client::Resource {
            name: name.into(),
            client_identifier: id.into(),
            provides: provides.into(),
            access_token: Some("t".into()),
            owned: true,
            connections: Vec::new(),
        }
    }

    fn server_list() -> Msg {
        Msg::Loaded(Box::new(Load::Servers {
            resources: vec![
                resource("poemu", "server-1", "server"),
                resource("someones phone", "phone-9", "player,controller"),
                resource("spare", "server-2", "server"),
            ],
            current: Some("server-1".into()),
        }))
    }

    fn switched_to(name: &str, id: &str, base: &str) -> Msg {
        Msg::Loaded(Box::new(Load::Switched {
            server: Box::new(Server::new(
                Http::new("test-client").expect("client builds"),
                base.into(),
                "token".into(),
                Some("test-machine".into()),
            )),
            id: id.into(),
            name: name.into(),
        }))
    }

    #[tokio::test]
    async fn the_server_list_offers_servers_only_and_says_which_is_in_use() {
        let (mut app, _rx) = test_app();
        app.handle(server_list());

        assert_eq!(labels(&app), vec!["<poemu>", "<spare>"]);
        let Some(Row::Server { current, .. }) = app.screen().unwrap().visible().next() else {
            panic!("expected a server row");
        };
        assert!(current, "the server in use should be marked");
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

        assert_eq!(app.server.base, "http://spare:32400");
        assert!(app.stack.is_empty(), "screens belonged to the old server");
        assert_eq!(app.status.as_deref(), Some("on spare"));
        assert!(
            app.posters.claim("20472"),
            "the same rating key means something else now, so it must be asked about again"
        );
    }

    fn movies_refine() -> Refine {
        Refine::new("1".into(), "Movies".into())
    }

    /// `/library/sections/1/sorts`, trimmed to the interesting pair: one ordering wanted
    /// A to Z, one wanted newest first.
    fn sorts_load(refine: Refine) -> Load {
        Load::Screen {
            title: format!("Sort {}", refine.library),
            source: Source::Sorts(refine),
            container: container(
                r#"{"MediaContainer":{"Directory":[
                    {"key":"titleSort","title":"Title","defaultDirection":"asc",
                     "descKey":"titleSort:desc"},
                    {"key":"addedAt","title":"Date Added","defaultDirection":"desc",
                     "descKey":"addedAt:desc"}
                ]}}"#,
            ),
        }
    }

    /// `/library/sections/1/filters`, with one facet of each shape that matters.
    fn filters_load(refine: Refine) -> Load {
        Load::Screen {
            title: format!("Filter {}", refine.library),
            source: Source::Filters(refine),
            container: container(
                r#"{"MediaContainer":{"Directory":[
                    {"filter":"genre","title":"Genre","filterType":"string",
                     "key":"/library/sections/1/genre"},
                    {"filter":"year","title":"Year","filterType":"integer",
                     "key":"/library/sections/1/year"},
                    {"filter":"unwatched","title":"Unwatched","filterType":"boolean",
                     "key":"/library/sections/1/unwatched"}
                ]}}"#,
            ),
        }
    }

    fn values_load(refine: Refine) -> Load {
        Load::Screen {
            title: "Genre".into(),
            source: Source::Values {
                refine,
                param: "genre".into(),
                key: "/library/sections/1/genre".into(),
            },
            container: container(
                r#"{"MediaContainer":{"Directory":[
                    {"key":"13201","title":"Action","type":"genre"},
                    {"key":"9","title":"Horror","type":"genre"}
                ]}}"#,
            ),
        }
    }

    /// What each line of a menu would do, which is the part a label cannot show.
    fn picks(app: &App) -> Vec<Pick> {
        app.screen()
            .expect("a screen is loaded")
            .visible()
            .filter_map(|row| match row {
                Row::Choice { pick, .. } => Some(pick.clone()),
                _ => None,
            })
            .collect()
    }

    /// Replacing a playback does not stop the task behind the old one, and its ending
    /// arrives *after* the new one has started. Taken at face value it clears the playback
    /// that replaced it - and clearing `player` drops the new handle, whose dropped
    /// stop-signal is what tells that session to shut mpv down. The symptom is a new
    /// playback that dies a moment after it starts.
    #[tokio::test]
    async fn a_replaced_playbacks_ending_does_not_stop_the_one_that_replaced_it() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.handle(started("Andor"));

        // What `launch` does when something is started over the top of something else.
        let replaced = app.epoch;
        app.epoch += 1;
        app.handle(started("Andor"));

        app.handle(Msg::Playback(Playback::Ended {
            rating_key: "1".into(),
            position_ms: 61_000,
            duration_ms: 120_000,
            epoch: replaced,
        }));

        assert!(
            app.playing.is_some(),
            "the old playback's ending is not the new one's"
        );

        // And the current one's ending still clears, or nothing ever would.
        app.handle(Msg::Playback(Playback::Ended {
            rating_key: "1".into(),
            position_ms: 61_000,
            duration_ms: 120_000,
            epoch: app.epoch,
        }));
        assert!(app.playing.is_none());
    }

    /// Restarting the same item at a different quality is exactly the case that cannot be
    /// told apart by asking which item the ending names.
    #[tokio::test]
    async fn a_failure_from_a_replaced_playback_does_not_stop_the_new_one_either() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.handle(started("Andor"));
        let replaced = app.epoch;
        app.epoch += 1;
        app.handle(started("Andor"));

        app.handle(Msg::Playback(Playback::Failed {
            error: "the old one gave up".into(),
            epoch: replaced,
        }));

        assert!(app.playing.is_some(), "still playing");
        assert_eq!(
            app.status.as_deref(),
            Some("the old one gave up"),
            "but the failure is still worth saying"
        );
    }

    /// The ladder is ours rather than the server's, so it is there without anything being
    /// fetched - and it says which rung is in force.
    #[tokio::test]
    async fn the_quality_menu_is_the_ladder_with_what_is_in_force_marked() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.how.quality = "4 Mbps".parse().unwrap();

        press(&mut app, KeyCode::Char('Q'));

        assert_eq!(app.pending, 0, "the ladder is not fetched from anybody");
        let rows = labels(&app);
        assert_eq!(rows.first().unwrap(), "original");
        assert_eq!(rows.len(), LADDER.len() + 1, "{rows:?}");
        assert_eq!(
            rows.iter().filter(|row| row.starts_with("* ")).count(),
            1,
            "exactly one rung is in force: {rows:?}"
        );
        assert!(rows.contains(&"* 4 Mbps 720p".to_string()), "{rows:?}");
    }

    /// Picking a rung is a playback setting rather than a narrowing of a list, so it has
    /// to work from anywhere - including home, where there is no library to refine.
    #[tokio::test]
    async fn picking_a_rung_changes_what_is_asked_for_from_then_on() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        assert_eq!(app.how.quality, Quality::Original);

        press(&mut app, KeyCode::Char('Q'));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);

        assert_eq!(app.how.quality, "20 Mbps".parse().unwrap());
        assert!(
            !matches!(app.screen().map(|s| &s.source), Some(Source::Quality)),
            "the menu closes behind the choice"
        );
    }

    /// A conversion is settled when it is asked for, so changing one means asking for
    /// another and picking up where the first left off.
    #[tokio::test]
    async fn changing_quality_mid_playback_starts_again_where_the_viewer_was() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.handle(started("Andor"));
        app.handle(Msg::Playback(Playback::Progress {
            position_ms: 61_000,
            duration_ms: 120_000,
            paused: false,
        }));

        press(&mut app, KeyCode::Char('Q'));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);

        assert_eq!(app.pending, 1, "the item is fetched again to be restarted");
        assert_eq!(app.status.as_deref(), Some("restarting at 20 Mbps 1080p"));
    }

    /// The restart has to be of the thing that was playing, fetched fresh so that the new
    /// stream is built from the same item rather than from whatever row is on screen.
    #[tokio::test]
    async fn the_restart_fetches_the_item_that_was_playing() {
        let plex = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/metadata/1"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"MediaContainer":{}}"#))
            .expect(1)
            .mount(&plex)
            .await;

        let (mut app, mut rx) = app_against(&plex);
        fill_home(&mut app);
        app.handle(started("Andor"));

        press(&mut app, KeyCode::Char('Q'));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);

        settle(&mut app, &mut rx, "the restart", |app| app.pending == 0).await;
    }

    /// Nothing is playing, so there is nothing to restart and nothing to fetch.
    #[tokio::test]
    async fn changing_quality_with_nothing_playing_only_changes_the_setting() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        press(&mut app, KeyCode::Char('Q'));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);

        assert_eq!(app.pending, 0, "nothing to restart");
        assert_eq!(app.status.as_deref(), Some("quality: 20 Mbps 1080p"));
    }

    #[tokio::test]
    async fn the_sort_menu_offers_the_orderings_and_a_way_back_to_none() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));

        press(&mut app, KeyCode::Char('s'));
        assert_eq!(app.pending, 1, "the orderings come from the server");
        app.handle(Msg::Loaded(Box::new(sorts_load(movies_refine()))));

        assert_eq!(
            labels(&app),
            ["* Server's own order", "Title", "Date Added"],
            "nothing is ordered yet, so that is the choice in force"
        );
    }

    /// The menu says "Date Added" and means newest first. Sending the plain key would
    /// quietly give the oldest films instead, which looks like a working feature.
    #[tokio::test]
    async fn an_ordering_usually_wanted_newest_first_carries_the_descending_key() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));
        press(&mut app, KeyCode::Char('s'));
        app.handle(Msg::Loaded(Box::new(sorts_load(movies_refine()))));

        assert_eq!(
            picks(&app),
            [
                Pick::ClearSort,
                Pick::Sort("titleSort".into()),
                Pick::Sort("addedAt:desc".into()),
            ]
        );
    }

    #[tokio::test]
    async fn a_yes_or_no_facet_is_its_own_answer_while_the_rest_lead_to_a_list() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));

        press(&mut app, KeyCode::Char('F'));
        assert_eq!(app.pending, 1);
        app.handle(Msg::Loaded(Box::new(filters_load(movies_refine()))));

        assert_eq!(labels(&app), ["* Everything", "Genre", "Year", "Unwatched"]);
        assert_eq!(
            picks(&app),
            [
                Pick::ClearFilter,
                Pick::Facet {
                    param: "genre".into(),
                    key: "/library/sections/1/genre".into(),
                },
                Pick::Facet {
                    param: "year".into(),
                    key: "/library/sections/1/year".into(),
                },
                // Nothing to choose between, so picking it is the whole of the choice.
                Pick::Value {
                    param: "unwatched".into(),
                    value: "1".into(),
                },
            ]
        );
    }

    #[tokio::test]
    async fn picking_a_facet_opens_the_values_behind_it() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));
        press(&mut app, KeyCode::Char('F'));
        app.handle(Msg::Loaded(Box::new(filters_load(movies_refine()))));

        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.pending, 1, "the genres come from the server");
        app.handle(Msg::Loaded(Box::new(values_load(movies_refine()))));

        assert_eq!(labels(&app), ["Action", "Horror"]);
        assert_eq!(
            picks(&app),
            [
                Pick::Value {
                    param: "genre".into(),
                    value: "13201".into(),
                },
                Pick::Value {
                    param: "genre".into(),
                    value: "9".into(),
                },
            ]
        );
    }

    /// Two menus deep, and escaping from the result should still land on the library
    /// rather than walking back out through the menus that set it up.
    #[tokio::test]
    async fn choosing_leaves_the_library_under_the_result_not_the_menus() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));
        press(&mut app, KeyCode::Char('F'));
        app.handle(Msg::Loaded(Box::new(filters_load(movies_refine()))));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Enter);
        app.handle(Msg::Loaded(Box::new(values_load(movies_refine()))));
        assert_eq!(app.stack.len(), 3, "library, facets, genres");

        press(&mut app, KeyCode::Enter);

        assert_eq!(app.stack.len(), 1, "both menus have been cleared away");
        assert_eq!(app.screen().expect("the library").title, "Movies");
        assert_eq!(app.pending, 1, "the narrowed list is on its way");
    }

    /// Clearing what was never set has nothing to ask the server for.
    #[tokio::test]
    async fn returning_to_no_ordering_at_all_just_leaves_the_menu() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));
        press(&mut app, KeyCode::Char('s'));
        app.handle(Msg::Loaded(Box::new(sorts_load(movies_refine()))));
        assert_eq!(app.pending, 0);

        press(&mut app, KeyCode::Enter);

        assert_eq!(app.stack.len(), 1);
        assert_eq!(app.screen().expect("the library").title, "Movies");
        assert_eq!(app.pending, 0, "the plain library is already on screen");
    }

    #[tokio::test]
    async fn a_menu_marks_the_choice_already_in_force() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));
        press(&mut app, KeyCode::Char('s'));

        let sorted = Refine {
            sort: Some(Sorting {
                key: "addedAt:desc".into(),
                label: "Date Added".into(),
            }),
            ..movies_refine()
        };
        app.handle(Msg::Loaded(Box::new(sorts_load(sorted))));

        assert_eq!(
            labels(&app),
            ["Server's own order", "Title", "* Date Added"]
        );
    }

    /// `/library/sections/1/firstCharacter`, whose `#` bucket arrives already escaped
    /// for the path segment it becomes.
    fn letters_load(refine: Refine) -> Load {
        Load::Screen {
            title: format!("{} by letter", refine.library),
            source: Source::Letters(refine),
            // `##` because the `#` bucket would otherwise close the raw string.
            container: container(
                r##"{"MediaContainer":{"Directory":[
                    {"key":"%23","title":"#"},
                    {"key":"A","title":"A"},
                    {"key":"B","title":"B"}
                ]}}"##,
            ),
        }
    }

    #[tokio::test]
    async fn the_letter_index_offers_each_bucket_and_a_way_back_to_the_top() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));

        press(&mut app, KeyCode::Char('i'));
        assert_eq!(app.pending, 1, "the index comes from the server");
        app.handle(Msg::Loaded(Box::new(letters_load(movies_refine()))));

        assert_eq!(labels(&app), ["* From the top", "#", "A", "B"]);
        assert_eq!(
            picks(&app),
            [
                Pick::ClearLetter,
                // Shown as `#`, but sent as the server wrote it.
                Pick::Letter("%23".into()),
                Pick::Letter("A".into()),
                Pick::Letter("B".into()),
            ]
        );
    }

    #[tokio::test]
    async fn jumping_to_a_letter_leaves_the_library_underneath() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));
        press(&mut app, KeyCode::Char('i'));
        app.handle(Msg::Loaded(Box::new(letters_load(movies_refine()))));
        assert_eq!(app.stack.len(), 2);

        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Enter);

        assert_eq!(app.stack.len(), 1, "the index was a detour");
        assert_eq!(app.screen().expect("the library").title, "Movies");
        assert_eq!(app.pending, 1, "the letter's own list is on its way");
    }

    /// The three refinements are independent, and each menu is reachable from whatever
    /// the last one produced.
    #[tokio::test]
    async fn a_menu_opened_over_a_refinement_keeps_what_is_already_chosen() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));

        let narrowed = Refine {
            filter: Some(Narrowing {
                param: "genre".into(),
                value: "13201".into(),
                label: "Action".into(),
            }),
            ..movies_refine()
        };
        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: narrowed.title(),
            source: Source::Refined(narrowed.clone()),
            container: container(r#"{"MediaContainer":{"size":0,"totalSize":0}}"#),
        })));
        assert_eq!(
            app.screen().expect("the list").title,
            "Movies \u{b7} Action"
        );

        // Sorting from here must keep the genre rather than starting over.
        press(&mut app, KeyCode::Char('s'));
        app.handle(Msg::Loaded(Box::new(sorts_load(narrowed))));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Enter);

        assert_eq!(
            app.stack.len(),
            1,
            "the menu and the old list both gave way"
        );
        assert_eq!(app.screen().expect("the library").title, "Movies");
    }

    /// A narrowed list is still a list the server hands over a page at a time, and it is
    /// the one most worth paging: 662 artists ordered by title is exactly the case `/`
    /// could not see the far end of.
    #[tokio::test]
    async fn a_refined_list_pages_in_behind_the_prompt_too() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));

        let narrowed = Refine {
            filter: Some(Narrowing {
                param: "genre".into(),
                value: "13201".into(),
                label: "Action".into(),
            }),
            ..movies_refine()
        };
        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: narrowed.title(),
            source: Source::Refined(narrowed),
            container: container(
                r#"{"MediaContainer":{"size":1,"totalSize":3,"Metadata":[
                    {"type":"movie","title":"Aliens","year":1986,"ratingKey":"2"}
                ]}}"#,
            ),
        })));

        press(&mut app, KeyCode::Char('/'));
        type_in(&mut app, "predator");

        assert!(labels(&app).is_empty(), "nothing paged in so far matches");
        assert_eq!(app.pending, 1, "so the rest of the genre is asked for");

        let id = app.screen().expect("the narrowed list").id;
        app.handle(Msg::Loaded(Box::new(Load::Page {
            screen: id,
            container: container(
                r#"{"MediaContainer":{"size":2,"totalSize":3,"Metadata":[
                    {"type":"movie","title":"Predator","year":1987,"ratingKey":"6"},
                    {"type":"movie","title":"Commando","year":1985,"ratingKey":"7"}
                ]}}"#,
            ),
        })));

        assert_eq!(labels(&app), ["Predator (1987)"]);
        assert_eq!(app.pending, 0, "everything the genre has is in now");
    }

    /// Home is a set of shelves from all over, not a section, so there is nothing to
    /// order it by and the key does nothing rather than reporting a failure.
    #[tokio::test]
    async fn there_is_nothing_to_sort_or_narrow_on_the_home_screen() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        press(&mut app, KeyCode::Char('s'));
        press(&mut app, KeyCode::Char('F'));
        press(&mut app, KeyCode::Char('i'));

        assert_eq!(app.pending, 0);
        assert_eq!(app.stack.len(), 1);
        assert!(app.status.is_none());
    }

    /// A listing as most of them arrive: `Media` and `Part`, but no `Stream` records
    /// under them, so nothing that lives on a stream can be shown from it alone.
    fn partial_load() -> Msg {
        Msg::Loaded(Box::new(Load::Screen {
            title: "Recently Added".into(),
            source: Source::Hub("/library/sections/1/all?sort=addedAt:desc".into()),
            container: container(
                r#"{"MediaContainer":{"size":1,"totalSize":1,"Metadata":[
                    {"type":"movie","title":"Tony","year":2026,"ratingKey":"21192",
                     "Media":[{"width":3836,"height":2072,"videoCodec":"hevc",
                               "container":"mkv","Part":[{"size":20187433984}]}]}
                ]}}"#,
            ),
        }))
    }

    fn app_against(mock: &MockServer) -> (App, mpsc::Receiver<Msg>) {
        let (tx, rx) = mpsc::channel(16);
        let server = Server::new(
            Http::new("test-client").expect("client builds"),
            mock.uri(),
            "token".into(),
            Some("test-machine".into()),
        );
        (App::new(server, tx), rx)
    }

    /// Drive the app until `done` holds, handling whatever arrives on the way. Which
    /// messages a screen change produces, and in what order, is not the point of a test
    /// about where it ended up.
    async fn settle(
        app: &mut App,
        rx: &mut mpsc::Receiver<Msg>,
        what: &str,
        done: impl Fn(&App) -> bool,
    ) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while !done(app) {
            let msg = tokio::time::timeout_at(deadline, rx.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
                .expect("the channel stays open");
            app.handle(msg);
        }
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
            .and_then(crate::plex::models::Stream::dynamic_range);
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
            container: container(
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
            container: container(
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
            app.details.get("229").and_then(|held| held.item.leaf_count),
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
                .and_then(|stream| stream.sampling_rate),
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
            source: Source::Hub("/hubs/continueWatching".into()),
            container: container(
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
            container: container(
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
            container: container(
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
            container: container(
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
            container: container(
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
