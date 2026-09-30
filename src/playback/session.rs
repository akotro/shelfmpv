//! The live mpv session: start it, obey remote commands, report as it goes.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::json;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::event::{Epoch, Msg, Playback};
use crate::media::progress::{Playing, Report};
use crate::media::{Method, Track};
use crate::mpv::{self, Ipc, Mpv};

use super::{
    spawn_writes, Action, Entry, Playlist, Reporter, Request, Selection, Skip, Skipper, Sought,
    Write,
};
use crate::quality::Quality;
use crate::server::Server;

use super::entry::{with_markers, with_tracks};
use super::report::to_ms;

/// How long an intro notice sits on mpv's OSD.
const NOTICE_MS: i64 = 3_000;

/// How often a quiet session asks whether a report is due. Well under any heartbeat, so a
/// paused play keeps the pace a playing one does.
const CLOCK: Duration = Duration::from_secs(1);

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
    /// Up or down by this many points.
    VolumeBy(i64),
    Mute(bool),
    ToggleMute,
    ToggleFullscreen,
    Screenshot,
    /// Put a message from the controller on the screen, for this long.
    Say {
        text: String,
        ms: i64,
    },
    /// Put these in the playlist: straight after what is playing, or at the end.
    Add {
        ids: Vec<String>,
        next: bool,
    },
    /// Tracks by the server's own ids for them, which is all a controller knows them by.
    SetStreams {
        audio: Option<String>,
        subtitle: Option<Pick>,
    },
}

pub use crate::media::Pick;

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

/// Everything about how to play, as against what to play.
///
/// These travel together because they are all answers to "how was this player asked to
/// behave", they all come from the same settled settings, and they are all wanted at once
/// by the task that runs a playback. Kept apart they were three arguments threaded through
/// the same three functions, and the next one would have been a fourth.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct How {
    /// How to launch mpv.
    pub mpv: crate::mpv::Settings,
    /// Whether to step over intros, and whether to wait to be asked.
    pub skip: Skip,
    /// How much of the file to ask the server for.
    pub quality: Quality,
}

/// Start mpv and report progress until it exits or is shut down.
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
        let (report, item) = match session(server, how, request, &tx, stop_rx, command_rx).await {
            Ok(finished) => finished,
            Err(e) => {
                let _ = tx
                    .send(Msg::Playback(Playback::Failed {
                        error: format!("{e:#}"),
                        epoch,
                    }))
                    .await;
                return;
            }
        };
        let _ = tx
            .send(Msg::Playback(Playback::Ended {
                id: item.id,
                position_ms: report.time_ms,
                duration_ms: report.duration_ms,
                epoch,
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
async fn obey(ipc: &mut Ipc, command: Command, paused: bool, current: &Entry) {
    let result = match &command {
        Command::Play => ipc.set_pause(false).await,
        Command::Pause => ipc.set_pause(true).await,
        Command::TogglePause => ipc.set_pause(!paused).await,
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
        // The playlist's to carry out, which the session does before coming here.
        Command::Add { .. } => Ok(()),
        Command::SetStreams { audio, subtitle } => {
            // mpv numbers the tracks of each kind in the file from one, and knows nothing
            // of the server's ids. A conversion has only the tracks the server put in it,
            // numbered afresh, so its tracks are changed by asking for another one.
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
                    // A sidecar is numbered after the file's own tracks and only the one
                    // chosen at the start is loaded, so only the file's own can be named.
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
    tx: &mpsc::Sender<Msg>,
    mut stop: oneshot::Receiver<()>,
    mut commands: mpsc::UnboundedReceiver<Command>,
) -> Result<(Report, Playing)> {
    let Request { mut entry, follow } = request;
    with_tracks(&server, &mut entry).await;
    with_markers(&server, &mut entry).await;
    let playable = server.resolve(&entry.wanted(how.quality)).await?;
    entry.settle(playable);
    entry.log_how();
    let open = entry
        .opened()
        .context("the server settled nothing to open")?;
    let (mut mpv, mut ipc) = Mpv::spawn(&how.mpv, open).await?;

    let (writes, writer) = spawn_writes(server.clone());
    let heartbeat = server.heartbeat();
    let mut reporter = Reporter::new(entry.start_ms, entry.duration_ms).every(heartbeat);
    let mut skipper = Skipper::new(entry.segments.clone(), how.skip);
    let mut playlist = Playlist::new(entry, follow, how.quality);
    let _ = tx.send(Msg::Playback(playlist.started())).await;

    let mut selection = Selection::new(playlist.current());
    let mut sought = Sought::default();
    ipc.settled().await;
    playlist.fill(&server, &mut ipc).await;

    // Building the queue is a round trip and the file does not wait for it, so what is
    // playing was announced before there was a queue to mention.
    let _ = tx
        .send(Msg::Playback(Playback::Queued(playlist.queued())))
        .await;
    ipc.observe().await?;

    // mpv falls silent while paused, so something else has to keep the reports coming.
    let mut clock = tokio::time::interval(CLOCK);
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let mut exited = None;
    let mut failed = false;

    loop {
        let event = tokio::select! {
            event = ipc.next() => match event {
                Ok(Some(event)) => event,
                // Socket closed or unreadable: mpv is on its way out either way.
                _ => break,
            },
            code = mpv.wait() => {
                exited = code.ok().flatten();
                break;
            }
            _ = &mut stop => break,
            _ = clock.tick() => {
                if let Some(report) = reporter.tick(Instant::now()) {
                    let item = reported(&playlist.current().item, &selection);
                    let _ = writes.send(Write::Timeline(item, report));
                }
                continue;
            }
            Some(command) = commands.recv() => {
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
                            // Asked afresh, so mpv's first word on the new file's tracks is
                            // confirmation, as it is for any file.
                            selection = Selection::new(playlist.current());
                        }
                    }
                    command => obey(&mut ipc, command, reporter.paused(), playlist.current()).await,
                }
                continue;
            }
        };

        if let mpv::Event::Failed(why) = &event {
            tracing::warn!("could not play {}: {why}", playlist.current().title);
            failed = true;
            continue;
        }

        // Queued behind the reports, so the server hears the play before it hears that
        // the play is over.
        if let mpv::Event::Ended = event {
            let _ = writes.send(Write::Finished(playlist.current().item.id.clone()));
            continue;
        }

        if let mpv::Event::PlaylistPos(pos) = event {
            let Some(previous) = playlist.move_to(pos) else {
                continue;
            };

            // Each entry is its own item to the server, so the outgoing one has to be
            // closed off before the next starts reporting.
            let report = reporter.stopped();
            let _ = writes.send(Write::Timeline(
                reported(&previous.item, &selection),
                report,
            ));
            let _ = tx
                .send(Msg::Playback(Playback::Advanced {
                    id: previous.item.id,
                    position_ms: report.time_ms,
                    duration_ms: report.duration_ms,
                }))
                .await;

            if skipper.offering(Instant::now()) {
                let _ = ipc.show_text("", 1).await;
            }
            playlist.find_markers(&server).await;
            let current = playlist.current();
            reporter = Reporter::new(current.start_ms, current.duration_ms).every(heartbeat);
            skipper = Skipper::new(current.segments.clone(), how.skip);
            selection = Selection::new(current);
            current.log_how();
            let _ = tx.send(Msg::Playback(playlist.started())).await;
            continue;
        }

        if let Some(change) = selection.on_event(event.clone()) {
            let _ = writes.send(Write::Streams(change));
        }

        // A seek tells us the viewer moved, but not to where; the position that follows
        // it does. Pairing the two is what turns "seek forward during an intro" into
        // "get past this", without taking over a key binding of mpv's.
        if let mpv::Event::Loaded = event {
            sought.loaded();
        }
        if let mpv::Event::Seek = event {
            sought.from(reporter.position_ms());
        }
        if let mpv::Event::TimePos(secs) = event {
            // Taken from the event rather than the reporter, which has not been handed
            // this position yet and would still be holding the one before it.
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
                    // Shown for exactly as long as the offer stands, so the notice goes
                    // when the offer does even if nothing comes along to say so.
                    let text = format!("Seek forward to skip {noun} ({secs})");
                    let _ = ipc.show_text(&text, left.as_millis() as i64).await;
                }
                // An empty notice replaces the standing one, which is the only way to
                // take a notice down over the socket.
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

        // A position is a snapshot and mpv sends a new one every frame, so dropping
        // one when the screen is busy costs nothing, while waiting for room would stop
        // this loop reading mpv's socket.
        let _ = tx.try_send(Msg::Playback(Playback::Progress {
            position_ms: reporter.position_ms(),
            duration_ms: reporter.duration_ms(),
            paused: reporter.paused(),
        }));
    }

    // mpv exits by itself once nothing it was handed will play, and that can reach this
    // loop before mpv's own word on which file it was.
    if let (Some(code @ (2 | 3)), false) = (exited, failed) {
        tracing::warn!("mpv could not play what it was handed (exit code {code})");
    }

    // Whatever ended the loop, mpv is not wanted any more. Waited on rather than left to
    // be dropped, so that by the time this call is over there is really no mpv left.
    mpv.quit().await;
    end_conversions(&server, &playlist).await;

    // The whole point of the feature: tell the server where the viewer got to. Queued like
    // the rest so it lands after them, then waited on so it actually goes out.
    let report = reporter.stopped();
    let item = reported(&playlist.current().item, &selection);
    let _ = writes.send(Write::Timeline(item.clone(), report));
    drop(writes);
    let _ = writer.await;
    Ok((report, item))
}

/// Whether mpv is being sent a conversion of this entry rather than the file as it stands.
fn converted(entry: &Entry) -> bool {
    entry
        .playable
        .as_ref()
        .is_some_and(|playable| playable.method != Method::Direct)
}

/// The play as a report should describe it: on the tracks mpv is on now, which the viewer
/// may have changed since it started.
fn reported(item: &Playing, selection: &Selection) -> Playing {
    Playing {
        picked: selection.picked(),
        ..item.clone()
    }
}

/// Tell the server to stop converting, for every entry that named a conversion.
///
/// All of them rather than only the one that played, because mpv is handed the whole
/// queue at once and may have opened several. An entry mpv never reached never registered
/// its session, and the server stopping one it does not hold is no failure - which is what
/// makes the whole sweep safe.
///
/// A failure here is logged and no more: playback is over, the viewer is owed nothing
/// further, and the server times a stray session out on its own.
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
    use crate::playback::{fixtures, Subtitle};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// What a remote's track choice becomes on mpv's socket.
    async fn obeyed(command: Command, current: &Entry) -> Vec<String> {
        let (ours, theirs) = tokio::net::UnixStream::pair().expect("a socket pair");
        let mut ipc = Ipc::new(ours);
        obey(&mut ipc, command, false, current).await;
        drop(ipc);
        let mut sent = String::new();
        tokio::io::AsyncReadExt::read_to_string(&mut tokio::io::BufReader::new(theirs), &mut sent)
            .await
            .expect("readable");
        sent.lines().map(str::to_string).collect()
    }

    /// A controller names tracks by the server's ids, and mpv by where they sit among
    /// the file's tracks of their kind.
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

        // Not a track in this file: better nothing than whichever track has that number.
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

    /// A conversion carries only the tracks the server put in it, numbered afresh, so the
    /// file's numbering is no way to switch between them.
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

    /// A conversion left running holds an encoder open on the server until it times out
    /// on its own, and mpv may have opened several: it is handed the whole queue at once.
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
        // An entry played as the file itself started nothing, so there is nothing to stop.
        let direct = fixtures::playing(None);

        let mut playlist = Playlist::new(converted, None, Quality::Original);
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
