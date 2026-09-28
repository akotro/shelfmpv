//! Doing as another device asks.
//!
//! A controller's command takes the same route a keypress does rather than reaching into
//! the player itself, so the task that owns the mpv socket stays its only writer and
//! there is one path through the state machine rather than two.

use super::*;

impl App {
    /// Do as another device asks. Commands take the same route a keypress does, so the
    /// task that owns the mpv socket remains its only writer.
    pub(super) fn on_cast(&mut self, remote: cast::Remote) {
        match remote {
            cast::Remote::Play(chosen) => {
                self.spawn(move |server| async move {
                    Ok(Load::Chosen {
                        page: server.named(&chosen.key).await?,
                        chosen: Box::new(chosen),
                    })
                });
            }
            cast::Remote::Add { ids, next } => match self.player.as_ref() {
                Some(player) => player.command(playback::Command::Add { ids, next }),
                // With nothing playing there is nothing to go after, and the list is
                // simply what to play.
                None => {
                    let Some(key) = ids.first().cloned() else {
                        return;
                    };
                    self.on_cast(cast::Remote::Play(cast::Chosen {
                        queue: Some((ids, 0)),
                        ..cast::Chosen::new(key, 0)
                    }));
                }
            },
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

    /// Play what a controller chose, the way it chose it.
    pub(super) fn play_chosen(&mut self, page: PageItems, chosen: &cast::Chosen) {
        match chosen_request(&self.server, page, chosen) {
            Ok(request) => self.launch(request),
            Err(reason) => self.status = Some(reason),
        }
    }

    pub(super) fn navigate(&mut self, nav: cast::Nav) {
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
}

fn chosen_request(
    server: &Server,
    page: PageItems,
    chosen: &cast::Chosen,
) -> Result<playback::Request, String> {
    let mut item = page
        .items
        .into_iter()
        .next()
        .ok_or("that item is not on this server")?;
    chosen.apply(&mut item);
    let mut request = playback::Request::starting_at(server, &item, chosen.offset_ms)?;
    // A list of one is how a controller asks for a single episode, and the episodes
    // after it follow it just as they would if it were picked here.
    if let Some((ids, at)) = chosen.queue.clone().filter(|(ids, _)| ids.len() > 1) {
        request.follow = Some(crate::media::Follow::Given { ids, at });
    }
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::super::fixtures::*;
    use super::*;

    #[tokio::test]
    async fn a_remote_asking_for_an_item_sends_us_to_look_it_up() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Cast(cast::Remote::Play(cast::Chosen::new(
            "/library/metadata/901",
            61_000,
        ))));
        assert_eq!(app.pending, 1);
    }

    /// Added to nothing, a list is just what to play.
    #[tokio::test]
    async fn a_list_added_with_nothing_playing_is_played() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Cast(cast::Remote::Add {
            ids: Vec::new(),
            next: true,
        }));
        assert_eq!(app.pending, 0, "an empty list is nothing to look up");
        app.handle(Msg::Cast(cast::Remote::Add {
            ids: vec!["/library/metadata/901".into()],
            next: true,
        }));
        assert_eq!(app.pending, 1);
    }

    #[tokio::test]
    async fn a_remote_asking_for_something_this_server_does_not_have_says_so() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(Load::Chosen {
            page: page(r#"{"MediaContainer":{}}"#),
            chosen: Box::new(cast::Chosen::new("/library/metadata/1", 0)),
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
        app.handle(Msg::Loaded(Box::new(Load::Chosen {
            page: page(
                r#"{"MediaContainer":{"Metadata":[{"type":"show","title":"Andor","ratingKey":"1"}]}}"#,
            ),
            chosen: Box::new(cast::Chosen::new("/library/metadata/1", 0)),
        })));

        assert!(app.player.is_none());
        assert!(app.status.is_some());
    }

    fn one_episode() -> PageItems {
        page(
            r#"{"MediaContainer":{"Metadata":[{"type":"episode","title":"Pilot","ratingKey":"7",
                "viewOffset":5000,"Media":[{"Part":[{"key":"/library/parts/7/file.mkv"}]}]}]}}"#,
        )
    }

    /// A controller's list is what follows, from the slot it chose, and its offset beats
    /// where the server says the item was left.
    #[tokio::test]
    async fn a_controllers_list_is_what_follows_the_item_it_chose() {
        let (app, _rx) = test_app();
        let chosen = cast::Chosen {
            queue: Some((vec!["7".into(), "8".into(), "7".into()], 2)),
            ..cast::Chosen::new("7", 61_000)
        };
        let request = chosen_request(&app.server, one_episode(), &chosen).expect("playable");
        assert_eq!(request.entry.start_ms, 61_000);
        assert_eq!(
            request.follow,
            Some(crate::media::Follow::Given {
                ids: vec!["7".into(), "8".into(), "7".into()],
                at: 2,
            })
        );
    }

    /// One item is how a controller asks for a single episode, which is followed by the
    /// rest of its show here as it would be if it were picked from the list.
    #[tokio::test]
    async fn a_controllers_list_of_one_is_followed_as_if_picked_here() {
        let (app, _rx) = test_app();
        let chosen = cast::Chosen {
            queue: Some((vec!["7".into()], 0)),
            ..cast::Chosen::new("7", 0)
        };
        let request = chosen_request(&app.server, one_episode(), &chosen).expect("playable");
        let own = playback::Request::new(&app.server, &one_episode().items[0]).unwrap();
        assert_eq!(request.follow, own.follow);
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

    #[tokio::test]
    async fn reaching_the_end_leaves_remotes_showing_nothing_playing() {
        let (mut app, _rx) = test_app();
        app.cast = Some(castable());
        app.handle(started("Stalker"));
        app.handle(Msg::Playback(Playback::Ended {
            id: "1".into(),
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
}
