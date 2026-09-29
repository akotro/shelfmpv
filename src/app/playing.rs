//! Starting, following and ending a playback, and what the viewer has watched.
//!
//! `App` does not run mpv; `playback::play` does, on its own task, and reports back as
//! messages. What lives here is the other half of that: which playback is the current
//! one, where it has reached, and folding that back into the rows already on screen so a
//! watched marker moves without refetching anything.

use super::*;

/// What the status bar shows while mpv runs.
pub struct Playing {
    pub title: String,
    pub id: String,
    pub key: String,
    pub kind: Kind,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub paused: bool,
    /// Where this sits in the server's play queue, for controllers that show one.
    pub queued: Option<Slot>,
}

impl App {
    pub(super) fn on_playback(&mut self, playback: Playback) {
        match playback {
            Playback::Started {
                title,
                id,
                key,
                kind,
                duration_ms,
                queued,
            } => {
                self.status = None;
                if let Some(cast) = self.cast.as_ref() {
                    cast.started(cast::plex::Snapshot {
                        kind,
                        id: id.clone(),
                        key: key.clone(),
                        time_ms: 0,
                        duration_ms,
                        paused: false,
                        queued,
                    });
                }
                self.playing = Some(Playing {
                    title,
                    id,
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
                id,
                position_ms,
                duration_ms,
            } => self.mark_progress(&id, position_ms, duration_ms),
            Playback::Ended {
                id,
                position_ms,
                duration_ms,
                epoch,
            } => {
                // Where it reached is worth folding in whichever playback this was; what
                // is playing *now* is only this one's to clear.
                self.mark_progress(&id, position_ms, duration_ms);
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
    pub(super) fn mark_progress(&mut self, id: &str, position_ms: i64, duration_ms: i64) {
        let finished = duration_ms > 0 && position_ms * 100 >= duration_ms * 90;
        self.update_item(id, |item| {
            if finished {
                item.offset_ms = None;
                item.play_count = Some(item.play_count.unwrap_or(0) + 1);
            } else {
                item.offset_ms = Some(position_ms);
            }
        });
    }

    /// Say so whatever the row already shows. A row can be behind the server, and an item
    /// watched before but started again is both watched and part way through; asking
    /// again is what clears the resume point.
    pub(super) fn mark_watched(&mut self, watched: bool) {
        let Some(Row::Item(item)) = self.stack.last().and_then(Screen::selected) else {
            return;
        };
        let Some(id) = item.id.clone() else {
            self.status = Some("item has no ratingKey".into());
            return;
        };
        let title = item.display_title();

        self.update_item(&id, |item| {
            item.offset_ms = None;
            item.play_count = Some(match watched {
                true => item.play_count.unwrap_or(0).max(1),
                false => 0,
            });
            item.played_leaves = item.leaves.map(|total| if watched { total } else { 0 });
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
            let msg = match server.mark(&id, watched).await {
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
    pub(super) fn update_item(&mut self, id: &str, edit: impl Fn(&mut Item)) {
        for screen in &mut self.stack {
            for row in &mut screen.rows {
                if let Row::Item(item) = row {
                    if item.id.as_deref() == Some(id) {
                        edit(item);
                    }
                }
            }
        }
    }

    /// The server list. Switching tears down everything tied to the current server, so
    /// it is refused outright while something is playing rather than half-done.
    /// The ladder, with the file itself at the top and whatever is in force marked.
    ///
    /// Built here rather than fetched: the choices are ours, not the server's, so this is
    /// the one menu that needs nothing from anybody.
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
        self.place(Screen::new("Quality".into(), Source::Quality, rows, total));
    }

    /// Ask for this much of a file from here on, and start what is playing again at the
    /// point it had reached.
    ///
    /// A conversion is settled when it is asked for - the server is already running an
    /// encoder at the old ceiling - so the only way to change one is to ask for another
    /// and throw the first away. Seeking within the new stream is what puts the viewer
    /// back where they were, which is why this costs a reload rather than a re-fetch.
    pub(super) fn choose_quality(&mut self, quality: Quality) {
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
                page: server.at(&key).await?,
                offset_ms,
            })
        });
    }

    /// `player` covers mpv being up before it has reported anything; `playing` covers a
    /// cast session this run did not launch. Either one means a switch would strand it.
    pub(super) fn busy_playing(&self) -> Option<String> {
        (self.player.is_some() || self.playing.is_some())
            .then(|| "stop playback before switching servers".into())
    }

    pub(super) fn play(&mut self) {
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
                playback::Request::from_playlist(&self.server, item, id.clone())
            }
            _ => playback::Request::new(&self.server, item),
        };
        match request {
            Err(reason) => self.status = Some(reason),
            Ok(request) => self.launch(request),
        }
    }

    pub(super) fn launch(&mut self, request: playback::Request) {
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
    pub(super) fn is_current(&self, epoch: Epoch) -> bool {
        epoch == self.epoch
    }

    pub(super) fn stop_player(&mut self) {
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
            id: "55".into(),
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
            id: "55".into(),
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
            id: "55".into(),
            position_ms: 950,
            duration_ms: 1000,
            epoch: 0,
        }));

        let Some(Row::Item(item)) = app.screen().and_then(Screen::selected) else {
            panic!("the movie should still be selected");
        };
        assert!(item.is_watched());
        assert_eq!(item.offset_ms, None, "a finished item has no resume point");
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

    // Ending playback refetches the home screen, which needs a runtime to spawn on.
    #[tokio::test]
    async fn stopping_partway_records_the_resume_point() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        app.handle(Msg::Playback(Playback::Ended {
            id: "55".into(),
            position_ms: 300,
            duration_ms: 1000,
            epoch: 0,
        }));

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

        app.handle(Msg::Playback(Playback::Failed {
            error: "could not start mpv".into(),
            epoch: 0,
        }));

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
            id: "1".into(),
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
            id: "1".into(),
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
}
