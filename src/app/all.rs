use super::*;
use crate::connect::Reaching;
use crate::state::PlexServer;

impl App {
    pub fn all_plex(reaching: Reaching, tx: mpsc::Sender<Msg>) -> Self {
        let mut app = Self::with(Vec::new(), tx);
        app.open_all(reaching);
        app
    }

    /// The one asked by controllers that name none.
    pub(super) fn primary(&self) -> ServerId {
        let Some(account) = &self.all_plex else {
            return ServerId::default();
        };
        let place =
            (self.servers.iter()).position(|known| Some(&known.id) == account.server_id.as_ref());
        place.map_or(NOBODY, ServerId)
    }

    pub(super) fn open_all(&mut self, reaching: Reaching) {
        self.list_all(reaching.state.plex.clone());
        self.join_all(async { Ok(reaching) });
    }

    fn list_all(&mut self, account: PlexAccount) {
        self.servers.clear();
        for known in &account.servers {
            self.list(known);
        }
        self.all_plex = Some(account);
    }

    /// One not seen before goes at the end, because the others must keep their `ServerId`.
    fn list(&mut self, known: &PlexServer) -> ServerId {
        let place = self.servers.iter().position(|old| old.id == known.id);
        let place = place.unwrap_or_else(|| {
            self.servers.push(Known::default());
            self.servers.len() - 1
        });
        let listed = &mut self.servers[place];
        listed.id = known.id.clone();
        listed.name = Some(known.name.clone());
        listed.owned = known.owned;
        ServerId(place)
    }

    pub(super) fn reach_missing(&mut self) {
        let Some(account) = &self.all_plex else {
            return;
        };
        if self.servers.iter().any(|known| known.server.is_none()) {
            let token = account.token.clone();
            self.join_all(async move {
                let state = State::load()?;
                // Another account's token would let a mark here change that user's history.
                if state.plex.token != token {
                    bail!("the plex.tv sign-in has changed - restart shelfmpv to use it");
                }
                Ok(Reaching::start(Http::new(&state.client_id)?, state))
            });
        }
    }

    fn join_all(
        &mut self,
        reaching: impl std::future::Future<Output = Result<Reaching>> + Send + 'static,
    ) {
        let (switches, tx) = (self.switches, self.tx.clone());
        self.run(NOBODY, None, async move {
            let mut reaching = reaching.await?;
            while let Some((known, server)) = reaching.next().await {
                let joined = Msg::Joined {
                    switches,
                    known,
                    server,
                };
                let _ = tx.send(joined).await;
            }
            let listed = reaching.finish().await;
            let listed = listed.inspect_err(|e| {
                tracing::warn!("could not list or save all Plex servers: {e:#}");
            });
            Ok(Load::Reached(listed.ok()))
        });
    }

    pub(super) fn join(&mut self, known: &PlexServer, server: plex::Server) {
        let id = self.list(known);
        let base = server.base.clone();
        let before = self.servers[id.0].server.replace(server.into());
        if before.is_none_or(|before| before.base() != base) {
            if id == self.primary() {
                if let Some(cast) = &self.cast {
                    cast.retarget(cast::plex::Target::new(&known.id, &base));
                }
            }
            if self.watching {
                self.listen_to(id);
            }
            self.load_home_of(id);
        }
        self.rebuild_home(None);
    }

    pub(super) fn reached(&mut self, listed: Option<Vec<PlexServer>>) {
        for known in listed.iter().flatten() {
            self.list(known);
        }
        self.rebuild_home(None);
        let on_account = |id: &str| {
            (listed.as_ref()).is_none_or(|listed| listed.iter().any(|known| known.id == id))
        };
        let missing: Vec<_> = (self.servers.iter())
            .filter(|known| known.server.is_none() && on_account(&known.id))
            .filter_map(|known| known.name.as_deref())
            .collect();
        if !missing.is_empty() {
            self.status = Some(format!("could not reach {}", missing.join(", ")));
            self.offer_retry(ServerId::default(), Source::Home, false);
        }
    }

    /// What belongs to the servers in use goes with them.
    pub(super) fn leave_servers(&mut self) {
        self.switches += 1;
        self.stop_player();
        self.switched_at = self.epoch.count;
        self.lookups = Arc::new(Semaphore::new(LOOKUPS));
        self.marks.clear();
        self.posters.clear();
        self.details.clear();
        self.stack.clear();
    }
}

pub(super) async fn reach_all(
    state: State,
    casting: Option<cast::plex::Setup>,
    tx: mpsc::Sender<Msg>,
) -> Result<Load> {
    let mut reaching = Reaching::start(Http::new(&state.client_id)?, state);
    reaching.any().await?;
    reaching.choose().await?;
    let cast = match casting {
        Some(setup) => {
            let (target, http) = (reaching.cast_target(), reaching.http.clone());
            cast::plex::try_start(setup, target, http, tx).await
        }
        None => None,
    };
    Ok(Load::SwitchedToAll {
        reaching: Box::new(reaching),
        cast,
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::fixtures::*;
    use super::*;
    use wiremock::matchers::{any, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    // Port 1 needs privileges to bind, so nothing answers.
    pub(in crate::app) const DEAD: &str = "http://127.0.0.1:1";
    const FEED: &str = "/:/eventsource/notifications";

    fn known(id: &str) -> PlexServer {
        PlexServer {
            id: id.into(),
            name: format!("name-{id}"),
            owned: false,
            connection: None,
        }
    }

    /// All servers chosen, with these saved. "a" is the primary.
    pub(in crate::app) fn choosing_all(saved: &[&str]) -> (App, mpsc::Receiver<Msg>) {
        let mut state = signed_in(serde_json::json!({ "kind": "plex" }));
        state.choose_all_plex("a");
        state.plex.servers = saved.iter().map(|id| known(id)).collect();
        let (tx, rx) = mpsc::channel(16);
        let mut app = App::with(Vec::new(), tx);
        app.list_all(state.plex);
        (app, rx)
    }

    pub(in crate::app) fn joined(switches: u64, id: &str, base: &str) -> Msg {
        Msg::Joined {
            switches,
            known: known(id),
            server: plex::Server::new(
                Http::new("test-client").expect("client builds"),
                base.into(),
                "token".into(),
                Some(id.into()),
            ),
        }
    }

    async fn with_a_library() -> MockServer {
        let mock = MockServer::start().await;
        let library = r#"{"MediaContainer":{"Directory":[
            {"key":"1","title":"Movies","type":"movie"}]}}"#;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200).set_body_string(library))
            .mount(&mock)
            .await;
        mock
    }

    pub(in crate::app) async fn home_settles(app: &mut App, rx: &mut mpsc::Receiver<Msg>) {
        settle(app, rx, "home", |app| app.pending == 0).await;
    }

    #[tokio::test]
    async fn a_late_server_joins_and_answering_again_replaces_it() {
        let (first, failing, second) = (
            with_a_library().await,
            MockServer::start().await,
            with_a_library().await,
        );
        let (mut app, mut rx) = choosing_all(&["a"]);
        app.handle(joined(0, "a", &first.uri()));
        home_settles(&mut app, &mut rx).await;
        assert!(labels(&app).contains(&"[Movies]".to_string()));

        app.handle(joined(0, "b", &failing.uri()));
        home_settles(&mut app, &mut rx).await;
        let named = [
            "# Libraries",
            "[Movies · name-a]",
            "# Playlists · name-a",
            "# Playlists · name-b",
        ];
        assert_eq!(labels(&app), named, "though all its requests failed");

        app.handle(joined(0, "b", &second.uri()));
        home_settles(&mut app, &mut rx).await;
        let whole = [
            "# Libraries",
            "[All Movies]",
            "[Movies · name-a]",
            "[Movies · name-b]",
            "# Playlists · name-a",
            "# Playlists · name-b",
        ];
        assert_eq!(labels(&app), whole);

        app.handle(joined(0, "b", &second.uri()));
        assert_eq!(app.pending, 0, "the same address has nothing new to say");
        assert_eq!(labels(&app), whole);
    }

    fn saved_at(id: &str, uri: &str) -> PlexServer {
        PlexServer {
            connection: Some(crate::state::PlexConnection {
                uri: uri.into(),
                token: "token".into(),
                route: crate::state::Route::Remote,
            }),
            ..known(id)
        }
    }

    async fn plex_tv(answer: ResponseTemplate) -> (MockServer, Http) {
        let mock = MockServer::start().await;
        Mock::given(path("/api/v2/resources"))
            .respond_with(answer)
            .mount(&mock)
            .await;
        let http = Http::new("test-client").expect("client builds");
        let http = http.with_plex_tv(mock.uri());
        (mock, http)
    }

    #[tokio::test]
    async fn every_server_named_as_missing_has_its_cause_logged_though_plex_tv_failed() {
        let (_plex_tv, http) = plex_tv(ResponseTemplate::new(500)).await;
        let mut state = signed_in(serde_json::json!({ "kind": "plex" }));
        state.choose_all_plex("a");
        state.plex.servers = vec![saved_at("a", DEAD), known("b")];
        let (mut app, mut rx) = choosing_all(&["a", "b"]);
        let _guard = logging(&app);
        app.open_all(Reaching::start(http, state));
        home_settles(&mut app, &mut rx).await;

        let expected = "could not reach name-a, name-b, r to retry";
        assert_eq!(app.status_line().as_deref(), Some(expected));
        let logged = logged(&app);
        assert_eq!(logged.len(), 3, "{logged:?}");
        for cause in [
            "could not reach server 'name-a': error sending request",
            "could not reach server 'name-b': no address is saved",
        ] {
            let named = logged.iter().filter(|line| line.starts_with(cause));
            assert_eq!(named.count(), 1, "{logged:?}");
        }
    }

    #[tokio::test]
    async fn only_a_server_that_no_address_reaches_is_warned_about() {
        let live = MockServer::start().await;
        let identity = |id: &str| {
            let identity = serde_json::json!({ "MediaContainer": { "machineIdentifier": id } });
            ResponseTemplate::new(200).set_body_json(identity)
        };
        for id in ["moved", "saved"] {
            Mock::given(path(format!("/{id}/identity")))
                .respond_with(identity(id))
                .mount(&live)
                .await;
        }
        let at = |id: &str| format!("{}/{id}", live.uri());
        let listed = |id: &str, uri: &str| {
            serde_json::json!({ "name": id, "clientIdentifier": id, "provides": "server",
                "accessToken": "token", "connections": [{ "uri": uri, "protocol": "http" }] })
        };
        let resources = serde_json::json!([
            listed("moved", &at("moved")),
            listed("saved", DEAD),
            { "name": "tokenless", "clientIdentifier": "tokenless", "provides": "server" },
        ]);
        let (_plex_tv, http) = plex_tv(ResponseTemplate::new(200).set_body_json(resources)).await;
        let account = PlexAccount {
            token: Some("token".into()),
            servers: vec![saved_at("moved", DEAD), saved_at("saved", &at("saved"))],
            ..PlexAccount::default()
        };
        let (app, _rx) = test_app();
        let _guard = logging(&app);
        let (found, _found) = mpsc::channel(8);
        let reached = plex::discover::reach_all(&http, &account, found).await;
        assert_eq!(reached.expect("plex.tv answers").len(), 3);
        assert_eq!(logged(&app), ["server 'tokenless' has no accessToken"]);
    }

    #[tokio::test]
    async fn a_late_servers_copy_folds_into_the_row_already_shown() {
        let films = |id: &str, played: i64| {
            serde_json::json!({ "MediaContainer": { "Metadata": [
                { "type": "movie", "title": format!("Only {id}"), "ratingKey": "1",
                  "lastViewedAt": played + 50 },
                { "type": "movie", "title": "Solaris", "ratingKey": format!("2{id}"),
                  "guid": "plex://movie/s", "lastViewedAt": played }
            ]}})
        };
        let (mut app, mut rx) = choosing_all(&["a"]);
        // The last one is "b" again at a better address.
        for (id, played, copies) in [("a", 100, 1), ("b", 200, 2), ("b", 200, 2)] {
            let mock = MockServer::start().await;
            Mock::given(any())
                .respond_with(ResponseTemplate::new(200).set_body_json(films(id, played)))
                .mount(&mock)
                .await;
            app.handle(joined(0, id, &mock.uri()));
            home_settles(&mut app, &mut rx).await;
            if id == "a" {
                press(&mut app, KeyCode::Down);
            }

            let shown = labels(&app);
            let rows = shown.iter().filter(|label| *label == "Solaris");
            assert_eq!(rows.count(), 1, "{shown:?}");
            let Some(Row::Item(film)) = app.stack[0].selected() else {
                panic!("a film");
            };
            assert_eq!(film.id, Some(format!("2{id}")), "the cursor stays on it");
            assert_eq!(film.keys().count(), copies);
        }
    }

    #[tokio::test]
    async fn a_server_that_answers_after_a_switch_is_dropped() {
        let (mut app, _rx) = choosing_all(&["a", "b"]);
        app.handle(joined(0, "a", DEAD));
        app.handle(switched_to("spare", "server-2", "http://spare:32400"));
        app.handle(joined(0, "b", DEAD));
        assert_eq!(app.servers.len(), 1);
        assert_eq!(first_server(&app).base(), "http://spare:32400");
    }

    #[tokio::test]
    async fn news_from_one_server_asks_only_that_server() {
        let (first, second) = (with_a_library().await, with_a_library().await);
        let (mut app, mut rx) = choosing_all(&["a", "b"]);
        app.handle(joined(0, "a", &first.uri()));
        app.handle(joined(0, "b", &second.uri()));
        home_settles(&mut app, &mut rx).await;
        first.reset().await;

        let scanned = "event: activity\ndata: {\"ActivityNotification\":{\"event\":\"ended\",\
                       \"Activity\":{\"type\":\"library.update.section\"}}}\n\n";
        Mock::given(path(FEED))
            .respond_with(ResponseTemplate::new(200).set_body_string(scanned))
            .with_priority(1)
            .expect(1)
            .mount(&second)
            .await;
        app.watch_server();
        settle(&mut app, &mut rx, "the news", |app| app.pending == 3).await;
        home_settles(&mut app, &mut rx).await;
        let asked = first.received_requests().await.expect("recorded");
        assert!(asked.iter().all(|request| request.url.path() == FEED));
    }

    #[tokio::test]
    async fn news_reloads_the_open_screen_only_if_it_shows_that_server() {
        let (mut app, _rx) = choosing_all(&["a", "b", "c"]);
        for id in ["a", "b"] {
            app.handle(joined(0, id, DEAD));
        }
        let [first, second, unconnected] = [0, 1, 2].map(ServerId);
        let film = Item {
            id: Some("1".into()),
            ..Item::default()
        };
        let folded = Item {
            copies: vec![Key {
                server: second,
                id: "2".into(),
            }],
            ..film.clone()
        };
        let children = Source::Children("9".into());
        for (source, item, news, asked) in [
            (children.clone(), &film, Msg::Refresh(first), 4),
            (children.clone(), &film, Msg::Refresh(second), 3),
            (children.clone(), &folded, Msg::Refresh(second), 4),
            (children, &film, Msg::Refresh(unconnected), 0),
            (Source::Sessions, &film, Msg::Sessions(first), 1),
            (Source::Sessions, &film, Msg::Sessions(second), 0),
        ] {
            app.stack.truncate(1);
            let rows = vec![Row::Item(item.clone())];
            app.stack
                .push(Screen::new(first, "Open".into(), source, rows, 1));
            app.pending = 0;
            app.handle(news);
            assert_eq!(app.pending, asked);
            assert_eq!(app.status, None);
        }

        for (status, kept) in [("name-a: gone", true), ("name-b: gone", false)] {
            app.status = Some(status.into());
            app.handle(Msg::Refresh(second));
            assert_eq!(app.status.is_some(), kept, "{status}");
        }
    }

    #[tokio::test]
    async fn asking_again_because_of_news_clears_only_what_blames_that_server() {
        let (mut app, _rx) = choosing_all(&["a", "b"]);
        app.handle(joined(0, "a", DEAD));
        app.handle(joined(0, "b", DEAD));
        let second = ServerId(1);
        for (source, sessions) in [
            (Source::Children("9".into()), false),
            (Source::Section("1".into()), false),
            (Source::Sessions, true),
        ] {
            app.stack.truncate(1);
            app.stack
                .push(Screen::new(second, "Open".into(), source, Vec::new(), 0));
            for (status, kept) in [("name-a: gone", true), ("name-b: gone", false)] {
                app.status = Some(status.into());
                app.pending = 0;
                app.handle(match sessions {
                    true => Msg::Sessions(second),
                    false => Msg::Refresh(second),
                });
                assert!(app.pending > 0);
                assert_eq!(app.status.is_some(), kept, "{status}");
            }
        }
    }

    #[tokio::test]
    async fn news_from_one_server_keeps_what_another_said_of_its_items() {
        let second = ServerId(1);
        for (news, under_way) in [
            (Msg::Refresh(second), false),
            (Msg::Refresh(second), true),
            (Msg::Sessions(second), false),
            (Msg::Sessions(second), true),
        ] {
            let first = with_a_library().await;
            let film = r#"{"MediaContainer":{"Metadata":[
                {"type":"movie","title":"Solaris","ratingKey":"1"}]}}"#;
            Mock::given(path("/library/metadata/1"))
                .respond_with(ResponseTemplate::new(200).set_body_string(film))
                .with_priority(1)
                .expect(1)
                .mount(&first)
                .await;
            let (mut app, mut rx) = choosing_all(&["a", "b"]);
            app.handle(joined(0, "a", &first.uri()));
            app.handle(joined(0, "b", DEAD));
            home_settles(&mut app, &mut rx).await;

            let described = |app: &App| app.details.get(&Key::on_first("1")).is_some();
            let films = Source::Children("9".into());
            let rows = item_rows(ServerId(0), page(film).items).collect();
            app.stack
                .push(Screen::new(ServerId(0), "Films".into(), films, rows, 1));
            app.handle(Msg::Tick);
            if !under_way {
                settle(&mut app, &mut rx, "the description", described).await;
            }
            let (title, source) = ("Now Playing".into(), Source::Sessions);
            app.stack
                .push(Screen::new(second, title, source, Vec::new(), 0));
            app.handle(news);
            press(&mut app, KeyCode::Esc);
            settle(&mut app, &mut rx, "the description", described).await;
        }
    }

    #[tokio::test]
    async fn every_server_has_one_listener_until_it_is_left() {
        async fn listeners(app: &mut App, rx: &mut mpsc::Receiver<Msg>) -> usize {
            home_settles(app, rx).await;
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            // The app holds one sender itself, and each listener another.
            app.tx.strong_count() - 1
        }
        let better = MockServer::start().await;
        let (mut app, mut rx) = choosing_all(&["a", "b"]);
        app.handle(joined(0, "a", DEAD));
        app.watch_server();
        assert_eq!(listeners(&mut app, &mut rx).await, 1);
        app.handle(joined(0, "b", DEAD));
        assert_eq!(listeners(&mut app, &mut rx).await, 2, "it came late");
        app.handle(joined(0, "b", &better.uri()));
        assert_eq!(listeners(&mut app, &mut rx).await, 2, "in place of the old");
        let asked = better.received_requests().await.expect("recorded");
        assert!(asked.iter().any(|request| request.url.path() == FEED));

        app.handle(switched_to("spare", "server-2", DEAD));
        assert_eq!(listeners(&mut app, &mut rx).await, 1, "only the new one");
        app.shutdown(rx).await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(app.tx.strong_count(), 1);
    }

    #[tokio::test]
    async fn only_servers_still_on_the_account_are_called_unreachable() {
        let (mut app, _rx) = choosing_all(&["a", "gone"]);
        for (listed, status) in [
            (None, "could not reach name-a, name-gone"),
            (Some(vec![known("a")]), "could not reach name-a"),
        ] {
            app.handle(Msg::Loaded(Box::new(Load::Reached(listed))));
            assert_eq!(app.status.as_deref(), Some(status));
        }
        assert_eq!(app.servers.len(), 2, "its place is kept");
    }

    #[tokio::test]
    async fn an_unreachable_primary_is_named_and_the_others_can_be_used() {
        let second = with_a_library().await;
        let (mut app, mut rx) = choosing_all(&["b", "a"]);
        app.cast = Some(castable());
        app.handle(joined(0, "b", &second.uri()));
        home_settles(&mut app, &mut rx).await;
        app.pending = 1;
        app.handle(Msg::Loaded(Box::new(Load::Reached(Some(vec![
            known("b"),
            known("a"),
            known("new"),
        ])))));
        let status = app.status.as_deref();
        assert_eq!(status, Some("could not reach name-a, name-new"));

        press(&mut app, KeyCode::Char('g'));
        press(&mut app, KeyCode::Enter);
        settle(&mut app, &mut rx, "the library", |app| app.stack.len() == 2).await;
        assert_eq!(app.server_name(), Some("name-b"));

        app.handle(joined(0, "a", DEAD));
        app.epoch.server = app.primary();
        start(&mut app, "Andor");
        let video = line(&app.cast.as_ref().unwrap().timeline(None), "video");
        assert!(video.contains("machineIdentifier=\"a\""), "{video}");
        assert!(video.contains("address=\"127.0.0.1\""), "{video}");
    }

    fn cast_play(app: &mut App, server: Option<&str>) {
        app.handle(Msg::Cast(cast::Remote::Play(cast::Chosen {
            server: server.map(str::to_string),
            ..cast::Chosen::new("/library/metadata/901", 0)
        })));
    }

    #[tokio::test]
    async fn a_controller_plays_from_the_server_it_names() {
        let (first, second) = (with_a_library().await, with_a_library().await);
        let (mut app, mut rx) = choosing_all(&["a", "b", "c"]);
        app.handle(joined(0, "a", &first.uri()));
        app.handle(joined(0, "b", &second.uri()));
        home_settles(&mut app, &mut rx).await;
        for mock in [&first, &second] {
            mock.reset().await;
            let film = r#"{"MediaContainer":{"Metadata":[{"type":"movie","title":"Solaris",
                "ratingKey":"901","Media":[{"Part":[{"key":"/library/parts/9/file.mkv"}]}]}]}}"#;
            Mock::given(wiremock::matchers::path("/library/metadata/901"))
                .respond_with(ResponseTemplate::new(200).set_body_string(film))
                .mount(mock)
                .await;
        }
        app.how.mpv.binary = "shelfmpv-no-such-player".into();

        for (named, status) in [
            ("c", "name-c is not connected"),
            ("d", "the server that item is on is not connected"),
        ] {
            cast_play(&mut app, Some(named));
            assert_eq!(app.pending, 0);
            assert_eq!(app.status.as_deref(), Some(status));
        }

        for (named, place) in [(Some("b"), 1), (None, 0)] {
            cast_play(&mut app, named);
            settle(&mut app, &mut rx, "the film", |app| app.pending == 0).await;
            assert!(app.player.is_some(), "{:?}", app.status);
            assert_eq!(app.epoch.server, ServerId(place));
        }
    }

    #[tokio::test]
    async fn controllers_are_told_the_server_of_what_plays_and_then_the_primary() {
        let (mut app, _rx) = choosing_all(&["a", "b"]);
        let cast = castable();
        app.cast = Some(cast.clone());
        app.handle(joined(0, "b", "http://localhost:1"));
        app.epoch.server = ServerId(1);
        start(&mut app, "Andor");
        let names = |id: &str, address: &str, port: u16| {
            let video = line(&cast.timeline(None), "video");
            let named = format!(
                r#"machineIdentifier="{id}" protocol="http" address="{address}" port="{port}""#
            );
            assert!(video.contains(&named), "{video}");
        };
        names("b", "localhost", 1);
        assert_eq!(cast.server_host(), "pms.example.com");

        app.handle(joined(0, "a", DEAD));
        names("b", "localhost", 1);
        assert_eq!(cast.server_host(), "127.0.0.1");

        app.handle(Msg::Cast(cast::Remote::Stop));
        assert!(!cast.timeline(None).contains("machineIdentifier"));
        app.epoch.server = ServerId(0);
        start(&mut app, "Stalker");
        names("a", "127.0.0.1", 1);
    }
}
