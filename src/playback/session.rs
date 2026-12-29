use std::collections::VecDeque;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::json;
use tokio::sync::{mpsc, oneshot};
use tokio::task::{JoinHandle, JoinSet};

use crate::event::{Epoch, Msg, Playback};
use crate::media::progress::{Playing, Report};
use crate::media::{Follow, Method, Track};
use crate::mpv::{self, Ipc, Mpv};

use super::{
    spawn_writes, Action, Entry, Playlist, Reporter, Request, Segment, Selection, Skip, Skipper,
    Sought, Write,
};
use crate::quality::Quality;
use crate::server::Server;

use super::chapters::with_segments;
use super::entry::{with_markers, with_tracks};
use super::playlist::follow_up;
use super::report::to_ms;

const NOTICE_MS: i64 = 3_000;

const CLOCK: Duration = Duration::from_secs(1);

const LAST_WORDS: Duration = Duration::from_millis(500);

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
    VolumeBy(i64),
    Mute(bool),
    ToggleMute,
    ToggleFullscreen,
    Screenshot,
    Say {
        text: String,
        ms: i64,
    },
    Add {
        ids: Vec<String>,
        next: bool,
    },
    SetStreams {
        audio: Option<String>,
        subtitle: Option<Pick>,
    },
}

pub use crate::media::Pick;

pub struct Handle {
    stop: Option<oneshot::Sender<()>>,
    commands: mpsc::UnboundedSender<Command>,
    join: JoinHandle<()>,
}

impl Handle {
    pub fn command(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    pub async fn shutdown(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        let _ = self.join.await;
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct How {
    pub mpv: crate::mpv::Settings,
    pub skip: Skip,
    pub quality: Quality,
}

pub fn play(
    server: Server,
    how: How,
    request: Request,
    tx: mpsc::Sender<Msg>,
    epoch: Epoch,
) -> Handle {
    let (stop_tx, stop_rx) = oneshot::channel();
    let (command_tx, command_rx) = mpsc::unbounded_channel();
    let join = tokio::spawn(async move {
        let mut ties = Ties {
            tx: tx.clone(),
            epoch,
            stop: stop_rx,
            commands: command_rx,
        };
        let (report, item) = match session(server, how, request, &mut ties).await {
            Ok(Some(finished)) => finished,
            Ok(None) => return,
            Err(e) => {
                let _ = tx
                    .send(Msg::Playback(epoch, Playback::Failed(format!("{e:#}"))))
                    .await;
                return;
            }
        };
        let _ = tx
            .send(Msg::Playback(
                epoch,
                Playback::Ended {
                    id: item.id,
                    position_ms: report.time_ms,
                    duration_ms: report.duration_ms,
                },
            ))
            .await;
    });

    Handle {
        stop: Some(stop_tx),
        commands: command_tx,
        join,
    }
}

/// What joins a session to the `App` that started it.
struct Ties {
    tx: mpsc::Sender<Msg>,
    epoch: Epoch,
    stop: oneshot::Receiver<()>,
    commands: mpsc::UnboundedReceiver<Command>,
}

impl Ties {
    async fn say(&self, playback: Playback) {
        let _ = self.tx.send(Msg::Playback(self.epoch, playback)).await;
    }
}

async fn obey(ipc: &mut Ipc, command: Command, current: &Entry) {
    let result = match &command {
        Command::Play => ipc.set_pause(false).await,
        Command::Pause => ipc.set_pause(true).await,
        Command::TogglePause => ipc.send(json!(["cycle", "pause"])).await,
        Command::SeekTo(ms) => ipc.seek_to(*ms as f64 / 1000.0).await,
        Command::SeekBy(ms) => ipc.seek_by(*ms as f64 / 1000.0).await,
        Command::Next => ipc.playlist_next().await,
        Command::Previous => ipc.playlist_prev().await,
        Command::Volume(percent) => ipc.set_volume(*percent).await,
        Command::VolumeBy(points) => ipc.send(json!(["add", "volume", points])).await,
        Command::Mute(muted) => ipc.send(json!(["set_property", "mute", muted])).await,
        Command::ToggleMute => ipc.send(json!(["cycle", "mute"])).await,
        Command::ToggleFullscreen => ipc.send(json!(["cycle", "fullscreen"])).await,
        Command::Screenshot => ipc.send(json!(["screenshot"])).await,
        Command::Say { text, ms } => ipc.show_text(text, *ms).await,
        Command::Add { .. } => Ok(()),
        Command::SetStreams { audio, subtitle } => {
            if converted(current) {
                tracing::info!("cannot change tracks: the stream is not the file as it stands");
                return;
            }
            let Some(tracks) = &current.tracks else {
                tracing::info!("cannot change tracks: this file's are not known");
                return;
            };
            let mut result = Ok(());
            if let Some(id) = audio {
                result = match tracks.number(Track::Audio, id) {
                    Some(n) => ipc.set_audio(n).await,
                    None => {
                        tracing::info!("no audio track {id} in this file");
                        Ok(())
                    }
                };
            }
            if let (Ok(()), Some(subtitle)) = (&result, subtitle) {
                result = match subtitle {
                    Pick::Off => ipc.set_subtitle(0).await,
                    Pick::Stream(id) => match tracks.number(Track::Subtitle, id) {
                        Some(n) => ipc.set_subtitle(n).await,
                        None => {
                            tracing::info!("no subtitle track {id} in this file");
                            Ok(())
                        }
                    },
                };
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
    how: How,
    request: Request,
    ties: &mut Ties,
) -> Result<Option<(Report, Playing)>> {
    let Request { mut entry, follow } = request;
    tokio::select! {
        _ = &mut ties.stop => return Ok(None),
        settled = settle(&server, how.quality, &mut entry) => settled?,
    }
    entry.log_how();
    let open = entry
        .opened()
        .context("the server settled nothing to open")?;
    let spawned = tokio::select! {
        _ = &mut ties.stop => Ok(None),
        spawned = Mpv::spawn(&how.mpv, open) => spawned.map(Some),
    };
    let (mpv, ipc, id) = match spawned {
        Ok(Some(running)) => running,
        unopened => {
            // mpv may already have fetched the stream, and with no play reported there is
            // no stopped report to end a conversion by.
            if let Some(session) = entry.playable.as_ref().and_then(|p| p.session.as_ref()) {
                if let Err(e) = server.abandon(session).await {
                    tracing::warn!("could not stop converting {}: {e:#}", entry.title);
                }
            }
            return unopened.map(|_| None);
        }
    };

    entry.mpv_id = Some(id);
    Ok(Some(
        watch(server, how, entry, follow, (mpv, ipc), ties).await,
    ))
}

async fn watch(
    server: Server,
    how: How,
    entry: Entry,
    follow: Option<Follow>,
    (mut mpv, mut ipc): (Mpv, Ipc),
    ties: &mut Ties,
) -> (Report, Playing) {
    let (writes, writer) = spawn_writes(server.clone());
    let heartbeat = server.heartbeat();
    let mut reporter = Reporter::new(entry.start_ms, entry.duration_ms, heartbeat);
    let mut skipper = Skipper::new(entry.segments.clone(), how.skip);
    let mut playlist = Playlist::new(entry, how.quality);
    ties.say(playlist.started()).await;

    let mut selection = Selection::new(playlist.current());
    let mut sought = Sought::default();
    // Fails only once mpv is gone, which the loop finds out for itself.
    if let Err(e) = ipc.observe().await {
        tracing::debug!("mpv closed before it could be followed: {e:#}");
    }

    let mut lookups: JoinSet<(String, Vec<Segment>)> = JoinSet::new();
    let mut filler = JoinSet::new();
    let (tx, mut steps) = mpsc::channel(1);
    match follow {
        Some(follow) => {
            let playing = playlist.current().item.id.clone();
            filler.spawn(follow_up(server.clone(), follow, playing, how.quality, tx));
        }
        // What is left open is waited on.
        None => drop(tx),
    }
    // Until mpv has begun its first file it takes whatever is first in its playlist, so a
    // file put in ahead of it would be played instead.
    let mut begun = false;
    let mut loaded = false;
    let mut filling = true;
    let mut waiting = VecDeque::new();

    let mut clock = tokio::time::interval(CLOCK);
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let mut exited = None;
    let mut failed = false;

    loop {
        let event = tokio::select! {
            event = heard(&mut ipc, &mut mpv, &mut exited) => match event {
                Some(event) => event,
                None => break,
            },
            _ = &mut ties.stop => break,
            _ = clock.tick() => {
                if let Some(report) = reporter.tick(Instant::now()) {
                    let item = reported(&playlist.current().item, &selection);
                    let _ = writes.send(Write::Timeline(item, report));
                }
                continue;
            }
            step = steps.recv(), if begun && filling => {
                filling = match step {
                    Some(step) => playlist.take(&mut ipc, step).await,
                    None => false,
                };
                if !filling {
                    playlist.place();
                    ties.say(Playback::Queued(playlist.queued())).await;
                }
                continue;
            }
            Some(Ok((id, segments))) = lookups.join_next() => {
                if playlist.learn(&id, &segments) {
                    skipper = Skipper::new(segments, how.skip);
                    if loaded {
                        mark_chapters(&mut ipc, playlist.current(), &reporter).await;
                    }
                }
                continue;
            }
            Some(command) = next_command(&mut ties.commands, &mut waiting, filling) => {
                match command {
                    Command::Add { ids, next } => playlist.add(&server, &mut ipc, ids, next).await,
                    Command::SetStreams { audio, subtitle } if converted(playlist.current()) => {
                        let current = playlist.current();
                        let Some(tracks) = &current.tracks else {
                            tracing::info!("cannot change tracks: this file's are not known");
                            continue;
                        };
                        let wanted = tracks.picking(audio.as_deref(), subtitle.as_ref());
                        if wanted == *tracks {
                            continue;
                        }
                        let at_ms = reporter.position_ms();
                        if playlist.retrack(&server, &mut ipc, wanted, at_ms).await {
                            selection = Selection::new(playlist.current());
                        }
                    }
                    command => obey(&mut ipc, command, playlist.current()).await,
                }
                continue;
            }
        };

        if let mpv::Event::Failed(why) = &event {
            tracing::warn!("could not play {}: {why}", playlist.current().title);
            failed = true;
            continue;
        }

        // Queued behind the reports, so the server hears the play before the play is over.
        if let mpv::Event::Ended = event {
            let _ = writes.send(Write::Finished(playlist.current().item.id.clone()));
            continue;
        }

        if let mpv::Event::Began(id) = event {
            begun = true;
            loaded = false;
            let Some(previous) = playlist.move_to(id) else {
                continue;
            };

            // Each entry is its own item to the server, so the outgoing one has to be
            // closed off before the next starts reporting.
            let report = reporter.stopped();
            let _ = writes.send(Write::Timeline(
                reported(&previous.item, &selection),
                report,
            ));
            ties.say(Playback::Advanced {
                id: previous.item.id,
                position_ms: report.time_ms,
                duration_ms: report.duration_ms,
            })
            .await;

            if skipper.offering(Instant::now()) {
                let _ = ipc.show_text("", 1).await;
            }
            let current = playlist.current();
            if current.segments.is_empty() {
                let (server, mut entry) = (server.clone(), current.clone());
                lookups.spawn(async move {
                    with_markers(&server, &mut entry).await;
                    (entry.item.id, entry.segments)
                });
            }
            reporter = reporter.followed_by(current.start_ms, current.duration_ms);
            skipper = Skipper::new(current.segments.clone(), how.skip);
            selection = Selection::new(current);
            current.log_how();
            ties.say(playlist.started()).await;
            continue;
        }

        if let Some(change) = selection.on_event(event.clone()) {
            let _ = writes.send(Write::Streams(change));
        }

        if let mpv::Event::Loaded = event {
            sought.loaded();
            loaded = true;
            mark_chapters(&mut ipc, playlist.current(), &reporter).await;
        }
        if let mpv::Event::Seek = event {
            sought.from(reporter.position_ms());
        }
        if let mpv::Event::TimePos(secs) = event {
            // The reporter still holds the position before this one.
            let position_ms = to_ms(secs);
            let moved = sought.moved(position_ms);
            match skipper.at(position_ms, moved, Instant::now()) {
                Some(Action::Skip { stretch, to_ms }) => {
                    let noun = stretch.noun();
                    tracing::debug!(from_ms = position_ms, to_ms, noun, "skipping");
                    let _ = ipc.seek_to(to_ms as f64 / 1000.0).await;
                    let _ = ipc.show_text(&format!("Skipped {noun}"), NOTICE_MS).await;
                }
                Some(Action::Offer { stretch, left }) => {
                    let noun = stretch.noun();
                    let secs = left.as_millis().div_ceil(1000);
                    tracing::trace!(position_ms, noun, secs, "offering to skip");
                    let text = format!("Seek forward to skip {noun} ({secs})");
                    let _ = ipc.show_text(&text, left.as_millis() as i64).await;
                }
                Some(Action::Withdraw) => {
                    let _ = ipc.show_text("", 1).await;
                }
                None => {}
            }
        }

        if let Some(report) = reporter.on_event(event, Instant::now()) {
            let item = reported(&playlist.current().item, &selection);
            let _ = writes.send(Write::Timeline(item, report));
        }

        let _ = ties.tx.try_send(Msg::Playback(
            ties.epoch,
            Playback::Progress {
                position_ms: reporter.position_ms(),
                duration_ms: reporter.duration_ms(),
                paused: reporter.paused(),
            },
        ));
    }

    // mpv exits by itself once nothing it was handed will play, and that can reach this
    // loop before mpv's own word on which file it was.
    if let (Some(Some(code @ (2 | 3))), false) = (exited, failed) {
        tracing::warn!("mpv could not play what it was handed (exit code {code})");
    }

    mpv.quit().await;
    end_conversions(&server, &playlist).await;

    let report = reporter.stopped();
    let item = reported(&playlist.current().item, &selection);
    let _ = writes.send(Write::Timeline(item.clone(), report));
    drop(writes);
    let _ = writer.await;
    (report, item)
}

/// Where the intro and the rest begin and end, as chapters of the open file, which mpv keeps
/// only until it closes it. A file goes on playing and skipping the same without them.
async fn mark_chapters(ipc: &mut Ipc, entry: &Entry, reporter: &Reporter) {
    if entry.segments.is_empty() {
        return;
    }
    let marked = async {
        let native = ipc.chapters().await?;
        let merged = with_segments(&native, &entry.segments, reporter.duration_ms());
        match merged {
            Some(chapters) if !ipc.moved_on() => ipc.set_chapters(chapters).await,
            _ => Ok(()),
        }
    };
    if let Err(e) = marked.await {
        tracing::debug!("could not add chapters to {}: {e:#}", entry.title);
    }
}

/// Stepping past either end of mpv's playlist ends the play, and what is added goes after
/// what is there, so those wait until the playlist is filled.
async fn next_command(
    commands: &mut mpsc::UnboundedReceiver<Command>,
    waiting: &mut VecDeque<Command>,
    filling: bool,
) -> Option<Command> {
    if !filling && !waiting.is_empty() {
        return waiting.pop_front();
    }
    loop {
        let command = commands.recv().await?;
        match command {
            Command::Next | Command::Previous | Command::Add { .. } if filling => {
                waiting.push_back(command);
            }
            _ => return Some(command),
        }
    }
}

/// mpv says how a file ended just before it exits, and that can still be on its way once the
/// process is gone. A process that outlives it can hold the socket open, so this gives up.
async fn heard(
    ipc: &mut Ipc,
    mpv: &mut Mpv,
    exited: &mut Option<Option<i32>>,
) -> Option<mpv::Event> {
    if exited.is_none() {
        tokio::select! {
            event = ipc.next() => return event.ok().flatten(),
            code = mpv.wait() => *exited = Some(code.ok().flatten()),
        }
    }
    let last = tokio::time::timeout(LAST_WORDS, ipc.next()).await;
    last.ok()?.ok().flatten()
}

async fn settle(server: &Server, quality: Quality, entry: &mut Entry) -> Result<()> {
    with_tracks(server, entry).await;
    with_markers(server, entry).await;
    let playable = server.resolve(&entry.wanted(quality)).await?;
    entry.settle(playable);
    Ok(())
}

fn converted(entry: &Entry) -> bool {
    entry
        .playable
        .as_ref()
        .is_some_and(|playable| playable.method != Method::Direct)
}

fn reported(item: &Playing, selection: &Selection) -> Playing {
    Playing {
        picked: selection.picked(),
        ..item.clone()
    }
}

/// Every entry's session, not just the one that played: mpv was handed the whole queue and
/// may have opened several. The server stopping a session it does not hold is no failure.
async fn end_conversions(server: &Server, playlist: &Playlist) {
    for entry in playlist.entries() {
        let Some(session) = entry
            .playable
            .as_ref()
            .and_then(|playable| playable.session.as_ref())
        else {
            continue;
        };
        if let Err(e) = server.stop(session).await {
            tracing::warn!("could not stop converting {}: {e:#}", entry.title);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playback::markers::Stretch;
    use crate::playback::{fixtures, Subtitle};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn obeyed(command: Command, current: &Entry) -> Vec<String> {
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        let mut ipc = Ipc::new(ours);
        obey(&mut ipc, command, current).await;
        drop(ipc);
        let mut sent = String::new();
        tokio::io::AsyncReadExt::read_to_string(&mut tokio::io::BufReader::new(theirs), &mut sent)
            .await
            .expect("readable");
        sent.lines().map(str::to_string).collect()
    }

    #[tokio::test]
    async fn a_remotes_track_choice_is_made_in_mpvs_numbering() {
        let current = fixtures::playing(Some(fixtures::tracks(Some(1), Subtitle::Off)));
        let sent = obeyed(
            Command::SetStreams {
                audio: Some("102".into()),
                subtitle: Some(Pick::Stream("201".into())),
            },
            &current,
        )
        .await;
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert!(sent[0].contains(r#""aid",2"#), "{sent:?}");
        assert!(sent[1].contains(r#""sid",1"#), "{sent:?}");

        let sent = obeyed(
            Command::SetStreams {
                audio: None,
                subtitle: Some(Pick::Off),
            },
            &current,
        )
        .await;
        assert!(sent[0].contains(r#""sid",0"#), "{sent:?}");

        let sent = obeyed(
            Command::SetStreams {
                audio: Some("52722".into()),
                subtitle: None,
            },
            &current,
        )
        .await;
        assert_eq!(sent, Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_remotes_track_choice_is_not_guessed_at_in_a_conversion() {
        let mut current = fixtures::playing(Some(fixtures::tracks(Some(1), Subtitle::Off)));
        current.playable = Some(fixtures::conversion("abc"));
        let sent = obeyed(
            Command::SetStreams {
                audio: Some("102".into()),
                subtitle: None,
            },
            &current,
        )
        .await;
        assert_eq!(sent, Vec::<String>::new());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_ending_mpv_reported_before_it_exited_is_still_heard() {
        for _ in 0..20 {
            let (ours, mut theirs) = tokio::io::duplex(1024);
            let mut ipc = Ipc::new(ours);
            let mut mpv = Mpv::stand_in("true", &[]);
            mpv.wait().await.expect("exits");
            tokio::io::AsyncWriteExt::write_all(
                &mut theirs,
                b"{\"event\":\"end-file\",\"reason\":\"eof\"}\n",
            )
            .await
            .expect("written");

            let mut exited = None;
            let event = heard(&mut ipc, &mut mpv, &mut exited).await;
            assert_eq!(event, Some(mpv::Event::Ended));
        }

        let (ours, _theirs) = tokio::io::duplex(1024);
        let mut exited = None;
        let mut mpv = Mpv::stand_in("true", &[]);
        let event = heard(&mut Ipc::new(ours), &mut mpv, &mut exited).await;
        assert_eq!(event, None, "a socket left open is not waited on");
        assert_eq!(exited, Some(Some(0)));
    }

    struct Watched {
        events: mpsc::UnboundedSender<serde_json::Value>,
        asked: mpsc::UnboundedReceiver<serde_json::Value>,
        told: mpsc::Receiver<Msg>,
        stop: oneshot::Sender<()>,
        commands: mpsc::UnboundedSender<Command>,
        over: JoinHandle<(Report, Playing)>,
    }

    impl Watched {
        fn new(server: &Server, playing: &str, segments: Vec<Segment>) -> Self {
            let follow = Follow::Given {
                ids: ["a", "b", "c"].map(String::from).to_vec(),
                at: 1,
            };
            Self::following(server, playing, segments, Some(follow))
        }

        fn following(
            server: &Server,
            playing: &str,
            segments: Vec<Segment>,
            follow: Option<Follow>,
        ) -> Self {
            let (heard, asked) = mpsc::unbounded_channel();
            let (ipc, events, _) = fixtures::scripted(move |command| {
                let _ = heard.send(command.clone());
                "success"
            });
            let mut entry = fixtures::entry(playing);
            entry.settle(fixtures::conversion(playing));
            entry.mpv_id = Some(1);
            entry.segments = segments;
            let how = How {
                quality: "4 Mbps".parse().expect("a rung"),
                ..How::default()
            };
            let (tx, told) = mpsc::channel(64);
            let (stop, stop_rx) = oneshot::channel();
            let (commands, commands_rx) = mpsc::unbounded_channel();
            let mut ties = Ties {
                tx,
                epoch: Epoch::default(),
                stop: stop_rx,
                commands: commands_rx,
            };
            let (server, mpv) = (server.clone(), Mpv::stand_in("sleep", &["300"]));
            let over = tokio::spawn(async move {
                watch(server, how, entry, follow, (mpv, ipc), &mut ties).await
            });
            Self {
                events,
                asked,
                told,
                stop,
                commands,
                over,
            }
        }

        fn at(&self, secs: f64) {
            self.say(json!({ "event": "property-change", "id": 1, "data": secs }));
        }

        fn begin(&self, id: i64) {
            self.say(json!({ "event": "start-file", "playlist_entry_id": id }));
            self.say(json!({ "event": "file-loaded" }));
        }

        fn say(&self, event: serde_json::Value) {
            self.events.send(event).expect("mpv is listening");
        }

        async fn chapters(&mut self) -> serde_json::Value {
            loop {
                let command = self.asked_to("set_property").await;
                if command[1] == "chapter-list" {
                    break command[2].clone();
                }
            }
        }

        async fn asked_to(&mut self, name: &str) -> serde_json::Value {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let command = self.asked.recv().await.expect("still playing");
                    if command[0] == name {
                        break command;
                    }
                }
            })
            .await
            .unwrap_or_else(|_| panic!("mpv is never asked to {name}"))
        }

        async fn told(&mut self, wanted: impl Fn(&Playback) -> bool) -> Vec<Playback> {
            let mut told = Vec::new();
            tokio::time::timeout(Duration::from_secs(5), async {
                while let Some(Msg::Playback(_, playback)) = self.told.recv().await {
                    let done = wanted(&playback);
                    told.push(playback);
                    if done {
                        break;
                    }
                }
            })
            .await
            .expect("the app is told");
            told
        }
    }

    async fn a_b_c(delays: [u64; 3]) -> MockServer {
        let jellyfin = MockServer::start().await;
        let items = ["a", "b", "c"].map(|id| json!({ "Id": id, "Type": "Episode" }));
        Mock::given(path("/Items"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "Items": items })))
            .mount(&jellyfin)
            .await;
        for (id, delay) in ["a", "b", "c"].into_iter().zip(delays) {
            let answer = json!({
                "PlaySessionId": id,
                "MediaSources": [{ "Id": id, "TranscodingUrl": format!("/videos/{id}/master.m3u8") }],
            });
            Mock::given(path(format!("/Items/{id}/PlaybackInfo")))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(answer)
                        .set_delay(Duration::from_millis(delay)),
                )
                .mount(&jellyfin)
                .await;
        }
        jellyfin
    }

    const OPENING: Segment = Segment {
        stretch: Stretch::Intro,
        start_ms: 0,
        end_ms: 30_000,
    };

    #[tokio::test]
    async fn with_nothing_to_follow_a_step_does_not_wait_for_a_queue() {
        let jellyfin = MockServer::start().await;
        let server = fixtures::jellyfin_at(&jellyfin);
        let mut watched = Watched::following(&server, "b", Vec::new(), None);
        watched.begin(1);
        watched.commands.send(Command::Next).unwrap();
        watched.asked_to("playlist-next").await;
        watched.stop.send(()).unwrap();
        watched.over.await.unwrap();
    }

    #[tokio::test]
    async fn a_queue_still_being_built_holds_up_neither_the_prompt_nor_a_stop() {
        let jellyfin = a_b_c([300, 0, 60_000]).await;
        let server = fixtures::jellyfin_at(&jellyfin);
        let mut watched = Watched::new(&server, "b", vec![OPENING]);

        watched.begin(1);
        watched.at(0.1);
        let first = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let command = watched.asked.recv().await.expect("still playing");
                if command[0] == "show-text" || command[0] == "loadfile" {
                    break command;
                }
            }
        })
        .await
        .expect("something is asked");
        assert_eq!(first[0], "show-text", "{first}");

        watched.commands.send(Command::Next).unwrap();
        watched.commands.send(Command::Pause).unwrap();
        assert_eq!(watched.asked_to("set_property").await[1], "pause");
        assert_eq!(
            watched.asked_to("loadfile").await[3],
            0,
            "a goes ahead of b"
        );
        watched.at(1.0);
        let told = watched
            .told(|told| {
                matches!(
                    told,
                    Playback::Progress {
                        position_ms: 1_000,
                        ..
                    }
                )
            })
            .await;
        assert!(
            !told.iter().any(|t| matches!(t, Playback::Advanced { .. })),
            "b is still the one playing: {told:?}"
        );

        watched.stop.send(()).unwrap();
        let (report, item) = tokio::time::timeout(Duration::from_secs(2), watched.over)
            .await
            .expect("c is not waited for")
            .unwrap();
        assert_eq!((item.id.as_str(), report.time_ms), ("b", 1_000));
        while let Ok(command) = watched.asked.try_recv() {
            assert_ne!(command[0], "playlist-next", "there is nothing next yet");
        }
    }

    #[tokio::test]
    async fn chapters_are_added_to_every_file_that_opens_and_never_to_the_next_one() {
        let (heard, mut asked) = mpsc::unbounded_channel();
        let (mut ipc, events, _) = fixtures::scripted(move |command| {
            let _ = heard.send(command.clone());
            "success"
        });
        let mut entry = fixtures::entry("b");
        entry.segments = vec![OPENING];
        let reporter = Reporter::new(0, 0, Duration::from_secs(10));

        mark_chapters(&mut ipc, &entry, &reporter).await;
        assert_eq!(asked.recv().await.unwrap()[0], "get_property");
        assert_eq!(asked.recv().await.unwrap()[0], "set_property");

        events
            .send(json!({ "event": "start-file", "playlist_entry_id": 2 }))
            .unwrap();
        // The event is on its way before the list is asked for.
        while !ipc.moved_on() {
            mark_chapters(&mut ipc, &entry, &reporter).await;
        }
        while asked.try_recv().is_ok() {}
        mark_chapters(&mut ipc, &entry, &reporter).await;
        assert_eq!(asked.recv().await.unwrap()[0], "get_property");
        assert!(asked.try_recv().is_err(), "that list was the last file's");

        entry.segments.clear();
        mark_chapters(&mut ipc, &entry, &reporter).await;
        assert!(asked.try_recv().is_err(), "nothing to add, nothing asked");
    }

    #[tokio::test]
    async fn a_player_that_will_not_list_its_chapters_is_not_written_to() {
        let (heard, mut asked) = mpsc::unbounded_channel();
        let (mut ipc, _, _) = fixtures::scripted(move |command| {
            let _ = heard.send(command.clone());
            "property unavailable"
        });
        let mut entry = fixtures::entry("b");
        entry.segments = vec![OPENING];
        let reporter = Reporter::new(0, 0, Duration::from_secs(10));
        mark_chapters(&mut ipc, &entry, &reporter).await;
        assert_eq!(asked.recv().await.unwrap()[0], "get_property");
        assert!(asked.try_recv().is_err());
    }

    #[tokio::test]
    async fn markers_that_come_late_are_offered_from_where_the_viewer_is() {
        let jellyfin = a_b_c([0; 3]).await;
        Mock::given(path("/MediaSegments/c"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "Items": [
                        { "Type": "Intro", "StartTicks": 0, "EndTicks": 300_000_000 },
                    ] }))
                    .set_delay(Duration::from_millis(300)),
            )
            .mount(&jellyfin)
            .await;
        let server = fixtures::jellyfin_at(&jellyfin);
        let mut watched = Watched::new(&server, "b", Vec::new());

        watched.begin(1);
        watched.commands.send(Command::Next).unwrap();
        watched.asked_to("playlist-next").await;
        watched.begin(3);
        watched.at(0.1);
        let told = watched
            .told(|told| {
                matches!(
                    told,
                    Playback::Progress {
                        position_ms: 100,
                        ..
                    }
                )
            })
            .await;
        assert!(
            told.iter()
                .any(|told| matches!(told, Playback::Started { id, .. } if id == "c")),
            "{told:?}"
        );
        let chapters = json!([
            { "time": 0.0, "title": "Intro" },
            { "time": 30.0, "title": "End Intro" },
        ]);
        assert_eq!(watched.chapters().await, chapters);
        for tenth in 2..50 {
            watched.at(f64::from(tenth) / 10.0);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(watched.asked_to("show-text").await[1]
            .as_str()
            .unwrap()
            .contains("skip intro"));
        watched.stop.send(()).unwrap();
        watched.over.await.unwrap();
    }

    fn starting(server: &Server, binary: &str, quality: &str) -> (Handle, mpsc::Receiver<Msg>) {
        let how = How {
            mpv: mpv::Settings {
                binary: binary.into(),
                args: Vec::new(),
            },
            quality: quality.parse().expect("a rung"),
            ..How::default()
        };
        let request = Request {
            entry: fixtures::playing(Some(fixtures::tracks(None, Subtitle::Off))),
            follow: None,
        };
        let (tx, rx) = mpsc::channel(8);
        (play(server.clone(), how, request, tx, Epoch::default()), rx)
    }

    #[tokio::test]
    async fn stopping_does_not_wait_for_a_server_that_has_not_answered() {
        let plex = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(20)))
            .mount(&plex)
            .await;
        let server = fixtures::stub_server(&plex);
        let (handle, mut rx) = starting(&server, "shelfmpv-no-such-player", "original");
        while plex
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        tokio::time::timeout(Duration::from_secs(2), handle.shutdown())
            .await
            .expect("the lookup is dropped");
        assert!(
            rx.recv().await.is_none(),
            "nothing played, so nothing ended"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stopping_before_mpv_is_ready_ends_it_and_its_conversion() {
        use std::os::unix::fs::PermissionsExt;

        let plex = MockServer::start().await;
        Mock::given(path("/video/:/transcode/universal/stop"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&plex)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (script, pid) = (dir.path().join("mpv"), dir.path().join("pid"));
        std::fs::write(
            &script,
            format!("#!/bin/sh\necho $$ > {}\nexec sleep 300\n", pid.display()),
        )
        .expect("script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).expect("chmod");

        let server = fixtures::stub_server(&plex);
        let (handle, mut rx) = starting(&server, script.to_str().unwrap(), "4 Mbps");
        let child = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match std::fs::read_to_string(&pid) {
                    Ok(pid) if pid.ends_with('\n') => break pid.trim().to_string(),
                    _ => tokio::time::sleep(Duration::from_millis(5)).await,
                }
            }
        })
        .await
        .expect("the player starts");

        tokio::time::timeout(Duration::from_secs(2), handle.shutdown())
            .await
            .expect("the connection is not waited out");
        assert!(
            rx.recv().await.is_none(),
            "nothing played, so nothing ended"
        );
        tokio::time::timeout(Duration::from_secs(2), async {
            while std::process::Command::new("sh")
                .args(["-c", &format!("kill -0 {child}")])
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("no player is left behind");
    }

    #[tokio::test]
    async fn every_conversion_handed_to_mpv_is_stopped_when_playback_ends() {
        let plex = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/video/:/transcode/universal/stop"))
            .respond_with(ResponseTemplate::new(200))
            .expect(2)
            .mount(&plex)
            .await;

        let server = fixtures::stub_server(&plex);
        let mut converted = fixtures::playing(None);
        converted.playable = Some(fixtures::conversion("first"));
        let mut also = fixtures::playing(None);
        also.playable = Some(fixtures::conversion("second"));
        let direct = fixtures::playing(None);

        let mut playlist = Playlist::new(converted, Quality::Original);
        playlist.push_for_test(also);
        playlist.push_for_test(direct);

        end_conversions(&server, &playlist).await;

        let stopped: Vec<String> = plex
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .filter_map(|request| {
                request
                    .url
                    .query_pairs()
                    .find(|(key, _)| key == "session")
                    .map(|(_, value)| value.to_string())
            })
            .collect();
        assert_eq!(stopped, ["first", "second"]);
    }
}
