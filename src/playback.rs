//! Ties an mpv session to Plex progress reporting.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use anyhow::Result;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::event::{Msg, Playback};
use crate::mpv::{self, Ipc, Mpv, Open};
use crate::plex::models::{Metadata, Part, Stream};
use crate::plex::timeline::{self, Item, Report, State};
use crate::plex::Server;

/// How often Plex is told about an unchanged, still-playing session.
const HEARTBEAT: Duration = Duration::from_secs(10);

/// Turns a stream of mpv events into progress pings. Pure, so the pacing rules can be
/// tested without a player or a server.
pub struct Reporter {
    position_ms: i64,
    duration_ms: i64,
    paused: bool,
    last_post: Option<Instant>,
}

impl Reporter {
    pub fn new(position_ms: i64, duration_ms: i64) -> Self {
        Self {
            position_ms,
            duration_ms,
            paused: false,
            last_post: None,
        }
    }

    pub fn position_ms(&self) -> i64 {
        self.position_ms
    }

    pub fn duration_ms(&self) -> i64 {
        self.duration_ms
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    /// The ping this event calls for, if any.
    pub fn on_event(&mut self, event: mpv::Event, now: Instant) -> Option<Report> {
        match event {
            mpv::Event::Duration(secs) => {
                self.duration_ms = to_ms(secs);
                None
            }
            mpv::Event::TimePos(secs) => {
                self.position_ms = to_ms(secs);
                let due = match self.last_post {
                    Some(last) => now.duration_since(last) >= HEARTBEAT,
                    None => true,
                };
                (!self.paused && due).then(|| self.post(State::Playing, now))
            }
            // mpv repeats the current pause state on observe, so only edges report.
            mpv::Event::Pause(paused) if paused != self.paused => {
                self.paused = paused;
                let state = if paused {
                    State::Paused
                } else {
                    State::Playing
                };
                Some(self.post(state, now))
            }
            // The session deals with these; none of them move the clock.
            mpv::Event::Pause(_)
            | mpv::Event::PlaylistPos(_)
            | mpv::Event::Aid(_)
            | mpv::Event::Sid(_) => None,
            mpv::Event::Seek => {
                let state = if self.paused {
                    State::Paused
                } else {
                    State::Playing
                };
                Some(self.post(state, now))
            }
        }
    }

    pub fn stopped(&self) -> Report {
        Report {
            state: State::Stopped,
            time_ms: self.position_ms,
            duration_ms: self.duration_ms,
        }
    }

    fn post(&mut self, state: State, now: Instant) -> Report {
        self.last_post = Some(now);
        Report {
            state,
            time_ms: self.position_ms,
            duration_ms: self.duration_ms,
        }
    }
}

fn to_ms(secs: f64) -> i64 {
    if secs.is_finite() && secs > 0.0 {
        (secs * 1000.0) as i64
    } else {
        0
    }
}

/// What is being played. Music is not video with a different icon: an album is meant to
/// be heard end to end, so it is handed to mpv whole and decoded across track boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Video,
    Music,
}

impl Kind {
    pub fn of(item: &Metadata) -> Self {
        match item.kind.as_deref() {
            Some("track" | "album" | "artist") => Self::Music,
            _ => Self::Video,
        }
    }

    /// What Plex calls this in a timeline. Its vocabulary is narrower than ours.
    pub fn as_plex(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Music => "music",
        }
    }
}

/// Something to do to a playback that is already running. Commands arrive from the TUI
/// and from remote controllers alike, and are carried out by the task that owns mpv
/// rather than by whoever asked, so there is only ever one writer on the socket.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Play,
    Pause,
    TogglePause,
    SeekTo(i64),
    SeekBy(i64),
    Next,
    Previous,
    Volume(i64),
    SetStreams {
        audio: Option<i64>,
        subtitle: Option<i64>,
    },
}

/// A running playback. Held by the app so it can be shut down cleanly.
pub struct Handle {
    stop: Option<oneshot::Sender<()>>,
    commands: mpsc::UnboundedSender<Command>,
    join: JoinHandle<()>,
}

impl Handle {
    /// Ask the running playback to do something. A closed channel means it has already
    /// finished, which is not worth reporting: the command has simply been overtaken.
    pub fn command(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    /// Stop mpv and wait for the final `stopped` ping to land. Without this the watch
    /// would not be recorded.
    pub async fn shutdown(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        let _ = self.join.await;
    }
}

/// One file in mpv's playlist, with everything needed to play it and to report it.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub url: String,
    pub title: String,
    pub item: Item,
    pub start_ms: i64,
    pub duration_ms: i64,
    pub tracks: Option<Tracks>,
    pub kind: Kind,
    /// The file a track choice would be remembered against.
    pub part_id: Option<String>,
}

/// The tracks Plex has remembered for an item, in the form mpv wants them: `aid` and
/// `sid` are 1-based positions among the tracks of that type in the file, which is not
/// the same thing as the stream ids Plex uses.
#[derive(Debug, Clone, PartialEq)]
pub struct Tracks {
    pub audio: Option<i64>,
    pub subtitle: Subtitle,
    pub ids: StreamIds,
}

/// The Plex stream ids of the tracks inside the file, in the order mpv numbers them,
/// so a track mpv reports can be named back to Plex. Sidecar subtitles are left out:
/// mpv puts those after the embedded ones, so their numbering depends on what we handed
/// it rather than on the file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamIds {
    pub audio: Vec<String>,
    pub subtitle: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Subtitle {
    Off,
    Embedded(i64),
    /// A sidecar file the server holds rather than a track inside the video.
    External(String),
}

const AUDIO: i64 = 2;
const SUBTITLE: i64 = 3;

impl Tracks {
    /// `None` when the part carries no streams at all, which is how a listing arrives:
    /// better to leave mpv to its own defaults than to assert subtitles are off.
    fn from_part(server: &Server, part: &Part) -> Option<Self> {
        if part.stream.is_empty() {
            return None;
        }
        Some(Self {
            audio: position(&part.stream, AUDIO),
            subtitle: subtitle(server, &part.stream),
            ids: StreamIds {
                audio: ids(&part.stream, AUDIO),
                subtitle: ids(&part.stream, SUBTITLE),
            },
        })
    }

    pub fn audio_arg(&self) -> String {
        self.audio.map_or("auto".into(), |n| n.to_string())
    }

    pub fn subtitle_arg(&self) -> String {
        match &self.subtitle {
            Subtitle::Off => "no".into(),
            Subtitle::Embedded(n) => n.to_string(),
            // mpv selects an added sidecar on its own.
            Subtitle::External(_) => "auto".into(),
        }
    }

    pub fn sub_file(&self) -> Option<&str> {
        match &self.subtitle {
            Subtitle::External(url) => Some(url),
            _ => None,
        }
    }
}

/// Where the selected stream of this type sits among its own kind, counting from one.
fn position(streams: &[Stream], kind: i64) -> Option<i64> {
    streams
        .iter()
        .filter(|s| s.stream_type == Some(kind))
        .position(|s| s.selected == Some(true))
        .map(|i| i as i64 + 1)
}

/// Empty when any id is missing, since a gap would shift every position after it and
/// quietly write the wrong track back.
fn ids(streams: &[Stream], kind: i64) -> Vec<String> {
    streams
        .iter()
        .filter(|s| s.stream_type == Some(kind))
        .filter(|s| kind != SUBTITLE || s.key.is_none())
        .map(|s| s.id.clone())
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default()
}

fn subtitle(server: &Server, streams: &[Stream]) -> Subtitle {
    let selected = streams
        .iter()
        .find(|s| s.stream_type == Some(SUBTITLE) && s.selected == Some(true));

    match selected {
        None => Subtitle::Off,
        Some(stream) => match stream.key.as_deref() {
            Some(key) => Subtitle::External(server.part_url(key)),
            // Sidecars are not tracks in the file, so they must not be counted here.
            None => streams
                .iter()
                .filter(|s| s.stream_type == Some(SUBTITLE) && s.key.is_none())
                .position(|s| s.selected == Some(true))
                .map_or(Subtitle::Off, |i| Subtitle::Embedded(i as i64 + 1)),
        },
    }
}

impl Entry {
    pub fn from_metadata(server: &Server, item: &Metadata) -> Result<Self, String> {
        let title = item.display_title();
        let rating_key = item
            .rating_key
            .clone()
            .ok_or_else(|| "item has no ratingKey".to_string())?;
        let part_key = item
            .best_part()
            .and_then(|part| part.key.clone())
            .ok_or_else(|| format!("no playable file for {title}"))?;

        Ok(Self {
            url: server.part_url(&part_key),
            item: Item::new(
                rating_key,
                item.key.clone().unwrap_or_else(|| part_key.clone()),
            ),
            title,
            start_ms: item.view_offset.unwrap_or(0),
            duration_ms: item.duration.unwrap_or(0),
            tracks: item
                .best_part()
                .and_then(|part| Tracks::from_part(server, part)),
            kind: Kind::of(item),
            part_id: item.best_part().and_then(|part| part.id.clone()),
        })
    }

    /// How this entry announces itself to the rest of the program.
    pub fn started(&self) -> Playback {
        Playback::Started {
            title: self.title.clone(),
            rating_key: self.item.rating_key.clone(),
            key: self.item.key.clone(),
            kind: self.kind,
            duration_ms: self.duration_ms,
        }
    }

    fn start_secs(&self) -> f64 {
        self.start_ms as f64 / 1000.0
    }
}

/// A track the viewer picked in mpv, in the form Plex wants it back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub part_id: String,
    pub audio_stream_id: Option<String>,
    pub subtitle_stream_id: Option<String>,
}

/// Follows the tracks mpv actually has selected, so a change made in the player can be
/// remembered against the file the way the Plex apps do.
pub struct Selection {
    part_id: Option<String>,
    ids: StreamIds,
    audio: Slot,
    subtitle: Slot,
}

/// One track kind. mpv reports the current value as soon as the property is observed
/// and again on every new file, so the first report is only ever confirmation: it is
/// recorded but never written back. That also keeps a disagreement between Plex's
/// numbering and mpv's from overwriting a choice nobody made.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Slot {
    current: Option<i64>,
    settled: bool,
}

impl Slot {
    fn asked(current: Option<i64>) -> Self {
        Self {
            current,
            settled: false,
        }
    }

    fn changed(&mut self, n: i64) -> bool {
        let settled = std::mem::replace(&mut self.settled, true);
        settled && self.current.replace(n) != Some(n)
    }
}

impl Selection {
    pub fn new(entry: &Entry) -> Self {
        let tracks = entry.tracks.as_ref();
        Self {
            part_id: entry.part_id.clone(),
            ids: tracks.map(|t| t.ids.clone()).unwrap_or_default(),
            audio: Slot::asked(tracks.and_then(|t| t.audio)),
            subtitle: Slot::asked(tracks.and_then(|t| match t.subtitle {
                Subtitle::Off => Some(0),
                Subtitle::Embedded(n) => Some(n),
                // mpv numbers a sidecar after the embedded tracks, so we cannot say
                // which number it will land on.
                Subtitle::External(_) => None,
            })),
        }
    }

    pub fn on_event(&mut self, event: mpv::Event) -> Option<Change> {
        let (audio, track) = match event {
            mpv::Event::Aid(track) => (true, track),
            mpv::Event::Sid(track) => (false, track),
            _ => return None,
        };

        let n = track.number();
        let slot = if audio {
            &mut self.audio
        } else {
            &mut self.subtitle
        };
        if !slot.changed(n) {
            return None;
        }

        let part_id = self.part_id.clone()?;
        let ids = if audio {
            &self.ids.audio
        } else {
            &self.ids.subtitle
        };
        let Some(stream_id) = stream_id(ids, n) else {
            tracing::debug!(audio, track = n, "no plex stream matches that mpv track");
            return None;
        };

        Some(if audio {
            Change {
                part_id,
                audio_stream_id: Some(stream_id),
                subtitle_stream_id: None,
            }
        } else {
            Change {
                part_id,
                audio_stream_id: None,
                subtitle_stream_id: Some(stream_id),
            }
        })
    }
}

fn stream_id(ids: &[String], n: i64) -> Option<String> {
    if n == 0 {
        // Plex spells "no track" as stream id zero as well.
        return Some("0".into());
    }
    let index = usize::try_from(n).ok()?.checked_sub(1)?;
    ids.get(index).cloned()
}

/// The container to build a playlist from: the season around an episode, or the album
/// around a track. It goes into mpv's playlist whole, so `<` / `>` step within it
/// without restarting the player, and so music can be decoded across the boundaries.
///
/// `show` and `index` only apply to a season, and only so a finale can roll into the
/// next one; an album has nothing to roll into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Siblings {
    pub rating_key: String,
    pub show: Option<String>,
    pub index: Option<i64>,
}

pub struct Request {
    pub entry: Entry,
    pub siblings: Option<Siblings>,
}

/// The files handed to mpv, and which one is playing. Kept in step with mpv's own
/// playlist so a position from `playlist-pos` names an item we can report progress for.
struct Playlist {
    entries: Vec<Entry>,
    pos: usize,
    siblings: Option<Siblings>,
    /// The next season is fetched at most once, when the finale is reached.
    extended: bool,
}

impl Playlist {
    fn new(entry: Entry, siblings: Option<Siblings>) -> Self {
        Self {
            entries: vec![entry],
            pos: 0,
            siblings,
            extended: false,
        }
    }

    fn current(&self) -> &Entry {
        &self.entries[self.pos]
    }

    /// Move to `pos`, returning the entry left behind when that is a real change.
    /// mpv reports -1 once nothing is playing, which is an exit rather than a switch.
    fn move_to(&mut self, pos: i64) -> Option<Entry> {
        let pos = usize::try_from(pos)
            .ok()
            .filter(|&p| p < self.entries.len())?;
        if pos == self.pos {
            return None;
        }
        let previous = self.entries[self.pos].clone();
        self.pos = pos;
        Some(previous)
    }

    /// Load the rest of the season around the chosen episode. Anything that cannot be
    /// played is skipped, and a failure here costs the playlist, not the playback.
    async fn fill(&mut self, server: &Server, ipc: &mut Ipc) {
        let Some(container) = self.siblings.clone() else {
            return;
        };
        let siblings = match server.children(&container.rating_key).await {
            Ok(siblings) => siblings,
            Err(e) => {
                tracing::warn!("could not load the season for the playlist: {e:#}");
                return;
            }
        };

        let detailed = detailed(server, &siblings.metadata).await;
        let season = detailed.as_deref().unwrap_or(&siblings.metadata);

        let playing = self.entries[0].item.rating_key.clone();
        let Some((before, after)) = arrange(server, season, &playing) else {
            return;
        };

        for (index, entry) in before.iter().enumerate() {
            if !self.send(ipc, entry, Some(index)).await {
                return;
            }
        }
        for entry in &after {
            if !self.send(ipc, entry, None).await {
                return;
            }
        }

        self.pos = before.len();
        let playing = std::mem::take(&mut self.entries);
        self.entries = before.into_iter().chain(playing).chain(after).collect();
    }

    /// Once the finale is reached, pull in the first episode of the next season so `>`
    /// carries on instead of stopping.
    async fn extend(&mut self, server: &Server, ipc: &mut Ipc) {
        if self.extended || self.pos + 1 < self.entries.len() {
            return;
        }
        self.extended = true;

        let Some(container) = self.siblings.clone() else {
            return;
        };
        let (Some(show), Some(index)) = (container.show, container.index) else {
            return;
        };
        let Some(entry) = next_season_opener(server, &show, index).await else {
            return;
        };

        if !self.send(ipc, &entry, None).await {
            return;
        }
        self.entries.push(entry);
    }

    /// `false` once the player has stopped listening, which means there is no point
    /// offering it the rest of the season.
    async fn send(&self, ipc: &mut Ipc, entry: &Entry, index: Option<usize>) -> bool {
        let Err(e) = ipc
            .load(
                &entry.url,
                &entry.title,
                entry.start_secs(),
                entry.tracks.as_ref(),
                index,
            )
            .await
        else {
            return true;
        };

        // Quitting mpv part way through a season is an ordinary thing to do, and is not
        // worth a warning per episode that consequently never got queued.
        if gone(&e) {
            tracing::debug!("mpv closed before the playlist was filled");
        } else {
            tracing::warn!("could not add {} to the playlist: {e:#}", entry.title);
        }
        false
    }
}

/// Whether talking to mpv failed because mpv is no longer there.
fn gone(e: &anyhow::Error) -> bool {
    e.downcast_ref::<std::io::Error>().is_some_and(|e| {
        matches!(
            e.kind(),
            std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::NotConnected
        )
    })
}

/// Split a season into the episodes before and after the one already playing.
/// `None` when that episode is not in this season, in which case the single entry that
/// is definitely playing beats a playlist built around the wrong show.
fn arrange(
    server: &Server,
    siblings: &[Metadata],
    playing: &str,
) -> Option<(Vec<Entry>, Vec<Entry>)> {
    let mut before = Vec::new();
    let mut after = Vec::new();
    let mut found = false;

    for item in siblings {
        if item.rating_key.as_deref() == Some(playing) {
            found = true;
            continue;
        }
        let Ok(entry) = Entry::from_metadata(server, item) else {
            continue;
        };
        if found {
            after.push(entry);
        } else {
            before.push(entry);
        }
    }

    found.then_some((before, after))
}

/// Listings carry no `Stream` elements, so the tracks Plex remembers only arrive with a
/// full metadata fetch. `None` leaves the caller with the listing it already had.
async fn detailed(server: &Server, items: &[Metadata]) -> Option<Vec<Metadata>> {
    let keys: Vec<&str> = items
        .iter()
        .filter_map(|i| i.rating_key.as_deref())
        .collect();
    if keys.len() != items.len() {
        return None;
    }
    let container = match server.metadata_many(&keys).await {
        Ok(container) => container,
        Err(e) => {
            tracing::warn!("could not load the stream details for the playlist: {e:#}");
            return None;
        }
    };

    let mut by_key: HashMap<String, Metadata> = container
        .metadata
        .into_iter()
        .filter_map(|item| Some((item.rating_key.clone()?, item)))
        .collect();
    keys.iter().map(|key| by_key.remove(*key)).collect()
}

/// The row we were handed came from a listing, so mpv would otherwise start on whichever
/// tracks it picks for itself rather than the ones Plex remembers.
async fn with_tracks(server: &Server, entry: &mut Entry) {
    if entry.tracks.is_some() {
        return;
    }
    match server.metadata(&entry.item.rating_key).await {
        Ok(container) => {
            entry.tracks = container
                .metadata
                .first()
                .and_then(Metadata::best_part)
                .and_then(|part| Tracks::from_part(server, part));
        }
        Err(e) => tracing::warn!("could not load the tracks for {}: {e:#}", entry.title),
    }
}

async fn next_season_opener(server: &Server, show: &str, index: i64) -> Option<Entry> {
    let seasons = match server.children(show).await {
        Ok(seasons) => seasons,
        Err(e) => {
            tracing::warn!("could not look up the next season: {e:#}");
            return None;
        }
    };
    let next = seasons
        .metadata
        .iter()
        .find(|season| season.index == Some(index + 1))?;
    let episodes = server.children(next.rating_key.as_deref()?).await.ok()?;
    Entry::from_metadata(server, episodes.metadata.first()?).ok()
}

/// Start mpv and report progress until it exits or is shut down.
pub fn play(
    server: Server,
    settings: crate::mpv::Settings,
    request: Request,
    tx: mpsc::Sender<Msg>,
) -> Handle {
    let (stop_tx, stop_rx) = oneshot::channel();
    let (command_tx, command_rx) = mpsc::unbounded_channel();
    let join = tokio::spawn(async move {
        let (report, item) =
            match session(server, settings, request, &tx, stop_rx, command_rx).await {
                Ok(finished) => finished,
                Err(e) => {
                    let _ = tx
                        .send(Msg::Playback(Playback::Failed(format!("{e:#}"))))
                        .await;
                    return;
                }
            };
        let _ = tx
            .send(Msg::Playback(Playback::Ended {
                rating_key: item.rating_key,
                position_ms: report.time_ms,
                duration_ms: report.duration_ms,
            }))
            .await;
    });

    Handle {
        stop: Some(stop_tx),
        commands: command_tx,
        join,
    }
}

/// Carry out one remote command. A failed write means mpv has gone, which the loop is
/// about to notice by itself, so it is logged rather than propagated.
async fn obey(ipc: &mut Ipc, command: Command, paused: bool) {
    let result = match command {
        Command::Play => ipc.set_pause(false).await,
        Command::Pause => ipc.set_pause(true).await,
        Command::TogglePause => ipc.set_pause(!paused).await,
        Command::SeekTo(ms) => ipc.seek_to(ms as f64 / 1000.0).await,
        Command::SeekBy(ms) => ipc.seek_by(ms as f64 / 1000.0).await,
        Command::Next => ipc.playlist_next().await,
        Command::Previous => ipc.playlist_prev().await,
        Command::Volume(percent) => ipc.set_volume(percent).await,
        Command::SetStreams { audio, subtitle } => {
            let mut result = Ok(());
            if let Some(audio) = audio {
                result = ipc.set_audio(audio).await;
            }
            if let (Ok(()), Some(subtitle)) = (&result, subtitle) {
                result = ipc.set_subtitle(subtitle).await;
            }
            result
        }
    };
    if let Err(e) = result {
        tracing::warn!("could not carry out {command:?}: {e:#}");
    }
}

async fn session(
    server: Server,
    settings: crate::mpv::Settings,
    request: Request,
    tx: &mpsc::Sender<Msg>,
    mut stop: oneshot::Receiver<()>,
    mut commands: mpsc::UnboundedReceiver<Command>,
) -> Result<(Report, Item)> {
    let Request {
        mut entry,
        siblings,
    } = request;
    with_tracks(&server, &mut entry).await;
    let (mut mpv, mut ipc) = Mpv::spawn(
        &settings,
        &server.auth_header(),
        Open {
            url: &entry.url,
            title: &entry.title,
            start_secs: entry.start_secs(),
            tracks: entry.tracks.as_ref(),
            kind: entry.kind,
        },
    )
    .await?;

    let _ = tx.send(Msg::Playback(entry.started())).await;

    let (writes, writer) = spawn_writes(server.clone());
    let mut reporter = Reporter::new(entry.start_ms, entry.duration_ms);
    let mut playlist = Playlist::new(entry, siblings);
    let mut selection = Selection::new(playlist.current());
    playlist.fill(&server, &mut ipc).await;
    playlist.extend(&server, &mut ipc).await;
    ipc.observe().await?;

    loop {
        let event = tokio::select! {
            event = ipc.next() => match event {
                Ok(Some(event)) => event,
                // Socket closed or unreadable: mpv is on its way out either way.
                _ => break,
            },
            _ = mpv.wait() => break,
            _ = &mut stop => break,
            Some(command) = commands.recv() => {
                obey(&mut ipc, command, reporter.paused()).await;
                continue;
            }
        };

        if let mpv::Event::PlaylistPos(pos) = event {
            let Some(previous) = playlist.move_to(pos) else {
                continue;
            };

            // Each episode is its own item to Plex, so the outgoing one has to be
            // closed off before the next starts reporting.
            let report = reporter.stopped();
            let _ = writes.send(Write::Timeline(previous.item.clone(), report));
            let _ = tx
                .send(Msg::Playback(Playback::Advanced {
                    rating_key: previous.item.rating_key,
                    position_ms: report.time_ms,
                    duration_ms: report.duration_ms,
                }))
                .await;

            playlist.extend(&server, &mut ipc).await;
            let current = playlist.current();
            reporter = Reporter::new(current.start_ms, current.duration_ms);
            selection = Selection::new(current);
            let _ = tx.send(Msg::Playback(current.started())).await;
            continue;
        }

        if let Some(change) = selection.on_event(event) {
            let _ = writes.send(Write::Streams(change));
        }

        if let Some(report) = reporter.on_event(event, Instant::now()) {
            let _ = writes.send(Write::Timeline(playlist.current().item.clone(), report));
        }

        // A position is a snapshot and mpv sends a new one every frame, so dropping
        // one when the screen is busy costs nothing, while waiting for room would stop
        // this loop reading mpv's socket.
        let _ = tx.try_send(Msg::Playback(Playback::Progress {
            position_ms: reporter.position_ms(),
            duration_ms: reporter.duration_ms(),
            paused: reporter.paused(),
        }));
    }

    // The whole point of the feature: tell Plex where the viewer got to. Queued like
    // the rest so it lands after them, then waited on so it actually goes out.
    let report = reporter.stopped();
    let item = playlist.current().item.clone();
    let _ = writes.send(Write::Timeline(item.clone(), report));
    drop(writes);
    let _ = writer.await;
    Ok((report, item))
}

/// A write to Plex, queued rather than awaited: the event loop is the only thing
/// reading mpv's socket, and mpv stalls once that socket fills up.
enum Write {
    Timeline(Item, Report),
    Streams(Change),
}

/// One task drains the queue in order. Two timeline posts that crossed would leave
/// Plex holding the older position.
fn spawn_writes(server: Server) -> (mpsc::UnboundedSender<Write>, JoinHandle<()>) {
    let (tx, mut rx) = mpsc::unbounded_channel::<Write>();
    let task = tokio::spawn(async move {
        while let Some(write) = rx.recv().await {
            let failed = match &write {
                Write::Timeline(item, report) => timeline::post(&server, item, *report)
                    .await
                    .err()
                    .map(|e| format!("timeline post failed: {e:#}")),
                Write::Streams(change) => server
                    .select_streams(
                        &change.part_id,
                        change.audio_stream_id.as_deref(),
                        change.subtitle_stream_id.as_deref(),
                    )
                    .await
                    .err()
                    .map(|e| format!("could not save the track choice: {e:#}")),
            };
            if let Some(message) = failed {
                tracing::warn!("{message}");
            }
        }
    });
    (tx, task)
}

#[cfg(test)]
mod tests {

    /// The difference between "you quit mpv" and "something is wrong", which decides
    /// whether the user gets told about it.
    #[test]
    fn a_player_that_has_quit_is_told_apart_from_a_real_failure() {
        let pipe = anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::BrokenPipe));
        assert!(gone(&pipe));

        let refused =
            anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        assert!(!gone(&refused));

        assert!(!gone(&anyhow::anyhow!("nothing to do with io")));
    }
    use super::*;

    fn stub_server(mock: &MockServer) -> Server {
        Server::new(
            Http::new("plexmpv-test").expect("client"),
            mock.uri(),
            "token".into(),
        )
    }

    #[tokio::test]
    async fn queued_writes_go_out_in_order_and_are_all_finished_before_the_session_returns() {
        let mock = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/:/timeline"))
            // Slow enough that awaiting these in the event loop would stop it reading
            // mpv's socket for most of a second.
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(80)))
            .mount(&mock)
            .await;
        Mock::given(method("PUT"))
            .and(path("/library/parts/77"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&mock)
            .await;

        let (writes, writer) = spawn_writes(stub_server(&mock));
        let item = Item::new("20472".into(), "/library/metadata/20472".into());
        let queued = Instant::now();
        for time_ms in [1000, 2000] {
            let report = Report {
                state: State::Playing,
                time_ms,
                duration_ms: 9000,
            };
            writes
                .send(Write::Timeline(item.clone(), report))
                .expect("queued");
        }
        writes
            .send(Write::Streams(Change {
                part_id: "77".into(),
                audio_stream_id: Some("102".into()),
                subtitle_stream_id: None,
            }))
            .expect("queued");
        assert!(
            queued.elapsed() < Duration::from_millis(50),
            "queueing must not wait on the network"
        );

        drop(writes);
        writer.await.expect("the writer finishes the queue");

        let sent: Vec<String> = mock
            .received_requests()
            .await
            .expect("recorded")
            .iter()
            .map(|r| {
                format!(
                    "{} {}?{}",
                    r.method,
                    r.url.path(),
                    r.url.query().unwrap_or("")
                )
            })
            .collect();
        assert_eq!(
            sent.len(),
            3,
            "nothing was dropped on the way out: {sent:?}"
        );
        assert!(sent[0].contains("time=1000"), "{:?}", sent[0]);
        assert!(
            sent[1].contains("time=2000"),
            "the later position must not overtake the earlier one: {:?}",
            sent[1]
        );
        assert!(sent[2].contains("audioStreamID=102"), "{:?}", sent[2]);
    }

    #[tokio::test]
    async fn a_write_plex_rejects_does_not_stop_the_ones_behind_it() {
        let mock = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/:/timeline"))
            .respond_with(ResponseTemplate::new(500))
            .up_to_n_times(1)
            .mount(&mock)
            .await;
        Mock::given(method("GET"))
            .and(path("/:/timeline"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&mock)
            .await;

        let (writes, writer) = spawn_writes(stub_server(&mock));
        let item = Item::new("20472".into(), "/library/metadata/20472".into());
        for time_ms in [1000, 2000] {
            writes
                .send(Write::Timeline(
                    item.clone(),
                    Report {
                        state: State::Playing,
                        time_ms,
                        duration_ms: 9000,
                    },
                ))
                .expect("queued");
        }
        drop(writes);
        writer.await.expect("the writer survives a rejection");

        assert_eq!(
            mock.received_requests().await.expect("recorded").len(),
            2,
            "the stopped ping still has to get through after a failed heartbeat"
        );
    }

    fn tracks(audio: Option<i64>, subtitle: Subtitle) -> Tracks {
        Tracks {
            audio,
            subtitle,
            ids: StreamIds {
                audio: vec!["101".into(), "102".into()],
                subtitle: vec!["201".into(), "202".into()],
            },
        }
    }

    fn playing(tracks: Option<Tracks>) -> Entry {
        Entry {
            url: "http://server/part".into(),
            title: "Andor - s01e01".into(),
            item: Item::new("1".into(), "/library/metadata/1".into()),
            start_ms: 0,
            duration_ms: 1000,
            tracks,
            kind: Kind::Video,
            part_id: Some("77".into()),
        }
    }

    /// The first report is mpv confirming what it was handed, not the viewer choosing.
    fn settled(selection: &mut Selection) {
        assert_eq!(
            selection.on_event(mpv::Event::Aid(mpv::Track::Number(1))),
            None
        );
        assert_eq!(
            selection.on_event(mpv::Event::Sid(mpv::Track::Number(2))),
            None
        );
    }

    #[test]
    fn the_track_mpv_opens_on_is_not_written_back() {
        let entry = playing(Some(tracks(Some(1), Subtitle::Embedded(2))));
        let mut selection = Selection::new(&entry);

        settled(&mut selection);
        assert_eq!(
            selection.on_event(mpv::Event::Aid(mpv::Track::Number(1))),
            None,
            "and neither is mpv repeating itself"
        );
    }

    #[test]
    fn changing_the_audio_track_names_its_plex_stream() {
        let entry = playing(Some(tracks(Some(1), Subtitle::Embedded(2))));
        let mut selection = Selection::new(&entry);
        settled(&mut selection);

        assert_eq!(
            selection.on_event(mpv::Event::Aid(mpv::Track::Number(2))),
            Some(Change {
                part_id: "77".into(),
                audio_stream_id: Some("102".into()),
                subtitle_stream_id: None,
            }),
            "one kind at a time: the subtitle is not being changed here"
        );
    }

    #[test]
    fn turning_subtitles_off_is_stream_id_zero() {
        let entry = playing(Some(tracks(Some(1), Subtitle::Embedded(2))));
        let mut selection = Selection::new(&entry);
        settled(&mut selection);

        assert_eq!(
            selection.on_event(mpv::Event::Sid(mpv::Track::Off)),
            Some(Change {
                part_id: "77".into(),
                audio_stream_id: None,
                subtitle_stream_id: Some("0".into()),
            })
        );
    }

    #[test]
    fn a_track_numbered_past_the_file_is_left_alone() {
        let entry = playing(Some(tracks(Some(1), Subtitle::Embedded(2))));
        let mut selection = Selection::new(&entry);
        settled(&mut selection);

        assert_eq!(
            selection.on_event(mpv::Event::Sid(mpv::Track::Number(3))),
            None,
            "mpv numbers a sidecar after the embedded tracks, and we cannot name it"
        );
    }

    #[test]
    fn an_item_whose_streams_never_loaded_is_left_alone() {
        let entry = playing(None);
        let mut selection = Selection::new(&entry);

        assert_eq!(
            selection.on_event(mpv::Event::Aid(mpv::Track::Number(1))),
            None
        );
        assert_eq!(
            selection.on_event(mpv::Event::Aid(mpv::Track::Number(2))),
            None,
            "nothing was asked for, so there is nothing to compare against"
        );
    }

    #[test]
    fn nothing_is_written_back_without_a_part_to_write_it_to() {
        let mut entry = playing(Some(tracks(Some(1), Subtitle::Embedded(2))));
        entry.part_id = None;
        let mut selection = Selection::new(&entry);
        settled(&mut selection);

        assert_eq!(
            selection.on_event(mpv::Event::Aid(mpv::Track::Number(2))),
            None
        );
    }

    #[test]
    fn a_sidecar_subtitle_settles_on_whatever_mpv_picked() {
        let entry = playing(Some(tracks(
            Some(1),
            Subtitle::External("http://s/sub".into()),
        )));
        let mut selection = Selection::new(&entry);

        // We never said which number the sidecar would land on, so the first report
        // teaches us rather than counting as a change.
        assert_eq!(
            selection.on_event(mpv::Event::Sid(mpv::Track::Number(3))),
            None
        );
        assert_eq!(
            selection.on_event(mpv::Event::Sid(mpv::Track::Number(1))),
            Some(Change {
                part_id: "77".into(),
                audio_stream_id: None,
                subtitle_stream_id: Some("201".into()),
            }),
            "moving off it onto an embedded track is a real choice"
        );
    }

    fn identified(kind: i64, id: Option<&str>, key: Option<&str>) -> Stream {
        Stream {
            id: id.map(Into::into),
            ..stream(kind, false, key)
        }
    }

    #[test]
    fn only_the_tracks_inside_the_file_are_numbered() {
        let streams = vec![
            identified(1, Some("1"), None),
            identified(AUDIO, Some("101"), None),
            identified(AUDIO, Some("102"), None),
            identified(SUBTITLE, Some("201"), None),
            identified(SUBTITLE, Some("900"), Some("/library/streams/900")),
            identified(SUBTITLE, Some("202"), None),
        ];

        assert_eq!(ids(&streams, AUDIO), vec!["101", "102"]);
        assert_eq!(
            ids(&streams, SUBTITLE),
            vec!["201", "202"],
            "the sidecar is not a track in the file"
        );
    }

    #[test]
    fn a_stream_with_no_id_drops_the_whole_numbering() {
        let streams = vec![
            identified(AUDIO, Some("101"), None),
            identified(AUDIO, None, None),
        ];

        assert!(
            ids(&streams, AUDIO).is_empty(),
            "a gap would shift every position after it"
        );
    }

    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::plex::models::{Media, Part};
    use crate::plex::Http;

    fn at(base: Instant, secs: u64) -> Instant {
        base + Duration::from_secs(secs)
    }

    #[test]
    fn the_first_position_reports_immediately_so_plex_knows_playback_started() {
        let now = Instant::now();
        let mut reporter = Reporter::new(0, 0);

        let report = reporter.on_event(mpv::Event::TimePos(1.0), now);

        assert_eq!(
            report,
            Some(Report {
                state: State::Playing,
                time_ms: 1000,
                duration_ms: 0
            })
        );
    }

    #[test]
    fn positions_report_on_a_heartbeat_not_on_every_tick() {
        let base = Instant::now();
        let mut reporter = Reporter::new(0, 0);

        reporter.on_event(mpv::Event::TimePos(0.0), base);
        assert_eq!(
            reporter.on_event(mpv::Event::TimePos(1.0), at(base, 1)),
            None
        );
        assert_eq!(
            reporter.on_event(mpv::Event::TimePos(5.0), at(base, 5)),
            None
        );

        let report = reporter.on_event(mpv::Event::TimePos(10.0), at(base, 10));
        assert_eq!(report.map(|r| r.time_ms), Some(10_000));

        assert_eq!(
            reporter.on_event(mpv::Event::TimePos(11.0), at(base, 11)),
            None,
            "the heartbeat should restart after a post"
        );
    }

    #[test]
    fn pausing_and_resuming_report_immediately() {
        let base = Instant::now();
        let mut reporter = Reporter::new(0, 0);
        reporter.on_event(mpv::Event::TimePos(30.0), base);

        let paused = reporter.on_event(mpv::Event::Pause(true), at(base, 1));
        assert_eq!(paused.map(|r| r.state), Some(State::Paused));

        let resumed = reporter.on_event(mpv::Event::Pause(false), at(base, 2));
        assert_eq!(resumed.map(|r| r.state), Some(State::Playing));
    }

    #[test]
    fn a_repeated_pause_state_is_not_reported_twice() {
        let base = Instant::now();
        let mut reporter = Reporter::new(0, 0);

        // mpv sends the current value as soon as the property is observed.
        assert_eq!(reporter.on_event(mpv::Event::Pause(false), base), None);

        reporter.on_event(mpv::Event::Pause(true), base);
        assert_eq!(reporter.on_event(mpv::Event::Pause(true), base), None);
    }

    #[test]
    fn nothing_is_reported_while_paused_even_as_time_arrives() {
        let base = Instant::now();
        let mut reporter = Reporter::new(0, 0);
        reporter.on_event(mpv::Event::TimePos(0.0), base);
        reporter.on_event(mpv::Event::Pause(true), base);

        assert_eq!(
            reporter.on_event(mpv::Event::TimePos(60.0), at(base, 60)),
            None
        );
        assert_eq!(reporter.position_ms(), 60_000, "position still tracks");
    }

    #[test]
    fn a_seek_reports_at_once_and_keeps_the_current_state() {
        let base = Instant::now();
        let mut reporter = Reporter::new(0, 0);
        reporter.on_event(mpv::Event::TimePos(5.0), base);

        let seeked = reporter.on_event(mpv::Event::TimePos(600.0), at(base, 1));
        assert_eq!(seeked, None, "a bare position update is still throttled");

        let report = reporter.on_event(mpv::Event::Seek, at(base, 1));
        assert_eq!(report.map(|r| r.time_ms), Some(600_000));

        reporter.on_event(mpv::Event::Pause(true), at(base, 2));
        let while_paused = reporter.on_event(mpv::Event::Seek, at(base, 3));
        assert_eq!(while_paused.map(|r| r.state), Some(State::Paused));
    }

    #[test]
    fn duration_is_learned_from_mpv_without_reporting() {
        let now = Instant::now();
        let mut reporter = Reporter::new(0, 0);

        assert_eq!(reporter.on_event(mpv::Event::Duration(2700.0), now), None);
        assert_eq!(reporter.duration_ms(), 2_700_000);

        let report = reporter.on_event(mpv::Event::TimePos(10.0), now);
        assert_eq!(report.map(|r| r.duration_ms), Some(2_700_000));
    }

    #[test]
    fn resuming_starts_from_the_saved_offset_rather_than_zero() {
        let reporter = Reporter::new(1_350_000, 2_700_000);

        assert_eq!(
            reporter.stopped(),
            Report {
                state: State::Stopped,
                time_ms: 1_350_000,
                duration_ms: 2_700_000
            },
            "quitting before mpv reports anything must not rewind the item"
        );
    }

    fn test_server() -> Server {
        Server::new(
            Http::new("plexmpv-test").expect("client"),
            "http://server:32400".into(),
            "token".into(),
        )
    }

    fn episode(rating_key: &str, index: i64) -> Metadata {
        Metadata {
            rating_key: Some(rating_key.into()),
            key: Some(format!("/library/metadata/{rating_key}")),
            kind: Some("episode".into()),
            title: Some(format!("Episode {index}")),
            index: Some(index),
            media: vec![Media {
                part: vec![Part {
                    key: Some(format!("/library/parts/{rating_key}/file.mkv")),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn entry(rating_key: &str) -> Entry {
        Entry::from_metadata(&test_server(), &episode(rating_key, 1)).expect("playable")
    }

    fn keys(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|e| e.item.rating_key.as_str()).collect()
    }

    fn stream(kind: i64, selected: bool, key: Option<&str>) -> Stream {
        Stream {
            stream_type: Some(kind),
            selected: selected.then_some(true),
            key: key.map(Into::into),
            ..Default::default()
        }
    }

    fn part(streams: Vec<Stream>) -> Part {
        Part {
            key: Some("/library/parts/1/file.mkv".into()),
            stream: streams,
            ..Default::default()
        }
    }

    #[test]
    fn plex_stream_ids_become_the_positions_mpv_counts_in() {
        // The layout of a real episode: one video, two audio, several subtitles, with
        // the second audio and the second subtitle chosen.
        let part = part(vec![
            stream(1, false, None),
            stream(AUDIO, false, None),
            stream(AUDIO, true, None),
            stream(SUBTITLE, false, None),
            stream(SUBTITLE, true, None),
            stream(SUBTITLE, false, None),
        ]);

        let tracks = Tracks::from_part(&test_server(), &part).expect("streams are present");

        assert_eq!(tracks.audio, Some(2), "counted among audio tracks alone");
        assert_eq!(tracks.subtitle, Subtitle::Embedded(2));
        assert_eq!(tracks.audio_arg(), "2");
        assert_eq!(tracks.subtitle_arg(), "2");
    }

    #[test]
    fn nothing_chosen_in_plex_means_subtitles_stay_off() {
        let part = part(vec![
            stream(AUDIO, true, None),
            stream(SUBTITLE, false, None),
        ]);

        let tracks = Tracks::from_part(&test_server(), &part).expect("streams are present");

        assert_eq!(tracks.subtitle, Subtitle::Off);
        assert_eq!(tracks.subtitle_arg(), "no");
        assert_eq!(tracks.sub_file(), None);
    }

    #[test]
    fn a_sidecar_subtitle_is_fetched_rather_than_counted() {
        let part = part(vec![
            stream(AUDIO, true, None),
            stream(SUBTITLE, false, None),
            stream(SUBTITLE, true, Some("/library/streams/77")),
        ]);

        let tracks = Tracks::from_part(&test_server(), &part).expect("streams are present");

        // No token in the url: mpv carries it as a header, which covers the sidecar
        // fetch as much as it covers the media itself.
        assert_eq!(
            tracks.sub_file(),
            Some("http://server:32400/library/streams/77")
        );
        assert_eq!(
            tracks.subtitle_arg(),
            "auto",
            "mpv selects a sidecar it was handed, and it is not a track in the file"
        );
    }

    #[test]
    fn sidecars_do_not_shift_the_index_of_an_embedded_subtitle() {
        let part = part(vec![
            stream(AUDIO, true, None),
            stream(SUBTITLE, false, Some("/library/streams/77")),
            stream(SUBTITLE, true, None),
        ]);

        let tracks = Tracks::from_part(&test_server(), &part).expect("streams are present");

        assert_eq!(
            tracks.subtitle,
            Subtitle::Embedded(1),
            "the sidecar is not in the file, so mpv does not count it"
        );
    }

    #[test]
    fn a_listing_without_streams_leaves_mpv_to_its_own_defaults() {
        assert_eq!(Tracks::from_part(&test_server(), &part(vec![])), None);
    }

    fn track(rating_key: &str, index: i64) -> Metadata {
        Metadata {
            rating_key: Some(rating_key.into()),
            key: Some(format!("/library/metadata/{rating_key}")),
            kind: Some("track".into()),
            title: Some(format!("Track {index}")),
            index: Some(index),
            parent_rating_key: Some("500".into()),
            media: vec![Media {
                part: vec![Part {
                    key: Some(format!("/library/parts/{rating_key}/file.flac")),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn an_album_is_split_around_the_track_already_playing_just_as_a_season_is() {
        let album: Vec<_> = (1..=4).map(|i| track(&(200 + i).to_string(), i)).collect();

        let (before, after) = arrange(&test_server(), &album, "202").expect("on this album");

        assert_eq!(keys(&before), ["201"]);
        assert_eq!(keys(&after), ["203", "204"]);
    }

    #[test]
    fn a_track_is_music_and_an_episode_is_not() {
        assert_eq!(Kind::of(&track("201", 1)), Kind::Music);
        assert_eq!(Kind::of(&episode("101", 1)), Kind::Video);
    }

    /// The whole container counts as music, so picking an album plays it as one.
    #[test]
    fn everything_under_an_artist_counts_as_music() {
        for kind in ["track", "album", "artist"] {
            let mut item = track("201", 1);
            item.kind = Some(kind.into());
            assert_eq!(Kind::of(&item), Kind::Music, "{kind}");
        }
    }

    #[test]
    fn a_queued_track_carries_music_with_it_so_mpv_is_launched_for_music() {
        let entry = Entry::from_metadata(&test_server(), &track("201", 1)).expect("playable");
        assert_eq!(entry.kind, Kind::Music);
    }

    #[test]
    fn plex_is_told_music_is_music_so_it_scrobbles_to_the_right_place() {
        assert_eq!(Kind::Music.as_plex(), "music");
        assert_eq!(Kind::Video.as_plex(), "video");
    }

    #[test]
    fn a_season_is_split_around_the_episode_already_playing() {
        let season: Vec<_> = (1..=4)
            .map(|i| episode(&(100 + i).to_string(), i))
            .collect();

        let (before, after) = arrange(&test_server(), &season, "103").expect("in this season");

        assert_eq!(keys(&before), ["101", "102"]);
        assert_eq!(keys(&after), ["104"]);
    }

    #[test]
    fn an_episode_from_another_season_does_not_get_a_playlist() {
        let season = vec![episode("101", 1), episode("102", 2)];

        assert_eq!(
            arrange(&test_server(), &season, "999"),
            None,
            "better to play the one file we know about than to build the wrong playlist"
        );
    }

    #[test]
    fn episodes_with_no_file_are_left_out_of_the_playlist() {
        let mut missing = episode("101", 1);
        missing.media.clear();
        let season = vec![missing, episode("102", 2), episode("103", 3)];

        let (before, after) = arrange(&test_server(), &season, "102").expect("in this season");

        assert!(before.is_empty(), "the unplayable episode is skipped");
        assert_eq!(keys(&after), ["103"]);
    }

    #[test]
    fn only_a_real_move_closes_off_the_previous_episode() {
        let mut playlist = Playlist::new(entry("101"), None);
        playlist.entries.push(entry("102"));

        assert_eq!(
            playlist.move_to(0),
            None,
            "mpv repeats the current position when the property is first observed"
        );

        let previous = playlist.move_to(1).expect("a real change");
        assert_eq!(previous.item.rating_key, "101");
        assert_eq!(playlist.current().item.rating_key, "102");
    }

    #[test]
    fn the_end_of_the_playlist_is_an_exit_rather_than_an_episode_change() {
        let mut playlist = Playlist::new(entry("101"), None);

        // mpv reports -1 once nothing is playing, and never an index past the end.
        assert_eq!(playlist.move_to(-1), None);
        assert_eq!(playlist.move_to(7), None);
        assert_eq!(playlist.current().item.rating_key, "101");
    }

    #[tokio::test]
    async fn the_finale_rolls_into_the_first_episode_of_the_next_season() {
        let plex = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/metadata/10135/children"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": { "Metadata": [
                    { "ratingKey": "300", "type": "season", "index": 1 },
                    { "ratingKey": "301", "type": "season", "index": 2 },
                ]}
            })))
            .mount(&plex)
            .await;
        Mock::given(method("GET"))
            .and(path("/library/metadata/301/children"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": { "Metadata": [{
                    "ratingKey": "401",
                    "type": "episode",
                    "title": "Episode 1",
                    "index": 1,
                    "Media": [{ "Part": [{ "key": "/library/parts/401/file.mkv" }] }],
                }]}
            })))
            .mount(&plex)
            .await;

        let server = Server::new(
            Http::new("plexmpv-test").expect("client"),
            plex.uri(),
            "token".into(),
        );

        let opener = next_season_opener(&server, "10135", 1)
            .await
            .expect("season two exists");
        assert_eq!(opener.item.rating_key, "401");

        assert!(
            next_season_opener(&server, "10135", 2).await.is_none(),
            "the last season has nothing to roll into"
        );
    }

    #[test]
    fn nonsense_times_from_mpv_become_zero_rather_than_garbage() {
        assert_eq!(to_ms(-1.0), 0);
        assert_eq!(to_ms(f64::NAN), 0);
        assert_eq!(to_ms(f64::INFINITY), 0);
        assert_eq!(to_ms(1.5), 1500);
    }
}
