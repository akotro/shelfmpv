//! The live mpv session: start it, obey remote commands, report as it goes.

use std::time::Instant;

use anyhow::Result;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::event::{Msg, Playback};
use crate::mpv::{self, Ipc, Mpv, Open};
use crate::plex::timeline::{Item, Report};

use super::{spawn_writes, Playlist, Reporter, Request, Selection, Write};
use crate::plex::Server;

use super::entry::with_tracks;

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
