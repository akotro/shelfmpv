use super::*;
use crate::connect::Reaching;
use crate::state::PlexServer;

impl App {
    pub fn all_plex(reaching: Reaching, tx: mpsc::Sender<Msg>) -> Self {
        let mut app = Self::with(Vec::new(), tx);
        app.open_all(reaching);
        app
    }

    /// The one asked by searches and by controllers that name none, and whose changes are followed.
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
        self.run(NOBODY, async move {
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
                tracing::debug!("could not list or save all Plex servers: {e:#}");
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
                if self.watching {
                    self.watch_server();
                }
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
mod tests {
    use super::super::fixtures::*;
    use super::*;
    use wiremock::matchers::any;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    // Port 1 needs privileges to bind, so nothing answers.
    const DEAD: &str = "http://127.0.0.1:1";

    fn known(id: &str) -> PlexServer {
        PlexServer {
            id: id.into(),
            name: format!("name-{id}"),
            owned: false,
            connection: None,
        }
    }

    /// All servers chosen, with these saved. "a" is the primary.
    fn choosing_all(saved: &[&str]) -> (App, mpsc::Receiver<Msg>) {
        let mut state = signed_in(serde_json::json!({ "kind": "plex" }));
        state.choose_all_plex("a");
        state.plex.servers = saved.iter().map(|id| known(id)).collect();
        let (tx, rx) = mpsc::channel(16);
        let mut app = App::with(Vec::new(), tx);
        app.list_all(state.plex);
        (app, rx)
    }

    fn joined(switches: u64, id: &str, base: &str) -> Msg {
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

    async fn home_settles(app: &mut App, rx: &mut mpsc::Receiver<Msg>) {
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
        app.watch_server();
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
        assert!(app.events.is_none(), "only the primary is followed");

        press(&mut app, KeyCode::Char('f'));
        type_in(&mut app, "bear");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.status.as_deref(), Some("name-a is not connected"));

        press(&mut app, KeyCode::Char('g'));
        press(&mut app, KeyCode::Enter);
        settle(&mut app, &mut rx, "the library", |app| app.stack.len() == 2).await;
        assert_eq!(app.server_name(), Some("name-b"));

        app.handle(joined(0, "a", DEAD));
        assert!(app.events.is_some());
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
