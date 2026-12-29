use super::*;

const SHELF_LIMIT: i64 = 12;
const CONTINUE_WATCHING: &str = "home.continue";

/// What one server has said so far about its part of home.
#[derive(Default)]
pub(super) struct HomeRows {
    // The server names this shelf in its promoted list but sends it empty, with nothing
    // behind its key either, so its rows are fetched separately.
    pub(super) continue_watching: Vec<Item>,
    /// The hidden ones too, or a hidden Continue Watching would seem not to be named.
    shelves: Vec<Shelf>,
    pub(super) libraries: Vec<Section>,
    /// The parts that were answered, and whether each has ever arrived.
    answered: std::collections::HashMap<HomePart, bool>,
}

impl HomeRows {
    pub(super) fn keep_shelves(&mut self, server: ServerId, mut shelves: Vec<Shelf>) {
        shelves.retain(|shelf| {
            shelf.is_called(CONTINUE_WATCHING) || (shelf.title.is_some() && !shelf.items.is_empty())
        });
        for shelf in &mut shelves {
            shelf.items = owned_by(server, std::mem::take(&mut shelf.items)).collect();
        }
        self.shelves = shelves;
    }

    /// A server that gave nothing at all has put no rows on the screen to keep to, so it
    /// starts over.
    pub(super) fn missed(&mut self, part: HomePart) {
        self.answered.entry(part).or_insert(false);
        if self.whole() && !self.answered.values().any(|arrived| *arrived) {
            self.answered.clear();
        }
    }

    fn continue_shelf(&self) -> Option<&Shelf> {
        (self.shelves.iter()).find(|shelf| shelf.is_called(CONTINUE_WATCHING))
    }

    fn whole(&self) -> bool {
        self.answered.len() == 3
    }

    pub(super) fn items_mut(&mut self) -> impl Iterator<Item = &mut Item> {
        let shelved = self.shelves.iter_mut().flat_map(|shelf| &mut shelf.items);
        self.continue_watching.iter_mut().chain(shelved)
    }
}

impl App {
    fn hides(&self, shelf: &Shelf) -> bool {
        self.hidden_shelves.iter().any(|name| shelf.is_called(name))
    }

    fn continues(&self, home: &HomeRows) -> bool {
        if let Some(shelf) = home.continue_shelf() {
            return !self.hides(shelf);
        }
        let unnamed = Shelf {
            names: [CONTINUE_WATCHING, "hub.home.continue", "continue"]
                .map(String::from)
                .into(),
            ..Shelf::default()
        };
        !self.hides(&unnamed) && home.shelves.iter().all(|shelf| self.hides(shelf))
    }

    pub(super) fn rebuild_home(&mut self, from: ServerId, arrived: HomePart) {
        // While the first parts are still coming the cursor keeps its place on the screen,
        // which is the top; after that it keeps to its row. Any one server is enough,
        // because another may never answer.
        let whole = self.servers.iter().any(|known| known.home.whole());
        self.servers[from.0].home.answered.insert(arrived, true);

        let known = || (self.servers.iter().enumerate()).map(|(id, known)| (ServerId(id), known));
        let connected =
            || known().filter_map(|(id, known)| Some((id, known, known.server.as_ref()?)));
        let named = |id| self.name_among_several(id).map(String::from);
        let several = self.servers.len() > 1;
        let several_owned = self.servers.iter().filter(|known| known.owned).count() > 1;

        let mut rows: Vec<Row> = connected()
            .filter(|(_, known, _)| known.owned)
            .map(|(id, _, server)| Row::Header {
                title: "Now Playing".into(),
                name: named(id).filter(|_| several_owned),
                key: Some((id, server.sessions_listing())),
            })
            .collect();

        let mut watching: Vec<&Item> = known()
            .filter(|(_, known)| self.continues(&known.home))
            .flat_map(|(_, known)| &known.home.continue_watching)
            .collect();
        if several {
            watching.sort_by_key(|item| std::cmp::Reverse(item.last_played_at));
        }
        let watching = watching.into_iter().cloned().map(Row::Item).collect();
        let mut watching = under("Continue Watching", None, None, watching);
        if several || known().all(|(_, known)| known.home.continue_shelf().is_none()) {
            rows.append(&mut watching);
        }
        let mut libraries = Vec::new();
        for (id, known) in known() {
            for shelf in known.home.shelves.iter().filter(|shelf| !self.hides(shelf)) {
                if shelf.is_called(CONTINUE_WATCHING) {
                    // Nothing is left here if it already went to the top.
                    rows.append(&mut watching);
                } else if let Some(title) = &shelf.title {
                    let key = shelf.key.clone().map(|key| (id, key));
                    let items = shelf.items.iter().cloned().map(Row::Item).collect();
                    rows.extend(under(title, named(id), key, items));
                }
            }
            libraries.extend(known.home.libraries.iter().map(|section| Row::Section {
                server: id,
                key: section.id.clone(),
                title: with_name(&section.title, self.name_among_several(id)),
                kind: section.kind.clone(),
            }));
        }
        rows.extend(under("Libraries", None, None, libraries));
        rows.extend(connected().map(|(id, _, server)| Row::Header {
            title: "Playlists".into(),
            name: named(id),
            key: Some((id, server.playlists_listing())),
        }));

        let mut home = Screen::new(
            ServerId::default(),
            "shelfmpv".into(),
            Source::Home,
            rows,
            0,
        );
        if let Some(old) = self.stack.first() {
            home.succeed(old);
            if let (false, Some(position)) = (whole, old.state.selected()) {
                home.select_near(position);
            }
        }
        match self.stack.first_mut() {
            Some(bottom) => *bottom = home,
            None => self.stack.push(home),
        }
    }

    pub fn load_home(&mut self) {
        // With several, a part that arrives leaves the status alone, so asking again clears it.
        if self.servers.len() > 1 {
            self.status = None;
        }
        let missing = |part| move |e: anyhow::Error| Load::Missing(part, format!("{e:#}"));
        for id in (0..self.servers.len()).map(ServerId) {
            self.spawn(id, move |server| async move {
                let answer = server.continue_watching().await;
                Ok(answer.map_or_else(missing(HomePart::ContinueWatching), Load::ContinueWatching))
            });
            self.spawn(id, move |server| async move {
                let answer = server.promoted(SHELF_LIMIT).await;
                Ok(answer.map_or_else(missing(HomePart::Shelves), Load::Promoted))
            });
            self.spawn(id, move |server| async move {
                let answer = server.sections().await;
                Ok(answer.map_or_else(missing(HomePart::Libraries), Load::Libraries))
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::fixtures::*;
    use super::*;
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn home_leads_with_continue_watching_and_skips_empty_groups() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        assert_eq!(
            labels(&app),
            [
                "# Now Playing",
                "# Continue Watching",
                "Half Watched (2001)",
                "# Libraries",
                "[Movies]",
                "[TV Shows]",
                "# Playlists",
            ]
        );
    }

    #[tokio::test]
    async fn each_home_row_paints_without_waiting_for_the_others() {
        let (mut app, _rx) = test_app();
        let [continue_watching, _, _] = home_loads();

        app.handle(Msg::Loaded(Box::new(continue_watching)));

        assert_eq!(
            labels(&app),
            vec![
                "# Now Playing".to_string(),
                "# Continue Watching".to_string(),
                "Half Watched (2001)".to_string(),
                "# Playlists".to_string(),
            ],
            "the fast row is on screen before the slow one has landed"
        );
    }

    #[tokio::test]
    async fn home_rows_hold_their_order_whichever_arrives_first() {
        let (mut app, _rx) = test_app();
        let promoted = Load::Promoted(shelves(
            r#"{"MediaContainer":{"Hub":[
                {"title":"Continue Watching","hubIdentifier":"home.continue",
                 "context":"hub.home.continue","size":0},
                {"title":"Recently Added","hubIdentifier":"movie.recentlyadded.1",
                 "context":"hub.movie.recentlyadded",
                 "key":"/library/sections/1/all?sort=addedAt:desc",
                 "Metadata":[{"type":"movie","title":"Solaris","year":1972,"ratingKey":"9"}]}
            ]}}"#,
        ));
        let [continue_watching, _, libraries] = home_loads();

        app.handle(Msg::Loaded(Box::new(libraries)));
        app.handle(Msg::Loaded(Box::new(promoted)));
        app.handle(Msg::Loaded(Box::new(continue_watching)));

        assert_eq!(
            labels(&app),
            vec![
                "# Now Playing".to_string(),
                "# Continue Watching".to_string(),
                "Half Watched (2001)".to_string(),
                "# Recently Added".to_string(),
                "Solaris (1972)".to_string(),
                "# Libraries".to_string(),
                "[Movies]".to_string(),
                "[TV Shows]".to_string(),
                "# Playlists".to_string(),
            ],
            "arrival order must not decide the layout"
        );
    }

    #[tokio::test]
    async fn a_late_home_row_does_not_discard_the_ones_already_shown() {
        let (mut app, _rx) = test_app();
        let [continue_watching, _, libraries] = home_loads();
        app.handle(Msg::Loaded(Box::new(continue_watching)));

        app.handle(Msg::Loaded(Box::new(libraries)));

        let shown = labels(&app);
        assert!(
            shown.contains(&"Half Watched (2001)".to_string()),
            "continue watching survived: {shown:?}"
        );
        assert!(shown.contains(&"[Movies]".to_string()), "libraries arrived");
    }

    #[tokio::test]
    async fn a_shelf_the_viewer_hid_is_left_off_home() {
        let (mut app, _rx) = test_app();
        app.hidden_shelves = vec!["home.ondeck".into()];
        app.handle(Msg::Loaded(Box::new(promoted_load())));

        let labels = labels(&app);
        assert!(
            !labels.contains(&"# On Deck".to_string()),
            "the hidden shelf is gone: {labels:?}"
        );
        assert!(
            labels.contains(&"# Recently Added".to_string()),
            "and only that one: {labels:?}"
        );
    }

    #[tokio::test]
    async fn a_shelf_heading_carries_the_query_the_server_took_its_items_from() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(promoted_load())));

        let key = app
            .screen()
            .expect("home")
            .rows
            .iter()
            .find_map(|row| match row {
                Row::Header { title, .. } if title == "Recently Added" => row.shelf(),
                _ => None,
            })
            .expect("the shelf has a heading");

        assert_eq!(key.as_str(), "/library/sections/1/all?sort=addedAt:desc");
    }

    #[tokio::test]
    async fn continue_watching_lands_in_the_slot_the_server_left_for_it() {
        let (mut app, _rx) = test_app();
        let [continue_watching, _, _] = home_loads();

        app.handle(Msg::Loaded(Box::new(promoted_load())));
        assert!(
            !labels(&app).contains(&"# Continue Watching".to_string()),
            "nothing to show for it yet"
        );

        app.handle(Msg::Loaded(Box::new(continue_watching)));

        assert_eq!(
            labels(&app),
            vec![
                "# Now Playing".to_string(),
                "# Continue Watching".to_string(),
                "Half Watched (2001)".to_string(),
                "# On Deck".to_string(),
                "Stalker (1979)".to_string(),
                "# Recently Added".to_string(),
                "Solaris (1972)".to_string(),
                "# Playlists".to_string(),
            ],
            "filled into the server's slot, not stuck on the front"
        );
    }

    #[tokio::test]
    async fn the_way_in_to_what_is_playing_is_always_the_first_row_on_home() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        assert_eq!(labels(&app)[0], "# Now Playing");

        let (mut bare, _rx) = test_app();
        bare.handle(Msg::Loaded(Box::new(Load::Promoted(shelves(
            r#"{"MediaContainer":{}}"#,
        )))));
        assert_eq!(
            labels(&bare),
            ["# Now Playing", "# Playlists"],
            "the row does not depend on anything else having arrived"
        );
    }

    #[tokio::test]
    async fn an_empty_home_row_leaves_no_heading_behind() {
        let (mut app, _rx) = test_app();

        app.handle(Msg::Loaded(Box::new(Load::Promoted(shelves(
            r#"{"MediaContainer":{"Hub":[
                {"title":"Recently Added","hubIdentifier":"movie.recentlyadded.1",
                 "key":"/library/sections/1/all?sort=addedAt:desc","size":0}
            ]}}"#,
        )))));

        assert_eq!(
            labels(&app),
            ["# Now Playing", "# Playlists"],
            "the empty shelf left no heading, and both ways in are always there"
        );
    }

    #[tokio::test]
    async fn only_a_shelf_the_server_has_more_of_is_somewhere_you_can_go() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));

        let shelves: Vec<Option<&str>> = app
            .screen()
            .unwrap()
            .rows
            .iter()
            .filter(|row| matches!(row, Row::Header { .. }))
            .map(|row| row.shelf().map(Listing::as_str))
            .collect();

        assert_eq!(
            shelves,
            [Some("/library/sections/1/all?sort=addedAt:desc"), None],
            "the shelf with more behind it opens; `All Movies` is already the whole list"
        );
    }

    const PROMOTED: &str = r#"{"MediaContainer":{"Hub":[
        {"title":"Recently Added","hubIdentifier":"movie.recentlyadded.1",
         "context":"hub.movie.recentlyadded","key":"/library/sections/1/all",
         "Metadata":[{"type":"movie","title":"Solaris","ratingKey":"9"}]},
        {"title":"Continue Watching","hubIdentifier":"home.continue",
         "context":"hub.home.continue","size":0},
        {"title":"On Deck","hubIdentifier":"home.ondeck","context":"hub.home.ondeck",
         "Metadata":[{"type":"movie","title":"Stalker","ratingKey":"7"}]}
    ]}}"#;
    const LIBRARIES: &str = r#"{"MediaContainer":{"Directory":[
        {"key":"1","title":"Movies","type":"movie"}]}}"#;
    const WATCHING_FIRST: &str = r#"{"MediaContainer":{"Metadata":[
        {"type":"movie","title":"Undated","ratingKey":"55"},
        {"type":"movie","title":"Newest","ratingKey":"56","lastViewedAt":300},
        {"type":"movie","title":"Oldest","ratingKey":"57","lastViewedAt":100}]}}"#;
    const WATCHING_SECOND: &str = r#"{"MediaContainer":{"Metadata":[
        {"type":"movie","title":"Between","ratingKey":"55","lastViewedAt":200}]}}"#;
    const SECOND: ServerId = ServerId(1);

    type Running = (App, mpsc::Receiver<Msg>);

    /// The first server is owned, the second one shared.
    fn beside((mut app, rx): Running, (other, _): Running) -> Running {
        app.servers.extend(other.servers);
        app.servers[0].name = Some("poemu".into());
        app.servers[1].name = Some("uwu".into());
        app.servers[1].owned = false;
        (app, rx)
    }

    fn from(server: ServerId, load: Load) -> Msg {
        Msg::From(0, server, Box::new(Msg::Loaded(Box::new(load))))
    }

    fn all_parts() -> Vec<Msg> {
        let first = ServerId::default();
        vec![
            from(first, Load::ContinueWatching(page(WATCHING_FIRST))),
            from(first, Load::Promoted(shelves(PROMOTED))),
            from(first, Load::Libraries(sections(LIBRARIES))),
            from(SECOND, Load::ContinueWatching(page(WATCHING_SECOND))),
            from(SECOND, Load::Promoted(shelves(PROMOTED))),
            from(SECOND, Load::Libraries(sections(LIBRARIES))),
        ]
    }

    async fn serving(watching: &str) -> MockServer {
        let mock = MockServer::start().await;
        for (at, body) in [
            ("/hubs/continueWatching", watching),
            ("/hubs/promoted", PROMOTED),
            ("/library/sections/all", LIBRARIES),
        ] {
            Mock::given(path(at))
                .respond_with(ResponseTemplate::new(200).set_body_string(body))
                .mount(&mock)
                .await;
        }
        mock
    }

    async fn loaded(app: &mut App, rx: &mut mpsc::Receiver<Msg>) {
        app.load_home();
        settle(app, rx, "home", |app| app.pending == 0).await;
    }

    fn select(app: &mut App, label: &str) {
        let at = labels(app).iter().position(|shown| shown == label);
        app.stack[0].select_near(at.expect("on home"));
    }

    fn selected(app: &App) -> String {
        labels(app)[app.stack[0].state.selected().expect("a cursor")].clone()
    }

    #[tokio::test]
    async fn home_from_several_servers_is_laid_out_the_same_whatever_arrives_first() {
        let expected = [
            "# Now Playing",
            "# Continue Watching",
            "Newest",
            "Between",
            "Oldest",
            "Undated",
            "# Recently Added · poemu",
            "Solaris",
            "# On Deck · poemu",
            "Stalker",
            "# Recently Added · uwu",
            "Solaris",
            "# On Deck · uwu",
            "Stalker",
            "# Libraries",
            "[Movies · poemu]",
            "[Movies · uwu]",
            "# Playlists · poemu",
            "# Playlists · uwu",
        ];
        for turned in 0..6 {
            let (mut app, _rx) = beside(test_app(), test_app());
            let mut parts = all_parts();
            parts.rotate_left(turned);
            for part in parts.into_iter().rev() {
                app.handle(part);
            }
            assert_eq!(labels(&app), expected, "turned by {turned}");
        }
    }

    #[tokio::test]
    async fn every_owned_server_that_is_connected_says_what_is_playing() {
        let (mut app, _rx) = beside(test_app(), test_app());
        app.servers[1].owned = true;
        app.handle(all_parts().remove(0));
        let shown = labels(&app);
        assert_eq!(shown[..2], ["# Now Playing · poemu", "# Now Playing · uwu"]);

        app.servers[0].server = None;
        app.load_home();
        assert_eq!(app.pending, 3, "only the connected one is asked");
        app.handle(all_parts().remove(5));
        let shown = labels(&app);
        assert_eq!(shown[0], "# Now Playing · uwu");
        assert!(!shown.contains(&"# Playlists · poemu".to_string()));
    }

    #[tokio::test]
    async fn continue_watching_shows_where_it_is_named_or_nothing_else_is_visible() {
        let film = r#""Metadata":[{"type":"movie","title":"Stalker","ratingKey":"7"}]"#;
        let named = r#"{"title":"Continue Watching","hubIdentifier":"home.continue"}"#;
        let on_deck = r#"{"title":"On Deck","hubIdentifier":"home.ondeck"}"#;
        let full_on_deck = format!(r#"{{"title":"On Deck","hubIdentifier":"home.ondeck",{film}}}"#);
        let visible = format!(r#"{{"title":"New","hubIdentifier":"new",{film}}}"#);
        for (promoted, expected) in [
            ("", true),
            (named, true),
            (on_deck, true),
            (&full_on_deck, true),
            (&visible, false),
        ] {
            for hidden in [false, true] {
                let (one, _rx) = test_app();
                let (several, _rx) = beside(test_app(), test_app());
                for mut app in [one, several] {
                    app.hidden_shelves = crate::settings::Options::default().settle().hide_shelves;
                    if hidden {
                        app.hidden_shelves.push(CONTINUE_WATCHING.into());
                    }
                    let count = app.servers.len();
                    let mut parts = all_parts();
                    parts.truncate(count * 3);
                    let hubs = format!(r#"{{"MediaContainer":{{"Hub":[{promoted}]}}}}"#);
                    parts[1] = from(ServerId::default(), Load::Promoted(shelves(&hubs)));
                    for part in parts {
                        app.handle(part);
                        assert!(!hidden || labels(&app)[1] != "# Continue Watching");
                    }
                    let shown = labels(&app);
                    let watching = shown.iter().position(|label| label == "Oldest");
                    let expected = (expected && !hidden).then_some(4);
                    assert_eq!(watching, expected, "{count} with {promoted}: {shown:?}");
                }
            }
        }
    }

    #[tokio::test]
    async fn a_failing_server_is_named_and_the_rest_of_home_stays() {
        let (first, second) = (
            serving(WATCHING_FIRST).await,
            serving(WATCHING_SECOND).await,
        );
        let (mut app, mut rx) = beside(app_against(&first), app_against(&second));
        loaded(&mut app, &mut rx).await;
        assert_eq!(app.status, None);
        let whole = labels(&app);

        second.reset().await;
        press(&mut app, KeyCode::Char('r'));
        let mut answers = Vec::new();
        while answers.len() < 6 {
            answers.extend(rx.recv().await.filter(|msg| matches!(msg, Msg::From(..))));
        }
        answers.sort_by_key(|msg| !matches!(msg, Msg::From(_, SECOND, _)));
        for answer in answers {
            app.handle(answer);
        }

        let status = app.status.clone().expect("a failure");
        assert!(status.starts_with("uwu: "), "{status}");
        assert_eq!(labels(&app), whole, "the rows it gave before are kept");

        press(&mut app, KeyCode::Char('r'));
        assert_eq!(app.status, None, "asked again");
    }

    #[tokio::test]
    async fn the_cursor_keeps_its_row_when_another_servers_rows_arrive() {
        for row in ["Oldest", "[Movies · poemu]", "# Playlists · poemu"] {
            let (mut app, _rx) = beside(test_app(), test_app());
            let mut parts = all_parts();
            let second = parts.split_off(3);
            for part in parts {
                app.handle(part);
            }
            select(&mut app, row);
            for part in second {
                app.handle(part);
                assert_eq!(selected(&app), row);
            }
        }
    }

    fn missing(server: ServerId, part: HomePart) -> Msg {
        from(server, Load::Missing(part, "gone".into()))
    }

    #[tokio::test]
    async fn the_cursor_keeps_its_row_after_a_part_of_home_failed() {
        let first = ServerId::default();
        for failed_at in 0..3 {
            let (mut app, _rx) = beside(test_app(), test_app());
            let mut parts = all_parts();
            let second = parts.split_off(3);
            parts.remove(1);
            parts.insert(failed_at, missing(first, HomePart::Shelves));
            for part in parts {
                app.handle(part);
            }
            select(&mut app, "Oldest");
            for part in second {
                app.handle(part);
                assert_eq!(selected(&app), "Oldest", "failed at {failed_at}");
            }
        }

        let (mut app, _rx) = test_app();
        app.handle(all_parts().remove(0));
        app.handle(all_parts().remove(2));
        app.handle(missing(first, HomePart::Shelves));
        select(&mut app, "Oldest");
        let fewer = page(
            r#"{"MediaContainer":{"Metadata":[
                {"type":"movie","title":"Oldest","ratingKey":"57"},
                {"type":"movie","title":"Undated","ratingKey":"55"},
                {"type":"movie","title":"Newest","ratingKey":"56"}]}}"#,
        );
        app.handle(from(first, Load::ContinueWatching(fewer)));
        assert_eq!(selected(&app), "Oldest", "with one server");
    }

    #[tokio::test]
    async fn a_server_that_gave_nothing_does_not_hold_the_cursor_off_the_top() {
        let (mut app, _rx) = beside(test_app(), test_app());
        for part in [
            HomePart::ContinueWatching,
            HomePart::Shelves,
            HomePart::Libraries,
        ] {
            app.handle(missing(ServerId::default(), part));
        }
        for part in all_parts().into_iter().skip(3).rev() {
            app.handle(part);
        }
        assert_eq!(selected(&app), "Between");
    }

    #[tokio::test]
    async fn names_appear_when_a_server_joins_and_the_cursor_stays() {
        for (row, renamed) in [
            ("# Recently Added", "# Recently Added · poemu"),
            ("# On Deck", "# On Deck · poemu"),
            ("[Movies]", "[Movies · poemu]"),
            ("# Playlists", "# Playlists · poemu"),
        ] {
            let (mut app, rx) = test_app();
            let mut parts = all_parts();
            let mut second = parts.split_off(3);
            // Enough rows above that no cursor stays right by keeping its place.
            second[0] = from(SECOND, Load::ContinueWatching(page(WATCHING_FIRST)));
            for part in parts {
                app.handle(part);
            }
            select(&mut app, row);
            // The cursor glides past the heading of On Deck to the film under it.
            let below = usize::from(selected(&app) == "Stalker");

            let (mut app, _rx) = beside((app, rx), test_app());
            for part in second {
                app.handle(part);
                let at = app.stack[0].state.selected().expect("a cursor");
                assert_eq!(labels(&app)[at - below], renamed);
            }
            assert!(labels(&app).contains(&"[Movies · uwu]".to_string()));
        }
    }

    #[tokio::test]
    async fn the_cursor_keeps_its_row_though_the_first_server_has_not_answered() {
        let (mut app, _rx) = beside(test_app(), test_app());
        let mut parts = all_parts();
        for part in parts.split_off(3) {
            app.handle(part);
        }
        select(&mut app, "# Recently Added · uwu");
        for part in parts {
            app.handle(part);
            assert_eq!(selected(&app), "# Recently Added · uwu");
        }
    }

    #[tokio::test]
    async fn a_mark_outlives_the_arrival_of_another_servers_rows() {
        let (mut app, _rx) = beside(test_app(), test_app());
        let mut parts = all_parts();
        let late = parts.remove(0);
        for part in parts {
            app.handle(part);
        }
        select(&mut app, "Between");
        press(&mut app, KeyCode::Char('w'));
        app.handle(late);
        let Some(Row::Item(item)) = app.stack[0].selected() else {
            panic!("a film");
        };
        assert_eq!((item.server, item.is_watched()), (SECOND, true));
    }

    #[tokio::test]
    async fn rows_of_the_second_server_open_on_the_second_server() {
        let (first, second) = (
            serving(WATCHING_FIRST).await,
            serving(WATCHING_SECOND).await,
        );
        for at in [
            "/hubs/sections/1",
            "/library/sections/1/all",
            "/playlists/all",
        ] {
            Mock::given(path(at))
                .respond_with(ResponseTemplate::new(200).set_body_string(WATCHING_SECOND))
                .mount(&second)
                .await;
        }
        let (mut app, mut rx) = beside(app_against(&first), app_against(&second));
        loaded(&mut app, &mut rx).await;
        assert_eq!(app.server_name(), Some("all servers"));

        for row in ["[Movies · uwu]", "# Playlists · uwu"] {
            select(&mut app, row);
            press(&mut app, KeyCode::Enter);
            settle(&mut app, &mut rx, row, |app| app.stack.len() == 2).await;
            assert_eq!(app.screen().expect("opened").server, SECOND);
            assert_eq!(app.server_name(), Some("uwu"));
            press(&mut app, KeyCode::Esc);
        }
    }
}
