use super::*;
use crate::state::{Pin, PinPlace};

/// The key of the heading, which no server has.
pub(super) const MORE_LIBRARIES: &str = "more libraries";
const TITLE: &str = "More libraries";

impl App {
    /// A switch within one account keeps the pins as they are here: the last changes may not be
    /// in the state file, or be newer than what was read from it.
    pub fn use_account(&mut self, mut account: PlexAccount) {
        if self.switches > 0 && account.token == self.account.token {
            account.pins = std::mem::take(&mut self.account.pins);
        } else {
            self.unsaved_pins.clear();
        }
        self.account = account;
    }

    fn place_of(&self, server: ServerId, library: &str) -> Option<usize> {
        let server = &self.servers[server.0].id;
        self.account.pins.place(server, library)
    }

    pub(super) fn is_pinned(&self, server: ServerId, library: &str) -> bool {
        self.place_of(server, library).is_some()
    }

    /// Not every listing says which library a title is from.
    pub(super) fn is_on_home(&self, item: &Item) -> bool {
        (item.library.as_ref()).is_none_or(|library| self.is_pinned(item.server, library))
    }

    fn libraries(&self) -> impl Iterator<Item = (ServerId, &Section)> {
        let servers = self.servers.iter().enumerate();
        servers.flat_map(|(id, known)| {
            (known.home.libraries.iter()).map(move |library| (ServerId(id), library))
        })
    }

    /// In the order of the pins.
    pub(super) fn pinned(&self) -> Vec<(ServerId, &Section)> {
        let mut pinned: Vec<_> = (self.libraries())
            .filter(|(id, library)| self.is_pinned(*id, &library.id))
            .collect();
        pinned.sort_by_key(|(id, library)| self.place_of(*id, &library.id));
        pinned
    }

    pub(super) fn pinned_on(&self, server: ServerId) -> impl Iterator<Item = &Section> {
        let pinned = self.pinned().into_iter();
        pinned.filter_map(move |(id, library)| (id == server).then_some(library))
    }

    fn unpinned(&self) -> Vec<(ServerId, &Section)> {
        (self.libraries())
            .filter(|(id, library)| !self.is_pinned(*id, &library.id))
            .collect()
    }

    pub(super) fn library_rows(&self, libraries: Vec<(ServerId, &Section)>) -> Vec<Row> {
        let row = |(server, library): (ServerId, &Section)| Row::Section {
            server,
            key: library.id.clone(),
            title: with_name(&library.title, self.name_among_several(server)),
            kind: library.kind.clone(),
        };
        libraries.into_iter().map(row).collect()
    }

    pub(super) fn more_libraries_heading(&self) -> Option<Row> {
        (!self.unpinned().is_empty()).then(|| Row::Header {
            title: TITLE.into(),
            name: None,
            key: Some((NOBODY, Listing::new(MORE_LIBRARIES))),
        })
    }

    fn more_libraries(&self) -> Screen {
        let rows = self.library_rows(self.unpinned());
        let total = rows.len() as i64;
        Screen::new(NOBODY, TITLE.into(), Source::MoreLibraries, rows, total)
    }

    pub(super) fn open_more_libraries(&mut self) {
        self.stack.push(self.more_libraries());
    }

    /// If it is open. It closes with its last library.
    pub(super) fn rebuild_more_libraries(&mut self) {
        let mut open = self.stack.iter();
        let Some(at) = open.position(|screen| screen.source == Source::MoreLibraries) else {
            return;
        };
        let mut screen = self.more_libraries();
        if screen.rows.is_empty() {
            self.stack.remove(at);
            return;
        }
        screen.succeed(&self.stack[at]);
        self.stack[at] = screen;
    }

    /// The library under the cursor, if what is on home is chosen here.
    fn library_to_change(&mut self) -> Option<(ServerId, String)> {
        let row = self.screen()?.selected().filter(|row| is_library(row));
        let Some(Row::Section { server, key, .. }) = row else {
            return None;
        };
        let library = (*server, key.clone());
        if self.backend() == Backend::Jellyfin {
            self.status = Some("what is on home is chosen on the Jellyfin server".into());
            return None;
        }
        Some(library)
    }

    fn pin(&self, server: ServerId, library: &str) -> Pin {
        Pin {
            server: self.servers[server.0].id.clone(),
            library: library.into(),
        }
    }

    fn change_pins(&mut self, pin: Pin, to: PinPlace) {
        let shown = self.pinned().into_iter();
        let shown = shown.map(|(server, library)| self.pin(server, &library.id));
        let change = PinChange {
            pin,
            to,
            shown: shown.collect(),
        };
        self.account.pins.apply(&change);
        self.unsaved_pins.push(change);
        self.status = None;
        self.rebuild_home(None);
    }

    /// Pins the library under the cursor in "More libraries", and unpins it on home.
    pub(super) fn toggle_pin(&mut self) {
        let pinned = match self.screen().map(|screen| &screen.source) {
            Some(Source::Home) => false,
            Some(Source::MoreLibraries) => true,
            _ => return,
        };
        let Some((server, library)) = self.library_to_change() else {
            return;
        };
        let (to, above) = match pinned {
            true => (PinPlace::Last, usize::MAX),
            false => {
                let home = &self.stack[0];
                let at = home.view[home.state.selected().unwrap_or(0)];
                let above = home.rows[..at].iter().filter(|row| is_library(row));
                (PinPlace::Off, above.count())
            }
        };
        self.change_pins(self.pin(server, &library), to);
        if self
            .screen()
            .is_some_and(|front| front.source == Source::Home)
        {
            self.select_library(above);
        }
        if pinned {
            self.load_library(server, library);
        }
    }

    /// Moves the library under the cursor on home past the one shown before or after it.
    pub(super) fn move_library(&mut self, by: isize) {
        if (self.screen()).is_none_or(|screen| screen.source != Source::Home) {
            return;
        }
        let Some((server, library)) = self.library_to_change() else {
            return;
        };
        let home = &mut self.stack[0];
        let next = (home.state.selected()).and_then(|at| at.checked_add_signed(by));
        let next = next.and_then(|at| home.visible().nth(at));
        let Some(Row::Section {
            server: of, key, ..
        }) = next.filter(|row| is_library(row))
        else {
            return;
        };
        let (of, key) = (*of, key.clone());
        // Or the cursor stays at the top while home is still coming in.
        home.touched = true;
        let other = self.pin(of, &key);
        let to = match by > 0 {
            true => PinPlace::After(other),
            false => PinPlace::Before(other),
        };
        self.change_pins(self.pin(server, &library), to);
    }

    /// The library on home with this many above it, or the next one that the filter leaves. A
    /// filter that leaves none is lifted.
    fn select_library(&mut self, above: usize) {
        let home = &mut self.stack[0];
        if !home.visible().any(is_library) {
            home.set_filter(None);
        }
        let mut libraries = (0..home.rows.len()).filter(|row| is_library(&home.rows[*row]));
        let wanted = libraries.nth(above).unwrap_or(usize::MAX);
        let mut visible = (0..home.view.len()).filter(|at| is_library(&home.rows[home.view[*at]]));
        let next = visible.clone().find(|at| home.view[*at] >= wanted);
        let is_more = |row: &Row| {
            row.shelf()
                .is_some_and(|key| key.as_str() == MORE_LIBRARIES)
        };
        let found = next.or_else(|| visible.next_back());
        if let Some(at) = found.or_else(|| home.visible().position(is_more)) {
            home.select_near(at);
        }
    }

    /// Not done by `handle`, so that a test of a key never writes a state file.
    pub(super) fn save_pins(&mut self) {
        let saved = State::edit_latest(|state| {
            state
                .plex
                .ensure_signed_in_with(self.account.token.as_deref())?;
            for change in &self.unsaved_pins {
                state.plex.pins.apply(change);
            }
            Ok(())
        });
        match saved {
            Ok(_) => self.unsaved_pins.clear(),
            Err(error) => {
                let said = format!("could not save the pinned libraries: {error:#}");
                tracing::warn!("{said}");
                self.status = Some(said);
            }
        }
    }
}

/// Not one of "All Movies" and the like.
fn is_library(row: &Row) -> bool {
    matches!(row, Row::Section { server, .. } if *server != NOBODY)
}

#[cfg(test)]
mod tests {
    use super::super::all::tests::{choosing_all, home_settles, joined, DEAD};
    use super::super::fixtures::*;
    use super::super::search::tests::{answer, asking, select};
    use super::*;
    use crate::state::Pins;
    use serde_json::{json, Value};
    use wiremock::matchers::{path, query_param_is_missing};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const FIRST: ServerId = ServerId(0);
    const SECOND: ServerId = ServerId(1);
    const LIBRARIES: [(&str, &str, &str); 3] = [
        ("1", "Films", "movie"),
        ("2", "TV", "show"),
        ("3", "Kids", "movie"),
    ];

    fn from(server: ServerId, load: Load) -> Msg {
        Msg::From(0, server, Box::new(Msg::Loaded(Box::new(load))))
    }

    fn film(title: &str, library: i64) -> Value {
        json!({ "type": "movie", "title": title, "ratingKey": title, "librarySectionID": library,
            "duration": 100 })
    }

    fn hub(name: &str, title: &str, films: &[Value]) -> Value {
        json!({ "title": title, "hubIdentifier": name, "key": format!("/{name}"),
            "context": format!("hub.{}", name.trim_end_matches(".3")), "Metadata": films })
    }

    fn hubs(hubs: &[Value]) -> Vec<Shelf> {
        shelves(&json!({ "MediaContainer": { "Hub": hubs } }).to_string())
    }

    fn listing(libraries: &[(&str, &str, &str)]) -> String {
        let libraries: Vec<_> = (libraries.iter())
            .map(|(key, title, kind)| json!({ "key": key, "title": title, "type": kind }))
            .collect();
        json!({ "MediaContainer": { "Directory": libraries } }).to_string()
    }

    fn libraries(server: ServerId, given: &[(&str, &str, &str)]) -> Msg {
        from(server, Load::Libraries(sections(&listing(given))))
    }

    fn watching(server: ServerId, films: &[Value]) -> Msg {
        let films = json!({ "MediaContainer": { "Metadata": films } }).to_string();
        from(server, Load::ContinueWatching(page(&films)))
    }

    /// Everything a server says, of which the last library gives its shelf itself or not.
    fn whole_home(server: ServerId, kids_answer: bool) -> Vec<Msg> {
        let kids = hub("movie.recentlyadded.3", "New Kids", &[film("Kids New", 3)]);
        let mut parts = vec![
            libraries(server, &LIBRARIES),
            watching(server, &[film("Half", 1), film("Kids Half", 3)]),
            from(
                server,
                Load::Promoted(hubs(&[
                    hub("home.continue", "Continue Watching", &[]),
                    hub(
                        "home.popular",
                        "Popular",
                        &[film("Kids Hit", 3), film("Hit", 1)],
                    ),
                    kids.clone(),
                    hub("home.ondeck", "On Deck", &[film("Kids Deck", 3)]),
                    hub("movie.recentlyadded.1", "New Films", &[film("New", 1)]),
                ])),
            ),
        ];
        if kids_answer {
            parts.push(from(server, Load::PromotedIn("3".into(), hubs(&[kids]))));
        }
        parts
    }

    /// Servers that nothing answers for.
    fn joined_to(ids: &[&str]) -> (App, mpsc::Receiver<Msg>) {
        let (mut app, rx) = match ids {
            [_] => test_app(),
            _ => choosing_all(ids),
        };
        for id in ids.iter().filter(|_| ids.len() > 1) {
            app.handle(joined(0, id, DEAD));
        }
        (app, rx)
    }

    fn pin(app: &mut App, label: &str) {
        select(app, label);
        press(app, KeyCode::Char('p'));
    }

    fn selected(app: &App) -> String {
        let screen = app.screen().expect("a screen");
        labels(app)[screen.state.selected().expect("a cursor")].clone()
    }

    fn library_labels(app: &App) -> Vec<String> {
        let shown = labels(app).into_iter();
        shown.filter(|label| label.starts_with('[')).collect()
    }

    #[tokio::test]
    async fn an_unpinned_library_takes_its_rows_and_titles_off_home_until_it_is_pinned_again() {
        for (servers, kids) in [(&["a"][..], "[Kids]"), (&["a", "b"], "[Kids · name-b]")] {
            for kids_answer in [false, true] {
                let (mut app, _rx) = joined_to(servers);
                for id in (0..servers.len()).map(ServerId) {
                    for part in whole_home(id, kids_answer && id.0 + 1 == servers.len()) {
                        app.handle(part);
                    }
                }
                let whole = labels(&app);
                assert!(!whole.contains(&"# More libraries".into()));
                // The other server has the same ones.
                if servers.len() > 1 {
                    pin(&mut app, "[Kids · name-a]");
                }
                app.pending = 0;
                pin(&mut app, kids);
                assert_eq!(app.pending, 0, "no server is asked");
                let left = labels(&app);
                assert!(!left.iter().any(|row| row.contains("Kids")), "{left:?}");
                assert!(!left.iter().any(|row| row.contains("On Deck")), "{left:?}");
                for kept in ["Half", "Hit", "New"] {
                    let count = |rows: &[String]| rows.iter().filter(|row| *row == kept).count();
                    assert_eq!(count(&left), count(&whole), "{kept} in {left:?}");
                }
                let films = Source::Everywhere("movie".into());
                assert_eq!(app.parts(&films).len(), servers.len());
                let added = Source::ShelfEverywhere("movie.recentlyadded".into());
                assert!(app.parts(&added).is_empty(), "only Kids had these");

                select(&mut app, "# More libraries");
                press(&mut app, KeyCode::Enter);
                press(&mut app, KeyCode::Char('p'));
                if servers.len() > 1 {
                    assert_eq!(labels(&app), [kids], "the other one was first");
                    press(&mut app, KeyCode::Char('p'));
                }
                assert_eq!(app.pending, servers.len(), "each is asked at once");
                assert_eq!(app.stack.len(), 1, "it closed");
                assert_eq!(selected(&app), kids);
                let mut again = labels(&app);
                let mut whole = whole;
                again.sort();
                whole.sort();
                assert_eq!(again, whole);
            }
        }
    }

    #[tokio::test]
    async fn libraries_and_their_shelves_are_in_the_order_of_the_pins() {
        let (mut app, _rx) = test_app();
        app.handle(libraries(FIRST, &LIBRARIES));
        for (id, title) in [("1", "Films"), ("2", "TV"), ("3", "Kids")] {
            let shelf = hub(
                &format!("new.{id}"),
                &format!("New {title}"),
                &[film(id, 1)],
            );
            app.handle(from(FIRST, Load::PromotedIn(id.into(), hubs(&[shelf]))));
        }
        pin(&mut app, "[Films]");
        select(&mut app, "# More libraries");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('p'));
        let headings = |app: &App| -> Vec<_> {
            let shown = labels(app).into_iter();
            shown.filter(|row| row.starts_with("# New")).collect()
        };
        assert_eq!(library_labels(&app), ["[TV]", "[Kids]", "[Films]"]);
        assert_eq!(headings(&app), ["# New TV", "# New Kids", "# New Films"]);
        press(&mut app, KeyCode::Char('K'));
        assert_eq!(library_labels(&app), ["[TV]", "[Films]", "[Kids]"]);
        assert_eq!(headings(&app), ["# New TV", "# New Films", "# New Kids"]);
    }

    fn on_three_servers(pins: Pins) -> App {
        let (mut app, _rx) = choosing_all(&["a", "b", "c"]);
        app.account.pins = pins;
        for id in (0..3).map(ServerId) {
            app.handle(libraries(id, &LIBRARIES));
        }
        app
    }

    #[tokio::test]
    async fn a_change_moves_no_other_library_of_any_server_and_undoes_no_earlier_one() {
        let mut app = on_three_servers(Pins::default());
        let mut other = on_three_servers(Pins::default());
        let mut saved = Pins::default();
        let mut expected = library_labels(&app);
        for unpinned in ["[TV · name-b]", "[Films · name-a]"] {
            pin(&mut app, unpinned);
            expected.retain(|label| label != unpinned);
            assert_eq!(library_labels(&app), expected);
            saved.apply(app.unsaved_pins.last().expect("a change"));
            let reloaded = on_three_servers(saved.clone());
            assert_eq!(library_labels(&reloaded), expected);
        }

        pin(&mut other, "[Kids · name-c]");
        expected.retain(|label| label != "[Kids · name-c]");
        saved.apply(&other.unsaved_pins[0]);
        assert_eq!(library_labels(&on_three_servers(saved)), expected);
    }

    #[tokio::test]
    async fn a_library_moves_past_those_of_other_servers_and_the_cursor_follows() {
        let mut app = on_three_servers(Pins::default());
        let mut expected = library_labels(&app);
        assert_eq!(expected[..2], ["[All Movies]", "[All TV Shows]"]);
        app.pending = 0;
        for (label, outwards) in [("[Films · name-a]", 'K'), ("[Kids · name-c]", 'J')] {
            select(&mut app, label);
            press(&mut app, KeyCode::Char(outwards));
            assert_eq!(library_labels(&app), expected);
            assert!(app.unsaved_pins.is_empty(), "nothing to save");
        }

        let mut saved = Pins::default();
        let moved = "[Films · name-a]";
        select(&mut app, moved);
        for (key, places) in [('J', [2, 3, 4, 5]), ('K', [5, 4, 3, 2])] {
            for at in places {
                expected.swap(at, at + 1);
                press(&mut app, KeyCode::Char(key));
                assert_eq!(library_labels(&app), expected);
                assert_eq!(selected(&app), moved);
                saved.apply(app.unsaved_pins.last().expect("a change"));
                let reloaded = on_three_servers(saved.clone());
                assert_eq!(library_labels(&reloaded), expected);
            }
        }
        assert_eq!(app.pending, 0, "no server is asked");
    }

    #[tokio::test]
    async fn the_cursor_follows_a_library_that_moves_while_home_is_still_coming_in() {
        let (mut app, _rx) = test_app();
        app.handle(libraries(FIRST, &LIBRARIES));
        press(&mut app, KeyCode::Char('J'));
        assert_eq!(library_labels(&app), ["[TV]", "[Films]", "[Kids]"]);
        assert_eq!(selected(&app), "[Films]");
    }

    #[tokio::test]
    async fn a_library_moves_past_the_next_one_that_the_filter_shows() {
        let (mut app, _rx) = test_app();
        app.handle(libraries(FIRST, &LIBRARIES));
        press(&mut app, KeyCode::Char('/'));
        type_in(&mut app, "s");
        press(&mut app, KeyCode::Enter);
        select(&mut app, "[Films]");
        press(&mut app, KeyCode::Char('J'));
        assert_eq!(library_labels(&app), ["[Kids]", "[Films]"]);
        assert_eq!(selected(&app), "[Films]");
        assert_eq!(app.stack[0].filter.as_deref(), Some("s"));
        press(&mut app, KeyCode::Esc);
        assert_eq!(library_labels(&app), ["[TV]", "[Kids]", "[Films]"]);
    }

    #[tokio::test]
    async fn a_library_that_is_not_listed_is_passed_unseen_and_keeps_its_pin() {
        let (mut app, _rx) = test_app();
        app.handle(libraries(FIRST, &LIBRARIES));
        select(&mut app, "[Films]");
        press(&mut app, KeyCode::Char('J'));
        app.handle(libraries(FIRST, &[LIBRARIES[1], LIBRARIES[2]]));
        select(&mut app, "[TV]");
        press(&mut app, KeyCode::Char('J'));
        assert_eq!(library_labels(&app), ["[Kids]", "[TV]"]);
        app.handle(libraries(FIRST, &LIBRARIES));
        assert_eq!(library_labels(&app), ["[Films]", "[Kids]", "[TV]"]);
    }

    #[tokio::test]
    async fn a_server_that_was_not_reached_during_a_change_keeps_its_libraries() {
        let (mut app, _rx) = choosing_all(&["a", "b"]);
        app.handle(joined(0, "a", DEAD));
        app.handle(libraries(FIRST, &LIBRARIES));
        pin(&mut app, "[TV · name-a]");
        app.handle(joined(0, "b", DEAD));
        app.handle(libraries(SECOND, &LIBRARIES[..2]));
        assert_eq!(
            library_labels(&app),
            [
                "[All Movies]",
                "[Films · name-a]",
                "[Kids · name-a]",
                "[Films · name-b]",
                "[TV · name-b]",
            ]
        );

        pin(&mut app, "[Films · name-a]");
        app.handle(libraries(SECOND, &LIBRARIES));
        let left = ["[Kids · name-a]", "[Films · name-b]", "[TV · name-b]"];
        assert_eq!(library_labels(&app)[1..], left, "it is covered now");
    }

    #[tokio::test]
    async fn a_new_library_starts_unpinned_and_a_missing_one_keeps_its_pin() {
        let (mut app, _rx) = test_app();
        app.handle(libraries(FIRST, &LIBRARIES[..2]));
        pin(&mut app, "[TV]");
        app.pending = 0;
        app.handle(libraries(FIRST, &LIBRARIES[1..]));
        assert!(library_labels(&app).is_empty());
        assert_eq!(app.pending, 0, "no unpinned library is asked");
        select(&mut app, "# More libraries");
        press(&mut app, KeyCode::Enter);
        assert_eq!(labels(&app), ["[TV]", "[Kids]"]);

        app.handle(libraries(FIRST, &LIBRARIES));
        assert_eq!(labels(&app), ["[TV]", "[Kids]"]);
        press(&mut app, KeyCode::Esc);
        assert_eq!(library_labels(&app), ["[Films]"]);
    }

    #[tokio::test]
    async fn the_cursor_goes_to_the_row_in_place_of_the_library() {
        let (mut app, _rx) = test_app();
        for part in whole_home(FIRST, true) {
            app.handle(part);
        }
        for (unpinned, next) in [
            ("[Films]", "[TV]"),
            ("[Kids]", "[TV]"),
            ("[TV]", "# More libraries"),
        ] {
            pin(&mut app, unpinned);
            assert_eq!(selected(&app), next);
        }

        press(&mut app, KeyCode::Enter);
        for part in whole_home(FIRST, true) {
            app.handle(part);
            assert_eq!(labels(&app), ["[Films]", "[TV]", "[Kids]"]);
        }
        for (pinned, next) in [
            ("[TV]", "[Kids]"),
            ("[Kids]", "[Films]"),
            ("[Films]", "[Films]"),
        ] {
            pin(&mut app, pinned);
            assert_eq!(selected(&app), next);
        }
        assert_eq!(library_labels(&app), ["[TV]", "[Kids]", "[Films]"]);
    }

    #[tokio::test]
    async fn the_cursor_stays_among_the_libraries_though_home_is_filtered() {
        for (listed, filter, unpinned, next, kept) in [
            (3, "s", "[Films]", "[Kids]", Some("s")),
            (3, "s", "[Kids]", "[Films]", Some("s")),
            (3, "kids", "[Kids]", "[TV]", None),
            (3, "films", "[Films]", "[TV]", None),
            (1, "films", "[Films]", "# More libraries", None),
        ] {
            let (mut app, _rx) = test_app();
            app.handle(libraries(FIRST, &LIBRARIES[..listed]));
            app.handle(watching(FIRST, &[film("Spy Kids", 1), film("Half", 2)]));
            press(&mut app, KeyCode::Char('/'));
            type_in(&mut app, filter);
            press(&mut app, KeyCode::Enter);
            pin(&mut app, unpinned);
            assert_eq!(selected(&app), next, "{unpinned} under {filter}");
            assert_eq!(app.stack[0].filter.as_deref(), kept);
        }
    }

    #[tokio::test]
    async fn the_cursor_settles_with_no_library_pinned() {
        let (mut app, _rx) = test_app();
        app.account.pins.servers = vec!["test-machine".into()];
        let film = json!({ "type": "movie", "title": "Half", "ratingKey": "1" });
        app.handle(watching(FIRST, &[film]));
        app.handle(libraries(FIRST, &LIBRARIES));
        assert_eq!(selected(&app), "Half");
        let mix = json!({ "title": "Mix", "ratingKey": "7" });
        app.handle(from(
            FIRST,
            Load::Promoted(hubs(&[
                hub("home.playlists", "Lists", &[mix]),
                hub("home.continue", "Continue Watching", &[]),
            ])),
        ));
        assert_eq!(labels(&app)[2..5], ["Mix", "# Continue Watching", "Half"]);
        assert_eq!(selected(&app), "Half");
    }

    #[tokio::test]
    async fn an_unnamed_continue_watching_shows_once_unpinning_leaves_no_other_shelf() {
        for says_library in [true, false] {
            let (mut app, _rx) = test_app();
            let mut new = film("Kids New", 3);
            if !says_library {
                new.as_object_mut().unwrap().remove("librarySectionID");
            }
            let shelf = hub("movie.recentlyadded.3", "New Kids", &[new]);
            app.handle(libraries(FIRST, &LIBRARIES));
            app.handle(watching(FIRST, &[film("Half", 1)]));
            app.handle(from(
                FIRST,
                Load::Promoted(hubs(std::slice::from_ref(&shelf))),
            ));
            if !says_library {
                app.handle(from(FIRST, Load::PromotedIn("3".into(), hubs(&[shelf]))));
            }
            assert!(!labels(&app).contains(&"Half".into()));
            pin(&mut app, "[Kids]");
            assert_eq!(labels(&app)[1..3], ["# Continue Watching", "Half"]);
        }
    }

    #[tokio::test]
    async fn the_whole_popular_list_leaves_out_unpinned_libraries() {
        let films = [film("Kids Hit", 3), film("Hit", 1), film("Kids Too", 3)];
        let popular = json!({ "MediaContainer": { "Hub": [
            hub("home.popular", "Popular", &films[..1])] } });
        let mut servers = Vec::new();
        for _ in 0..2 {
            let mock = MockServer::start().await;
            answer(&mock, "/library/sections/all", &listing(&LIBRARIES)).await;
            Mock::given(path("/hubs/promoted"))
                .and(query_param_is_missing("contentDirectoryID"))
                .respond_with(ResponseTemplate::new(200).set_body_json(&popular))
                .mount(&mock)
                .await;
            let list = json!({ "MediaContainer": { "size": 3, "Metadata": films } });
            answer(&mock, "/home.popular", &list.to_string()).await;
            servers.push(mock);
        }
        let (mut app, mut rx) = asking(&[("a", &servers[0]), ("b", &servers[1])]).await;
        pin(&mut app, "[Kids · name-a]");
        select(&mut app, "# Popular in Your Libraries");
        press(&mut app, KeyCode::Enter);
        home_settles(&mut app, &mut rx).await;
        assert_eq!(app.stack.len(), 2);
        assert_eq!(labels(&app), ["Hit", "Kids Hit", "Hit", "Kids Too"]);
    }

    #[tokio::test]
    async fn only_a_library_of_a_plex_server_can_be_pinned_or_moved() {
        let (mut app, _rx) = joined_to(&["a", "b"]);
        for id in [FIRST, SECOND] {
            for part in whole_home(id, false) {
                app.handle(part);
            }
        }
        let before = labels(&app);
        for row in ["[All Movies]", "Half", "# Playlists · name-a"] {
            for key in ['p', 'J', 'K'] {
                select(&mut app, row);
                press(&mut app, KeyCode::Char(key));
                assert_eq!((labels(&app), &app.status), (before.clone(), &None));
            }
        }
        pin(&mut app, "[Films · name-a]");
        pin(&mut app, "[TV · name-a]");
        select(&mut app, "# More libraries");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('J'));
        assert_eq!(labels(&app), ["[Films · name-a]", "[TV · name-a]"]);
        assert_eq!(app.unsaved_pins.len(), 2);

        let (mut app, _rx) = test_app();
        app.handle(switched_to_jellyfin("pharos", "jf-1", DEAD));
        app.handle(Msg::Loaded(Box::new(Load::Libraries(sections(&listing(
            &LIBRARIES,
        ))))));
        select(&mut app, "[Films]");
        for key in ['p', 'J', 'K'] {
            app.status = None;
            press(&mut app, KeyCode::Char(key));
            assert_eq!(library_labels(&app), ["[Films]", "[TV]", "[Kids]"]);
            let status = app.status.as_deref();
            assert_eq!(
                status,
                Some("what is on home is chosen on the Jellyfin server")
            );
        }
    }

    #[tokio::test]
    async fn progress_reaches_a_title_whose_library_is_not_on_home() {
        let (mut app, _rx) = test_app();
        for part in whole_home(FIRST, true) {
            app.handle(part);
        }
        pin(&mut app, "[Kids]");
        let id = "Kids Half".to_string();
        app.handle(Msg::Playback(
            Epoch::default(),
            Playback::Advanced {
                id,
                position_ms: 40,
                duration_ms: 100,
            },
        ));
        select(&mut app, "# More libraries");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('p'));
        select(&mut app, "Kids Half");
        let Some(Row::Item(item)) = app.stack[0].selected() else {
            panic!("a film");
        };
        assert_eq!(item.offset_ms, Some(40));
    }

    #[tokio::test]
    async fn pins_without_a_token_are_kept_at_start_and_by_a_switch_but_not_for_another_account() {
        for (token, shown) in [
            (None, &["[Films]"][..]),
            (Some("other"), &["[Films]", "[TV]", "[Kids]"]),
        ] {
            let (mut app, _rx) = test_app();
            let saved = json!({ "pins": { "servers": ["test-machine"], "libraries": [
                { "server": "test-machine", "library": "1" },
                { "server": "test-machine", "library": "2" }] } });
            app.use_account(serde_json::from_value(saved).expect("an account"));
            app.handle(libraries(FIRST, &LIBRARIES));
            assert_eq!(library_labels(&app), ["[Films]", "[TV]"]);
            pin(&mut app, "[TV]");
            let Msg::Loaded(mut load) = switched_to("spare", "test-machine", DEAD) else {
                panic!("a switch");
            };
            if let Load::Switched { account, .. } = &mut *load {
                account.token = token.map(String::from);
            }
            app.handle(Msg::Loaded(load));
            app.handle(Msg::Loaded(Box::new(Load::Libraries(sections(&listing(
                &LIBRARIES,
            ))))));
            assert_eq!(library_labels(&app), shown);
        }
    }
}
