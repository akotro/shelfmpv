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
        let (report, item) =
            match session(server, how, request, &tx, epoch, stop_rx, command_rx).await {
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
    tx: &mpsc::Sender<Msg>,
    epoch: Epoch,
    mut stop: oneshot::Receiver<()>,
    mut commands: mpsc::UnboundedReceiver<Command>,
) -> Result<Option<(Report, Playing)>> {
    let Request { mut entry, follow } = request;
    tokio::select! {
        _ = &mut stop => return Ok(None),
        settled = settle(&server, how.quality, &mut entry) => settled?,
    }
    entry.log_how();
    let open = entry
        .opened()
        .context("the server settled nothing to open")?;
    let spawned = tokio::select! {
        _ = &mut stop => Ok(None),
        spawned = Mpv::spawn(&how.mpv, open) => spawned.map(Some),
    };
    let (mut mpv, mut ipc) = match spawned {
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

    let (writes, writer) = spawn_writes(server.clone());
    let heartbeat = server.heartbeat();
    let mut reporter = Reporter::new(entry.start_ms, entry.duration_ms, heartbeat);
    let mut skipper = Skipper::new(entry.segments.clone(), how.skip);
    let mut playlist = Playlist::new(entry, follow, how.quality);
    let _ = tx.send(Msg::Playback(epoch, playlist.started())).await;

    let mut selection = Selection::new(playlist.current());
    let mut sought = Sought::default();
    let mut stopped = tokio::select! {
        _ = &mut stop => true,
        _ = async {
            ipc.settled().await;
            playlist.fill(&server, &mut ipc).await;
            let _ = tx
                .send(Msg::Playback(epoch, Playback::Queued(playlist.queued())))
                .await;
            // Fails only once mpv is gone, which the loop finds out for itself.
            if let Err(e) = ipc.observe().await {
                tracing::debug!("mpv closed before it could be followed: {e:#}");
            }
        } => false,
    };

    let mut clock = tokio::time::interval(CLOCK);
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let mut exited = None;
    let mut failed = false;

    while !stopped {
        let event = tokio::select! {
            event = heard(&mut ipc, &mut mpv, &mut exited) => match event {
                Some(event) => event,
                None => break,
            },
            _ = &mut stop => {
                stopped = true;
                continue;
            }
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

        // Queued behind the reports, so the server hears the play before the play is over.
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
                .send(Msg::Playback(
                    epoch,
                    Playback::Advanced {
                        id: previous.item.id,
                        position_ms: report.time_ms,
                        duration_ms: report.duration_ms,
                    },
                ))
                .await;

            if skipper.offering(Instant::now()) {
                let _ = ipc.show_text("", 1).await;
            }
            playlist.find_markers(&server).await;
            let current = playlist.current();
            reporter = Reporter::new(current.start_ms, current.duration_ms, heartbeat);
            skipper = Skipper::new(current.segments.clone(), how.skip);
            selection = Selection::new(current);
            current.log_how();
            let _ = tx.send(Msg::Playback(epoch, playlist.started())).await;
            continue;
        }

        if let Some(change) = selection.on_event(event.clone()) {
            let _ = writes.send(Write::Streams(change));
        }

        if let mpv::Event::Loaded = event {
            sought.loaded();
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

        let _ = tx.try_send(Msg::Playback(
            epoch,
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
    Ok(Some((report, item)))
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
    use crate::playback::{fixtures, Subtitle};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn obeyed(command: Command, current: &Entry) -> Vec<String> {
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        let mut ipc = Ipc::new(ours);
        obey(&mut ipc, command, false, current).await;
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
            let mut mpv = Mpv::stand_in("true");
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
        let mut mpv = Mpv::stand_in("true");
        let event = heard(&mut Ipc::new(ours), &mut mpv, &mut exited).await;
        assert_eq!(event, None, "a socket left open is not waited on");
        assert_eq!(exited, Some(Some(0)));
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
        (play(server.clone(), how, request, tx, 1), rx)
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
