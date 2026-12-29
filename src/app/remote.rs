use super::*;

impl App {
    pub(super) fn on_cast(&mut self, remote: cast::Remote) {
        match remote {
            cast::Remote::Play(chosen) => {
                self.asked += 1;
                let asked = self.asked;
                let server = match &chosen.server {
                    None => self.primary(),
                    Some(id) => match self.servers.iter().position(|known| known.id == *id) {
                        Some(place) => ServerId(place),
                        None => {
                            self.status =
                                Some("the server that item is on is not connected".into());
                            return;
                        }
                    },
                };
                self.spawn(server, None, move |server| async move {
                    Ok(Load::Chosen {
                        asked,
                        page: server.named(&chosen.key).await?,
                        chosen: Box::new(chosen),
                    })
                });
            }
            cast::Remote::Add { ids, next } => match self.player.as_ref() {
                Some(player) => player.command(playback::Command::Add { ids, next }),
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
                // mpv is never asked its volume, so the timeline only knows what we set
                // it to and has to be told here.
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

    pub(super) fn play_chosen(&mut self, id: ServerId, page: PageItems, chosen: &cast::Chosen) {
        let Some(server) = self.server(id) else {
            return;
        };
        match chosen_request(server, page, chosen) {
            Ok(request) => self.launch(id, request),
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
            // `KeyCode::Home` means "top of the list" to the keyboard; a remote's Home
            // means the bottom of the stack.
            cast::Nav::Home => {
                self.stack.truncate(1);
                self.versions = None;
                return;
            }
        };
        let was_open = self.versions.is_some();
        self.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        // A controller is not asked which version, so it gets the first.
        if !was_open {
            self.play_version();
        }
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
    // A one-item list is a single episode, not a queue; the show follows as a local pick.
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

    #[tokio::test]
    async fn a_server_used_alone_only_plays_what_is_on_it() {
        let (mut app, _rx) = test_app();
        let play = |server: &str| {
            Msg::Cast(cast::Remote::Play(cast::Chosen {
                server: Some(server.into()),
                ..cast::Chosen::new("/library/metadata/901", 0)
            }))
        };
        app.handle(play("elsewhere"));
        assert_eq!(app.pending, 0);
        assert!(app.status.is_some());
        app.handle(play("test-machine"));
        assert_eq!(app.pending, 1);

        app.handle(switched_to("spare", "server-2", "http://spare:32400"));
        let pending = app.pending;
        app.handle(play("test-machine"));
        assert_eq!(app.pending, pending, "that server was left");
        app.handle(play("server-2"));
        assert_eq!(app.pending, pending + 1);
    }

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
            asked: 0,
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
            asked: 0,
            page: page(
                r#"{"MediaContainer":{"Metadata":[{"type":"show","title":"Andor","ratingKey":"1"}]}}"#,
            ),
            chosen: Box::new(cast::Chosen::new("/library/metadata/1", 0)),
        })));

        assert!(app.player.is_none());
        assert!(app.status.is_some());
    }

    #[tokio::test]
    async fn only_the_latest_request_to_play_is_carried_out() {
        let (mut app, _rx) = test_app();
        let looked_up = |asked| {
            Msg::Loaded(Box::new(Load::Chosen {
                asked,
                page: page(r#"{"MediaContainer":{}}"#),
                chosen: Box::new(cast::Chosen::new("/library/metadata/1", 0)),
            }))
        };
        let play = |key| Msg::Cast(cast::Remote::Play(cast::Chosen::new(key, 0)));

        app.handle(play("/library/metadata/1"));
        let first = app.asked;
        app.handle(play("/library/metadata/2"));
        let second = app.asked;

        app.handle(looked_up(first));
        assert!(app.status.is_none(), "the first was overtaken");

        app.handle(Msg::Cast(cast::Remote::Stop));
        app.handle(looked_up(second));
        assert!(app.status.is_none(), "stop also calls off what was coming");

        app.handle(play("/library/metadata/3"));
        app.handle(looked_up(app.asked));
        assert!(app.status.is_some(), "the latest is answered");
    }

    fn one_episode() -> PageItems {
        page(
            r#"{"MediaContainer":{"Metadata":[{"type":"episode","title":"Pilot","ratingKey":"7",
                "viewOffset":5000,"Media":[{"Part":[{"key":"/library/parts/7/file.mkv"}]}]}]}}"#,
        )
    }

    #[tokio::test]
    async fn a_controllers_list_is_what_follows_the_item_it_chose() {
        let (app, _rx) = test_app();
        let chosen = cast::Chosen {
            queue: Some((vec!["7".into(), "8".into(), "7".into()], 2)),
            ..cast::Chosen::new("7", 61_000)
        };
        let request = chosen_request(first_server(&app), one_episode(), &chosen).expect("playable");
        assert_eq!(request.entry.start_ms, 61_000);
        assert_eq!(
            request.follow,
            Some(crate::media::Follow::Given {
                ids: vec!["7".into(), "8".into(), "7".into()],
                at: 2,
            })
        );
    }

    #[tokio::test]
    async fn a_controllers_list_of_one_is_followed_as_if_picked_here() {
        let (app, _rx) = test_app();
        let chosen = cast::Chosen {
            queue: Some((vec!["7".into()], 0)),
            ..cast::Chosen::new("7", 0)
        };
        let request = chosen_request(first_server(&app), one_episode(), &chosen).expect("playable");
        let own = playback::Request::new(first_server(&app), &one_episode().items[0]).unwrap();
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
        app.handle(Msg::Playback(
            Epoch::default(),
            Playback::Progress {
                position_ms: 61_000,
                duration_ms: 9_660_000,
                paused: true,
            },
        ));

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
        app.handle(Msg::Playback(
            Epoch::default(),
            Playback::Ended {
                id: "1".into(),
                position_ms: 9_660_000,
                duration_ms: 9_660_000,
            },
        ));

        assert!(
            line(&app.cast.as_ref().unwrap().timeline(None), "video").contains("state=\"stopped\"")
        );
    }

    #[tokio::test]
    async fn playback_failing_leaves_remotes_showing_nothing_playing() {
        let (mut app, _rx) = test_app();
        app.cast = Some(castable());
        app.handle(started("Stalker"));
        app.handle(Msg::Playback(
            Epoch::default(),
            Playback::Failed("no such file".into()),
        ));

        assert!(
            line(&app.cast.as_ref().unwrap().timeline(None), "video").contains("state=\"stopped\"")
        );
    }
}
