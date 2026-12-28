use super::*;

const SHELF_LIMIT: i64 = 12;
const CONTINUE_WATCHING: &str = "home.continue";

#[derive(Default)]
pub(super) struct HomeRows {
    // The server names this shelf in its promoted list but sends it empty, with nothing
    // behind its key either, so its rows are fetched separately.
    pub(super) continue_watching: Vec<Row>,
    pub(super) shelves: Vec<Shelf>,
    pub(super) libraries: Vec<Row>,
    pub(super) arrived: std::collections::HashSet<Part>,
}

#[derive(PartialEq, Eq, Hash)]
pub(super) enum Part {
    ContinueWatching,
    Shelves,
    Libraries,
}

pub(super) enum Shelf {
    ContinueWatching,
    Rows(Vec<Row>),
}

impl App {
    pub(super) fn shelves_of(
        &self,
        server: ServerId,
        shelves: Vec<crate::media::Shelf>,
    ) -> Vec<Shelf> {
        shelves
            .into_iter()
            .filter(|shelf| !self.hidden_shelves.iter().any(|name| shelf.is_called(name)))
            .filter_map(|shelf| {
                if shelf.is_called(CONTINUE_WATCHING) {
                    return Some(Shelf::ContinueWatching);
                }
                let title = shelf.title?;
                let rows = group(server, &title, shelf.key, shelf.items);
                (!rows.is_empty()).then_some(Shelf::Rows(rows))
            })
            .collect()
    }

    pub(super) fn rebuild_home(&mut self, arrived: Part) {
        // While the first parts are still coming the cursor keeps its place on the screen,
        // which is the top; after that it keeps to its row.
        let first = ServerId::default();
        let whole = self.home.arrived.len() == 3;
        self.home.arrived.insert(arrived);
        let mut rows: Vec<Row> = vec![Row::Header {
            title: "Now Playing".into(),
            key: self
                .server(first)
                .map(|server| (first, server.sessions_listing())),
        }];
        if self.home.shelves.is_empty() {
            rows.extend(self.home.continue_watching.iter().cloned());
        } else {
            for shelf in &self.home.shelves {
                match shelf {
                    Shelf::ContinueWatching => {
                        rows.extend(self.home.continue_watching.iter().cloned());
                    }
                    Shelf::Rows(shelf) => rows.extend(shelf.iter().cloned()),
                }
            }
        }
        rows.extend(self.home.libraries.iter().cloned());
        rows.push(Row::Header {
            title: "Playlists".into(),
            key: self
                .server(first)
                .map(|server| (first, server.playlists_listing())),
        });

        let mut home = Screen::new(first, "shelfmpv".into(), Source::Home, rows, 0);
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
        let first = ServerId::default();
        self.spawn(first, |server| async move {
            Ok(Load::ContinueWatching(server.continue_watching().await?))
        });
        self.spawn(first, |server| async move {
            Ok(Load::Promoted(server.promoted(SHELF_LIMIT).await?))
        });
        self.spawn(first, |server| async move {
            Ok(Load::Libraries(server.sections().await?))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::fixtures::*;
    use super::*;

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
}
