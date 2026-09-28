//! Building the home screen out of the three things the server is asked for.
//!
//! Home is not one request but three - what is part-watched, what the server puts on its
//! own shelves, and the libraries themselves - and they land in whatever order they
//! arrive. So the rows are held apart as they come in and the screen is rebuilt from all
//! of them each time, rather than appended to.

use super::*;

/// What the server calls the Continue Watching shelf, which is the one shelf whose
/// contents do not come with it.
/// How many items to ask for on each of home's shelves. The server decides what the
/// shelves are; this only says how much of each one is worth putting on screen.
const SHELF_LIMIT: i64 = 12;
const CONTINUE_WATCHING: &str = "home.continue";

/// Home's rows, kept apart so that whichever fetch lands first can be shown without
/// the others, and so a later arrival does not discard what is already on screen.
#[derive(Default)]
pub(super) struct HomeRows {
    /// Continue Watching arrives on a call of its own. The server names the shelf in its
    /// promoted list but sends it empty, and there is nothing behind its key either, so
    /// the contents come from `/hubs/continueWatching` instead.
    pub(super) continue_watching: Vec<Row>,
    /// The server's shelves, in the server's order.
    pub(super) shelves: Vec<Shelf>,
    pub(super) libraries: Vec<Row>,
}

/// One shelf of home, as the server ordered it.
pub(super) enum Shelf {
    /// Where Continue Watching goes. Held as a gap rather than as rows so the shelf keeps
    /// the server's place in the order while its contents are still on their way.
    ContinueWatching,
    Rows(Vec<Row>),
}

impl App {
    /// Turn the server's promoted list into home's shelves, keeping the order it gave.
    ///
    /// A shelf the viewer has hidden is dropped, and so is one that arrived with nothing
    /// on it, which would otherwise be a heading with a gap underneath. Continue Watching
    /// survives being empty because empty is how the server always sends it.
    pub(super) fn shelves_of(&self, container: Container) -> Vec<Shelf> {
        container
            .hubs
            .into_iter()
            .filter(|hub| !self.hidden_shelves.iter().any(|name| hub.is_called(name)))
            .filter_map(|hub| {
                if hub.is_called(CONTINUE_WATCHING) {
                    return Some(Shelf::ContinueWatching);
                }
                let title = hub.title.clone()?;
                // `key` is the query the shelf's items were taken from, so a heading opens
                // the whole of what it is a window onto without us knowing how.
                let rows = group(&title, hub.key.clone().map(Listing::new), hub.items);
                (!rows.is_empty()).then_some(Shelf::Rows(rows))
            })
            .collect()
    }

    /// Compose whichever parts of home have arrived. Home is the bottom of the
    /// stack and this also runs as a refresh, so replace only that: rebuilding the whole
    /// stack would throw the viewer out of the season they were browsing.
    pub(super) fn rebuild_home(&mut self) {
        // First, and always, whether or not anything is playing. A row that came and went
        // with the server's sessions would shift the whole of home downwards the moment
        // anybody anywhere pressed play; a fixed one never moves, which is also what makes
        // it safe to rebuild the list behind it as often as the server reports it.
        let mut rows: Vec<Row> = vec![Row::Header {
            title: "Now Playing".into(),
            key: Some(self.server.sessions_listing()),
        }];
        if self.home.shelves.is_empty() {
            // No shelf list yet, or a server that would not give one. Whatever else has
            // arrived is still worth showing rather than leaving home blank.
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
        // The server's own Recent Playlists shelf is a window onto six of them, and can be
        // hidden or missing entirely. This is the way in that does not depend on it.
        rows.push(Row::Header {
            title: "Playlists".into(),
            key: Some(self.server.playlists_listing()),
        });

        let mut home = Screen::new("plexmpv".into(), Source::Home, rows, 0);
        if let Some(position) = self.stack.first().and_then(|old| old.state.selected()) {
            home.select_near(position);
        }
        match self.stack.first_mut() {
            Some(bottom) => *bottom = home,
            None => self.stack.push(home),
        }
    }

    pub fn load_home(&mut self) {
        self.spawn(|server| async move {
            Ok(Load::ContinueWatching(server.continue_watching().await?))
        });
        self.spawn(|server| async move { Ok(Load::Promoted(server.promoted(SHELF_LIMIT).await?)) });
        self.spawn(|server| async move { Ok(Load::Libraries(server.sections().await?)) });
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
        let promoted = Load::Promoted(container(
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

    /// What belongs on home is the server's to say, with one exception: a shelf the viewer
    /// has asked not to see stays off it however the server feels.
    #[tokio::test]
    async fn a_shelf_the_viewer_hid_is_left_off_home() {
        let (mut app, _rx) = test_app();
        // Named by its context rather than its identifier, which is the form that has no
        // library number in it.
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

    /// Each shelf arrives with the query its items were taken from, so a heading opens the
    /// whole of it by following the server's own link rather than a path we assembled.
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
                Row::Header { title, key } if title == "Recently Added" => Some(key.clone()),
                _ => None,
            })
            .expect("the shelf has a heading");

        assert_eq!(
            key.as_ref().map(Listing::as_str),
            Some("/library/sections/1/all?sort=addedAt:desc")
        );
    }

    /// Continue Watching is the one shelf the server names without filling, so it has to
    /// keep its place in the order while its contents are still on their way.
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

    /// The way in to what is playing is the first thing on home and is always there,
    /// whether or not anything is playing. A row that came and went with the server's
    /// sessions would shift the whole of home downwards the moment anybody pressed play.
    #[tokio::test]
    async fn the_way_in_to_what_is_playing_is_always_the_first_row_on_home() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        assert_eq!(labels(&app)[0], "# Now Playing");

        // And on a home screen with nothing else on it at all, in the same place.
        let (mut bare, _rx) = test_app();
        bare.handle(Msg::Loaded(Box::new(Load::Promoted(container(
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

        app.handle(Msg::Loaded(Box::new(Load::Promoted(container(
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
