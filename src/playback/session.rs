//! The live mpv session: start it, obey remote commands, report as it goes.

use std::time::Instant;

use anyhow::{bail, Result};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::event::{Epoch, Msg, Playback};
use crate::mpv::{self, Ipc, Mpv, Open};
use crate::plex::timeline::{Item, Report};

use super::{
    spawn_writes, Action, Entry, Playlist, Reporter, Request, Selection, Skip, Skipper, Sought,
    Write,
};
use crate::plex::Server;
use crate::quality::Quality;

use super::entry::with_tracks;
use super::report::to_ms;

/// How long an intro notice sits on mpv's OSD.
const NOTICE_MS: i64 = 3_000;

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
                rating_key: item.rating_key,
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

/// Ask the server whether a file can be played before starting mpv on it, so that
/// something this player cannot open says so, rather than being found out by an mpv that
/// appears and dies a second later.
///
/// Only a stated refusal stops anything. A server that cannot be asked at all - an older
/// one, or an answer in a shape we do not recognise - is no reason not to play: opening
/// the file without asking first is what this has always done, and it usually works.
async fn permitted(server: &Server, entry: &Entry, quality: Quality) -> Result<()> {
    let decision = server.decide(&entry.wanted(quality)).await;

    match decision {
        Ok(decision) if !decision.allows(&quality) => bail!("{}", decision.refusal()),
        Ok(_) => Ok(()),
        Err(e) => {
            tracing::debug!(
                title = entry.title,
                "could not ask whether this plays: {e:#}"
            );
            Ok(())
        }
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
    how: How,
    request: Request,
    tx: &mpsc::Sender<Msg>,
    mut stop: oneshot::Receiver<()>,
    mut commands: mpsc::UnboundedReceiver<Command>,
) -> Result<(Report, Item)> {
    let Request { mut entry, follow } = request;
    with_tracks(&server, &mut entry).await;
    permitted(&server, &entry, how.quality).await?;
    let profile = server.profile_header();
    let (mut mpv, mut ipc) = Mpv::spawn(
        &how.mpv,
        &server.auth_header(),
        Open {
            url: &entry.url,
            title: &entry.title,
            start_secs: entry.start_secs(),
            tracks: entry.tracks.as_ref(),
            kind: entry.kind,
            // Only a converted stream needs it, and claiming it for a file being played
            // as it is would be claiming limits mpv does not have.
            profile: entry.profile(&profile),
        },
    )
    .await?;

    let (writes, writer) = spawn_writes(server.clone());
    let mut reporter = Reporter::new(entry.start_ms, entry.duration_ms);
    let mut skipper = Skipper::new(entry.segments.clone(), how.skip);
    let mut playlist = Playlist::new(entry, follow, how.quality);
    let _ = tx.send(Msg::Playback(playlist.started())).await;

    let mut selection = Selection::new(playlist.current());
    let mut sought = Sought::default();
    playlist.fill(&server, &mut ipc).await;

    // Building the queue is a round trip and the file does not wait for it, so what is
    // playing was announced before there was a queue to mention.
    let _ = tx
        .send(Msg::Playback(Playback::Queued(playlist.queued())))
        .await;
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

            let current = playlist.current();
            reporter = Reporter::new(current.start_ms, current.duration_ms);
            skipper = Skipper::new(current.segments.clone(), how.skip);
            selection = Selection::new(current);
            let _ = tx.send(Msg::Playback(playlist.started())).await;
            continue;
        }

        if let Some(change) = selection.on_event(event) {
            let _ = writes.send(Write::Streams(change));
        }

        // A seek tells us the viewer moved, but not to where; the position that follows
        // it does. Pairing the two is what turns "seek forward during an intro" into
        // "get past this", without taking over a key binding of mpv's.
        if let mpv::Event::Seek = event {
            sought.from(reporter.position_ms());
        }
        if let mpv::Event::TimePos(secs) = event {
            // Taken from the event rather than the reporter, which has not been handed
            // this position yet and would still be holding the one before it.
            let position_ms = to_ms(secs);
            let moved = sought.moved(position_ms);
            match skipper.at(position_ms, moved) {
                Some(Action::Skip { stretch, to_ms }) => {
                    let noun = stretch.noun();
                    tracing::debug!(from_ms = position_ms, to_ms, noun, "skipping");
                    let _ = ipc.seek_to(to_ms as f64 / 1000.0).await;
                    let _ = ipc.show_text(&format!("Skipped {noun}"), NOTICE_MS).await;
                }
                Some(Action::Offer(stretch)) => {
                    let noun = stretch.noun();
                    tracing::debug!(position_ms, noun, "offering to skip");
                    let _ = ipc
                        .show_text(&format!("Seek forward to skip {noun}"), NOTICE_MS)
                        .await;
                }
                None => {}
            }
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

    // Whatever ended the loop, mpv is not wanted any more. Waited on rather than left to
    // be dropped, so that by the time this call is over there is really no mpv left.
    mpv.quit().await;
    end_conversions(&server, &playlist).await;

    // The whole point of the feature: tell Plex where the viewer got to. Queued like
    // the rest so it lands after them, then waited on so it actually goes out.
    let report = reporter.stopped();
    let item = playlist.current().item.clone();
    let _ = writes.send(Write::Timeline(item.clone(), report));
    drop(writes);
    let _ = writer.await;
    Ok((report, item))
}

/// Tell the server to stop converting, for every entry that named a conversion.
///
/// All of them rather than only the one that played, because mpv is handed the whole
/// queue at once and may have opened several. An entry mpv never reached never registered
/// its session, so stopping it is a no-op - which is what makes the whole sweep safe.
///
/// A failure here is logged and no more: playback is over, the viewer is owed nothing
/// further, and the server times a stray session out on its own.
async fn end_conversions(server: &Server, playlist: &Playlist) {
    for entry in playlist.entries() {
        let Some(session) = &entry.session else {
            continue;
        };
        if let Err(e) = server.stop_transcode(entry.kind.as_plex(), session).await {
            tracing::warn!("could not stop converting {}: {e:#}", entry.title);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playback::fixtures;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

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
        converted.session = Some("first".into());
        let mut also = fixtures::playing(None);
        also.session = Some("second".into());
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

    /// The whole point of asking first: something that cannot be played says so, instead of
    /// being found out by an mpv that appears and dies a second later.
    #[tokio::test]
    async fn a_file_the_server_refuses_never_reaches_mpv() {
        let plex = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/video/:/transcode/universal/decision"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {
                    "mdeDecisionCode": 3000,
                    "mdeDecisionText": "App cannot direct play this item."
                }
            })))
            .mount(&plex)
            .await;

        let error = permitted(
            &fixtures::stub_server(&plex),
            &fixtures::playing(None),
            Quality::Original,
        )
        .await
        .expect_err("a stated refusal should stop playback");
        assert_eq!(error.to_string(), "App cannot direct play this item.");
    }

    /// A server too old to answer, or answering in a shape we cannot read, is no reason to
    /// refuse: opening the file without asking at all is what this always used to do.
    #[tokio::test]
    async fn a_server_that_cannot_be_asked_is_still_played_from() {
        let plex = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/video/:/transcode/universal/decision"))
            .respond_with(ResponseTemplate::new(400))
            .mount(&plex)
            .await;

        permitted(
            &fixtures::stub_server(&plex),
            &fixtures::playing(None),
            Quality::Original,
        )
        .await
        .expect("a server that cannot answer must not block playback");
    }
}
