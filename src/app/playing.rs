use super::*;
use tokio::sync::oneshot;

pub(super) struct PendingMark {
    task: tokio::task::Id,
    confirmed: oneshot::Receiver<WatchState>,
}

#[derive(Clone, Copy)]
struct WatchState {
    offset_ms: Option<i64>,
    play_count: Option<i64>,
    played_leaves: Option<i64>,
}

impl WatchState {
    fn of(item: &Item) -> Self {
        Self {
            offset_ms: item.offset_ms,
            play_count: item.play_count,
            played_leaves: item.played_leaves,
        }
    }

    fn marked(item: &Item, watched: bool) -> Self {
        Self {
            offset_ms: None,
            play_count: Some(if watched {
                item.play_count.unwrap_or(0).max(1)
            } else {
                0
            }),
            played_leaves: item.leaves.map(|total| if watched { total } else { 0 }),
        }
    }

    fn apply(self, item: &mut Item) {
        item.offset_ms = self.offset_ms;
        item.play_count = self.play_count;
        item.played_leaves = self.played_leaves;
    }
}

pub struct Playing {
    pub title: String,
    pub id: String,
    pub kind: Kind,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub paused: bool,
    pub version: Option<String>,
    pub queued: Option<Slot>,
}

impl App {
    // The task behind a stopped or replaced playback finishes in its own time and reports as
    // it goes. How far it got is still true; everything else would land on its successor.
    // After a switch not even that is: the same id is another title on the new server.
    pub(super) fn on_playback(&mut self, epoch: Epoch, playback: Playback) {
        if epoch.count < self.switched_at {
            return;
        }
        let current = epoch == self.epoch;
        let played = |id| Key {
            server: epoch.server,
            id,
        };
        match playback {
            Playback::Started { .. } | Playback::Queued(_) | Playback::Progress { .. }
                if !current => {}
            Playback::Started {
                title,
                id,
                key,
                kind,
                position_ms,
                duration_ms,
                version,
                queued,
            } => {
                self.status = None;
                if let Some(cast) = self.cast.as_ref() {
                    let elsewhere = (self.servers.get(epoch.server.0))
                        .filter(|_| epoch.server != self.primary());
                    cast.started(cast::plex::Snapshot {
                        server: elsewhere.and_then(|known| {
                            let base = known.server.as_ref()?.base();
                            Some(cast::plex::Target::new(&known.id, base))
                        }),
                        kind,
                        id: id.clone(),
                        key,
                        time_ms: position_ms,
                        duration_ms,
                        paused: false,
                        queued,
                    });
                }
                self.playing = Some(Playing {
                    title,
                    id,
                    kind,
                    position_ms,
                    duration_ms,
                    paused: false,
                    version,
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
                id,
                position_ms,
                duration_ms,
            } => self.mark_progress(played(id), position_ms, duration_ms),
            Playback::Ended {
                id,
                position_ms,
                duration_ms,
            } => {
                self.mark_progress(played(id), position_ms, duration_ms);
                if current {
                    self.player = None;
                    self.clear_playing();
                }
                self.catch_up();
            }
            Playback::Failed(error) => {
                tracing::warn!("{}", self.blaming(epoch.server, error.clone()));
                self.status = Some(error);
                if current {
                    self.player = None;
                    self.clear_playing();
                }
            }
        }
    }

    pub(super) fn mark_progress(&mut self, key: Key, position_ms: i64, duration_ms: i64) {
        self.marks.remove(&key);
        let finished = duration_ms > 0 && position_ms * 100 >= duration_ms * 90;
        let now = std::time::SystemTime::UNIX_EPOCH.elapsed();
        let now = now.ok().map(|since| since.as_secs() as i64);
        self.update_copy(&key, |item| {
            item.last_played_at = now;
            if finished {
                item.offset_ms = None;
                item.play_count = Some(item.play_count.unwrap_or(0) + 1);
            } else {
                item.offset_ms = Some(position_ms);
            }
        });
    }

    pub(super) fn mark_watched(&mut self, watched: bool) {
        let Some(Row::Item(item)) = self.stack.last().and_then(Screen::selected) else {
            return;
        };
        if item.id.is_none() {
            self.status = Some("item has no ratingKey".into());
            return;
        }
        let item = item.clone();

        let mut writes = JoinSet::new();
        let mut marks = Vec::new();
        for key in item.keys() {
            let Some(server) = self.server(key.server).cloned() else {
                continue;
            };
            // A folded row may already show a mark that went to another copy, and a session
            // shows how far someone is right now.
            let copy = match item.copies.is_empty() && !item.is_session() {
                true => &item,
                false => self.kept(&key).unwrap_or(&item),
            };
            let before = WatchState::of(copy);
            let desired = WatchState::marked(copy, watched);
            self.items_mut()
                .filter(|item| item.stands_for(&key))
                .for_each(|item| WatchState::marked(item, watched).apply(item));

            let previous = self.marks.remove(&key);
            let (done, confirmed) = oneshot::channel();
            marks.push((key.clone(), confirmed));
            let title = item.display_title();
            writes.spawn(async move {
                // Only edits to the same item wait for each other. A failed edit passes
                // on the last confirmed state, not the optimistic one on screen.
                let before = match previous {
                    Some(mark) => mark.confirmed.await.unwrap_or(before),
                    None => before,
                };
                let error = server
                    .mark(&key.id, watched)
                    .await
                    .err()
                    .map(|e| e.context(title));
                let _ = done.send(if error.is_some() { before } else { desired });
                (key, error)
            });
        }

        let tx = self.tx.clone();
        let task = self.writes.spawn(async move {
            let copies = writes.join_all().await;
            let task = tokio::task::id();
            let _ = tx.send(Msg::Marked { task, copies }).await;
        });
        for (key, confirmed) in marks {
            let task = task.id();
            self.marks.insert(key, PendingMark { task, confirmed });
        }
    }

    pub(super) fn marked(
        &mut self,
        task: tokio::task::Id,
        copies: Vec<(Key, Option<anyhow::Error>)>,
    ) {
        let mut worked = false;
        let (mut failed, mut errors) = (Vec::new(), Vec::new());
        for (key, error) in copies {
            let Some(mark) = self.marks.get_mut(&key).filter(|mark| mark.task == task) else {
                continue;
            };
            let confirmed = mark.confirmed.try_recv();
            self.marks.remove(&key);
            let Some(error) = error else {
                worked = true;
                continue;
            };
            failed.extend(self.name_of(key.server).map(String::from));
            errors.push(self.failure(key.server, &error, true));
            if let Ok(confirmed) = confirmed {
                self.update_copy(&key, |item| confirmed.apply(item));
            }
        }
        if !errors.is_empty() {
            self.refine_everywhere_again();
        }
        if worked {
            self.catch_up();
        }
        // Last, because catching up clears the status.
        let errors = errors.join(", ");
        if failed.len() > 1 {
            // Not led by one server's name, or news from that one would clear it for all.
            let names = failed.join(", ");
            self.status = Some(format!("marking failed on {names} - {errors}"));
        } else if !errors.is_empty() {
            self.status = Some(errors);
        }
    }

    /// What was last heard of this copy, which a folded row may not show.
    pub(super) fn kept(&mut self, key: &Key) -> Option<&Item> {
        let found = self.stack.last_mut()?.copies.iter_mut();
        let home = &mut self.servers.get_mut(key.server.0)?.home;
        found
            .chain(home.items_mut())
            .find(|item| item.is(key))
            .map(|item| &*item)
    }

    /// Without sessions, whose position is live and not the saved one.
    fn items_mut(&mut self) -> impl Iterator<Item = &mut Item> {
        let shown = self.stack.iter_mut().flat_map(|screen| {
            let rows = screen.rows.iter_mut().filter_map(|row| match row {
                Row::Item(item) if !item.is_session() => Some(item),
                _ => None,
            });
            rows.chain(&mut screen.copies)
        });
        // Home is built again whenever a part of it arrives, from what each server last said.
        let kept = (self.servers.iter_mut()).flat_map(|known| known.home.items_mut());
        shown.chain(kept)
    }

    /// A folded row led by another copy shows what that one says. On home this one may now lead.
    fn update_copy(&mut self, key: &Key, edit: impl Fn(&mut Item)) {
        self.items_mut().filter(|item| item.is(key)).for_each(edit);
        for screen in &mut self.stack {
            for row in &mut screen.rows {
                let Row::Item(row) = row else { continue };
                if !row.copies.contains(key) {
                    continue;
                }
                let leading = |copy: &&Item| copy.key() == row.key();
                if let Some(leading) = screen.copies.iter().find(leading) {
                    WatchState::of(leading).apply(row);
                }
            }
        }
        if self.servers.len() > 1 {
            self.rebuild_home(None);
        }
    }

    pub(super) fn open_quality(&mut self) {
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
        self.place(Screen::new(
            ServerId::default(),
            "Quality".into(),
            Source::Quality,
            rows,
            total,
        ));
    }

    // A conversion is settled when it is asked for, so changing one means a fresh start
    // from the point the last one had reached.
    pub(super) fn choose_quality(&mut self, quality: Quality) {
        self.how.quality = quality;
        self.back();

        let Some(playing) = self.playing.as_ref() else {
            self.status = Some(format!("quality: {}", quality.describe()));
            return;
        };
        let (id, offset_ms) = (playing.id.clone(), playing.position_ms);
        let version = playing.version.clone();
        self.status = Some(format!("restarting at {}", quality.describe()));
        self.asked += 1;
        let asked = self.asked;
        self.spawn(self.epoch.server, None, move |server| async move {
            Ok(Load::StartAt {
                asked,
                page: server.metadata(&id).await?,
                version,
                offset_ms,
            })
        });
    }

    pub(super) fn busy_playing(&self) -> Option<String> {
        (self.player.is_some() || self.playing.is_some())
            .then(|| "stop playback before switching servers".into())
    }

    pub(super) fn play_item(&mut self, item: &Item, playlist: Option<String>) {
        let id = item.server;
        let Some(server) = self.server(id) else {
            return;
        };
        let request = match playlist {
            Some(playlist) => playback::Request::from_playlist(server, item, playlist),
            None => playback::Request::new(server, item),
        };
        match request {
            Err(reason) => self.status = Some(reason),
            Ok(request) => self.launch(id, request),
        }
    }

    pub(super) fn launch(&mut self, id: ServerId, request: playback::Request) {
        let Some(server) = self.server(id).cloned() else {
            return;
        };
        self.status = Some(format!("starting {}", request.entry.title));
        self.stop_player();
        self.epoch.server = id;
        self.player = Some(playback::play(
            server,
            self.how.clone(),
            request,
            self.tx.clone(),
            self.epoch,
        ));
    }

    pub(super) fn stop_player(&mut self) {
        self.epoch.count += 1;
        self.asked += 1;
        if let Some(player) = self.player.take() {
            self.writes.spawn(player.shutdown());
        }
        self.clear_playing();
    }

    pub(super) fn clear_playing(&mut self) {
        self.playing = None;
        if let Some(cast) = self.cast.as_ref() {
            cast.stopped();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::fixtures::*;
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn playback_works_the_same_when_nothing_is_castable() {
        let (mut app, _rx) = test_app();
        assert!(app.cast.is_none());
        app.handle(started("Stalker"));
        app.handle(Msg::Playback(
            Epoch::default(),
            Playback::Progress {
                position_ms: 1_000,
                duration_ms: 9_660_000,
                paused: false,
            },
        ));
        app.handle(Msg::Cast(cast::Remote::Player(playback::Command::Volume(
            40,
        ))));
        app.handle(Msg::Cast(cast::Remote::Stop));
        assert!(app.playing.is_none());
    }

    #[tokio::test]
    async fn a_failed_mark_of_a_session_does_not_spread_its_live_position() {
        let (mut app, mut rx) = app_against(&MockServer::start().await);
        fill_home(&mut app);
        let live = r#"{"MediaContainer":{"Metadata":[
            {"type":"movie","title":"Half Watched","ratingKey":"55","viewOffset":900,
             "Player":{"state":"playing"}}]}}"#;
        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: "Now Playing".into(),
            source: Source::Sessions,
            page: page(live),
        })));
        press(&mut app, KeyCode::Char('w'));
        settle(&mut app, &mut rx, "the mark", |app| app.marks.is_empty()).await;
        let offsets = [0, 1].map(|at: usize| {
            let mut rows = app.stack[at].rows.iter();
            rows.find_map(|row| match row {
                Row::Item(item) => Some(item.offset_ms),
                _ => None,
            })
        });
        assert_eq!(offsets, [Some(Some(500)), Some(Some(900))]);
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
    async fn a_playback_that_ends_without_a_screen_asks_for_nothing() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Playback(
            Epoch::default(),
            Playback::Ended {
                id: "1".into(),
                position_ms: 0,
                duration_ms: 0,
            },
        ));
        assert_eq!(app.pending, 0);
    }

    #[tokio::test]
    async fn a_failed_playback_is_logged() {
        let (mut app, _rx) = test_app();
        let _guard = logging(&app);
        let failed = Playback::Failed("could not start mpv".into());
        app.handle(Msg::Playback(Epoch::default(), failed));
        assert_eq!(app.status.as_deref(), Some("could not start mpv"));
        assert_eq!(logged(&app), ["could not start mpv"]);
    }

    #[tokio::test]
    async fn playback_progress_drives_the_status_bar() {
        let (mut app, _rx) = test_app();

        app.handle(started("Stalker (1979)"));
        assert!(app.playing.is_some());

        app.handle(Msg::Playback(
            Epoch::default(),
            Playback::Progress {
                position_ms: 61_000,
                duration_ms: 9_660_000,
                paused: true,
            },
        ));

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

        app.handle(Msg::Playback(
            Epoch::default(),
            Playback::Advanced {
                id: "55".into(),
                position_ms: 950,
                duration_ms: 1000,
            },
        ));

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

    #[tokio::test]
    async fn progress_updates_are_ignored_once_playback_has_ended() {
        let (mut app, _rx) = test_app();

        app.handle(Msg::Playback(
            Epoch::default(),
            Playback::Ended {
                id: "55".into(),
                position_ms: 1,
                duration_ms: 2,
            },
        ));
        app.handle(Msg::Playback(
            Epoch::default(),
            Playback::Progress {
                position_ms: 61_000,
                duration_ms: 9_660_000,
                paused: false,
            },
        ));

        assert!(app.playing.is_none());
    }

    #[tokio::test]
    async fn finishing_an_item_marks_it_watched_in_the_loaded_rows() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        app.handle(Msg::Playback(
            Epoch::default(),
            Playback::Ended {
                id: "55".into(),
                position_ms: 950,
                duration_ms: 1000,
            },
        ));

        let Some(Row::Item(item)) = app.screen().and_then(Screen::selected) else {
            panic!("the movie should still be selected");
        };
        assert!(item.is_watched());
        assert_eq!(item.offset_ms, None, "a finished item has no resume point");
    }

    #[tokio::test]
    async fn a_failed_watch_edit_restores_progress_without_stopping_playback() {
        let server = MockServer::start().await;
        let (mut app, mut rx) = app_against(&server);
        fill_home(&mut app);
        app.cast = Some(castable());
        app.handle(started("Stalker"));
        app.pending = 1;
        press(&mut app, KeyCode::Char('w'));
        settle(&mut app, &mut rx, "mark failure", |app| {
            app.status.is_some()
        })
        .await;

        assert_eq!(app.playing.as_ref().unwrap().title, "Stalker");
        assert!(app
            .cast
            .as_ref()
            .unwrap()
            .timeline(None)
            .contains("state=\"playing\""));
        assert_eq!(app.pending, 1);
        assert!(app.status.as_deref().unwrap().contains("Half Watched"));
        let Some(Row::Item(item)) = app.screen().and_then(Screen::selected) else {
            panic!("expected a movie");
        };
        assert_eq!(item.offset_ms, Some(500));
        assert!(!item.is_watched());
    }

    #[tokio::test]
    async fn a_failed_second_edit_restores_the_first_confirmed_mark() {
        let server = MockServer::start().await;
        Mock::given(path("/:/scrobble"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let (mut app, mut rx) = app_against(&server);
        fill_home(&mut app);
        press(&mut app, KeyCode::Char('w'));
        press(&mut app, KeyCode::Char('u'));
        settle(&mut app, &mut rx, "mark failure", |app| {
            app.status.is_some()
        })
        .await;
        let Some(Row::Item(item)) = app.screen().and_then(Screen::selected) else {
            panic!("expected a movie");
        };
        assert!(item.is_watched());
        assert_eq!(
            app.pending, 0,
            "the first response must not start a refresh"
        );
    }

    #[tokio::test]
    async fn a_failed_first_edit_cannot_undo_a_later_success() {
        let server = MockServer::start().await;
        Mock::given(path("/:/unscrobble"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let (mut app, mut rx) = app_against(&server);
        fill_home(&mut app);
        press(&mut app, KeyCode::Char('w'));
        press(&mut app, KeyCode::Char('u'));
        while app.writes.join_next().await.is_some() {}
        let mut results = Vec::new();
        while let Ok(msg) = rx.try_recv() {
            if matches!(msg, Msg::Marked { .. }) {
                results.push(msg);
            }
        }
        assert_eq!(results.len(), 2);
        results
            .sort_by_key(|msg| matches!(msg, Msg::Marked { copies, .. } if copies[0].1.is_some()));
        for msg in results {
            app.handle(msg);
        }
        assert_eq!(app.pending, 3, "only the successful edit refreshes home");
        assert!(app.status.is_none());
        let Some(Row::Item(item)) = app.screen().and_then(Screen::selected) else {
            panic!("expected a movie");
        };
        assert!(!item.is_watched());
        assert_eq!(item.offset_ms, None);
    }

    #[tokio::test]
    async fn stopping_partway_records_the_resume_point() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        app.handle(Msg::Playback(
            Epoch::default(),
            Playback::Ended {
                id: "55".into(),
                position_ms: 300,
                duration_ms: 1000,
            },
        ));

        let Some(Row::Item(item)) = app.screen().and_then(Screen::selected) else {
            panic!("the movie should still be selected");
        };
        assert!(!item.is_watched());
        assert_eq!(item.offset_ms, Some(300));
    }

    #[tokio::test]
    async fn a_playback_failure_surfaces_in_the_status_bar() {
        let (mut app, _rx) = test_app();
        app.handle(started("Stalker"));

        app.handle(Msg::Playback(
            Epoch::default(),
            Playback::Failed("could not start mpv".into()),
        ));

        assert!(app.playing.is_none());
        assert_eq!(app.status.as_deref(), Some("could not start mpv"));
    }

    #[tokio::test]
    async fn w_marks_watched_and_u_unwatched_whatever_the_row_said() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        let watched = |app: &App| match app.screen().and_then(Screen::selected) {
            Some(Row::Item(item)) => (item.is_watched(), item.offset_ms),
            _ => panic!("the movie should be selected"),
        };

        press(&mut app, KeyCode::Char('w'));
        assert_eq!(
            watched(&app),
            (true, None),
            "a half-watched movie is marked watched"
        );
        press(&mut app, KeyCode::Char('w'));
        assert_eq!(
            watched(&app),
            (true, None),
            "and stays watched when asked again"
        );

        press(&mut app, KeyCode::Char('u'));
        assert_eq!(watched(&app), (false, None), "u takes it back");
        press(&mut app, KeyCode::Char('u'));
        assert_eq!(watched(&app), (false, None), "and it stays unwatched");
    }

    #[tokio::test]
    async fn a_replaced_playbacks_ending_does_not_stop_the_one_that_replaced_it() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.handle(started("Andor"));

        let replaced = app.epoch;
        app.epoch.count += 1;
        start(&mut app, "Andor");

        app.handle(Msg::Playback(
            replaced,
            Playback::Ended {
                id: "1".into(),
                position_ms: 61_000,
                duration_ms: 120_000,
            },
        ));

        assert!(
            app.playing.is_some(),
            "the old playback's ending is not the new one's"
        );

        app.handle(Msg::Playback(
            app.epoch,
            Playback::Ended {
                id: "1".into(),
                position_ms: 61_000,
                duration_ms: 120_000,
            },
        ));
        assert!(app.playing.is_none());
    }

    #[tokio::test]
    async fn a_stopped_playbacks_late_news_only_records_how_far_it_got() {
        let (mut app, _rx) = test_app();
        app.cast = Some(castable());
        fill_home(&mut app);
        app.handle(started("Andor"));
        let stopped = app.epoch;
        app.handle(Msg::Cast(cast::Remote::Stop));

        let progress = |position_ms| Playback::Progress {
            position_ms,
            duration_ms: 120_000,
            paused: false,
        };
        app.handle(started("Andor"));
        app.handle(Msg::Playback(stopped, progress(61_000)));
        assert!(app.playing.is_none(), "stopped is stopped");

        let Msg::Playback(_, next) = started("Stalker") else {
            unreachable!()
        };
        app.handle(Msg::Playback(app.epoch, next));
        app.handle(Msg::Playback(app.epoch, progress(5_000)));
        app.handle(started("Andor"));
        app.handle(Msg::Playback(stopped, progress(61_000)));
        app.handle(Msg::Playback(
            stopped,
            Playback::Queued(Some(Slot {
                queue_id: 1,
                version: 1,
                item_id: 1,
            })),
        ));
        app.handle(Msg::Playback(
            stopped,
            Playback::Ended {
                id: "55".into(),
                position_ms: 300,
                duration_ms: 1000,
            },
        ));

        let playing = app.playing.as_ref().expect("the second title plays on");
        assert_eq!(playing.title, "Stalker");
        assert_eq!(playing.position_ms, 5_000);
        assert_eq!(playing.queued, None);
        let video = line(&app.cast.as_ref().unwrap().timeline(None), "video");
        assert!(video.contains("time=\"5000\""), "{video}");
        let Some(Row::Item(item)) = app.screen().and_then(Screen::selected) else {
            panic!("expected a movie");
        };
        assert_eq!(item.offset_ms, Some(300));
    }

    /// Home with film 55 of the first server, then film 55 of a second.
    fn two_films() -> (App, mpsc::Receiver<Msg>) {
        let (mut app, rx) = test_app();
        let (other, _) = test_app();
        app.servers.extend(other.servers);
        for server in [ServerId(0), ServerId(1)] {
            let [films, ..] = home_loads();
            app.apply(server, films);
        }
        (app, rx)
    }

    fn offsets(app: &App) -> Vec<Option<i64>> {
        let rows = app.screen().expect("a screen").visible();
        rows.filter_map(|row| match row {
            Row::Item(item) => Some(item.offset_ms),
            _ => None,
        })
        .collect()
    }

    #[tokio::test]
    async fn marking_a_film_leaves_the_other_servers_film_of_the_same_id_alone() {
        let (mut app, _rx) = two_films();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('w'));
        assert_eq!(offsets(&app), [Some(500), None]);

        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Char('w'));
        assert_eq!(app.marks.len(), 2, "neither waits for the other");
    }

    #[tokio::test]
    async fn late_progress_lands_on_the_server_it_was_played_from() {
        let (mut app, _rx) = two_films();
        let replaced = Epoch {
            count: 1,
            server: ServerId(1),
        };
        app.epoch.count = 2;
        app.handle(Msg::Playback(
            replaced,
            Playback::Advanced {
                id: "55".into(),
                position_ms: 300,
                duration_ms: 1000,
            },
        ));
        assert_eq!(
            offsets(&app),
            [Some(300), Some(500)],
            "the last played leads"
        );
        let Row::Item(film) = &app.stack[0].rows[3] else {
            panic!("a film");
        };
        assert_eq!(film.server, ServerId(1));
    }

    #[tokio::test]
    async fn a_failure_from_a_replaced_playback_does_not_stop_the_new_one_either() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.handle(started("Andor"));
        let replaced = app.epoch;
        app.epoch.count += 1;
        start(&mut app, "Andor");

        app.handle(Msg::Playback(
            replaced,
            Playback::Failed("the old one gave up".into()),
        ));

        assert!(app.playing.is_some(), "still playing");
        assert_eq!(
            app.status.as_deref(),
            Some("the old one gave up"),
            "but the failure is still worth saying"
        );
    }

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

    #[tokio::test]
    async fn changing_quality_mid_playback_starts_again_where_the_viewer_was() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.handle(started("Andor"));
        app.handle(Msg::Playback(
            Epoch::default(),
            Playback::Progress {
                position_ms: 61_000,
                duration_ms: 120_000,
                paused: false,
            },
        ));

        press(&mut app, KeyCode::Char('Q'));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);

        assert_eq!(app.pending, 1, "the item is fetched again to be restarted");
        assert_eq!(app.status.as_deref(), Some("restarting at 20 Mbps 1080p"));
    }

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
}
