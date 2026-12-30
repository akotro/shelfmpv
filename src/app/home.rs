use super::*;
use std::collections::HashMap;

const SHELF_LIMIT: i64 = 12;
const CONTINUE_WATCHING: &str = "home.continue";
const POPULAR: &str = "home.popular";
/// Several servers share one shelf of each of these, but by library only of the first.
const SHARED: [(&str, &str); 4] = [
    (POPULAR, "Popular in Your Libraries"),
    ("movie.recentlyadded", "Recently Added Movies"),
    ("tv.recentlyadded", "Recently Added TV"),
    ("music.recent.added", "Recently Added Music"),
];

/// Several servers share one list of each of these kinds of library.
const EVERYWHERE: [(&str, &str); 3] = [
    ("movie", "All Movies"),
    ("show", "All TV Shows"),
    ("artist", "All Music"),
];

/// What one server has said so far about its part of home.
#[derive(Default)]
pub(super) struct HomeRows {
    // The server names this shelf in its promoted list but sends it empty, with nothing
    // behind its key either, so its rows are fetched separately.
    pub(super) continue_watching: Vec<Item>,
    /// What the server gave when asked for all of its shelves. The hidden ones too, or a
    /// hidden Continue Watching would seem not to be named.
    shelves: Vec<Shelf>,
    /// What each library gave, by its id. One that is no longer listed stays here unseen, or
    /// an older answer for the whole server would bring its shelves back.
    by_library: HashMap<String, Vec<Shelf>>,
    pub(super) libraries: Vec<Section>,
    /// The parts that were answered, and whether each has ever arrived.
    pub(super) answered: HashMap<HomePart, bool>,
    /// The libraries that were listed first, if they are asked for their own shelves.
    awaited: Option<Vec<HomePart>>,
}

impl HomeRows {
    pub(super) fn keep_shelves(&mut self, server: ServerId, mut shelves: Vec<Shelf>) {
        shelves.retain(|shelf| {
            shelf.is_called(CONTINUE_WATCHING) || (shelf.title.is_some() && !shelf.items.is_empty())
        });
        self.shelves = shelves_of(server, shelves);
    }

    pub(super) fn keep_library(&mut self, server: ServerId, id: String, shelves: Vec<Shelf>) {
        self.by_library.insert(id, shelves_of(server, shelves));
    }

    /// The libraries that gave this shelf themselves.
    fn givers(&self, shelf: &Shelf) -> impl Iterator<Item = &String> {
        let name = shelf.names.first().cloned();
        let gave = move |given: &Shelf| name.is_some() && given.names.first() == name.as_ref();
        (self.by_library.iter())
            .filter(move |(_, shelves)| shelves.iter().any(&gave))
            .map(|(library, _)| library)
    }

    /// A server that gave nothing at all has put no rows on the screen to keep to, so it
    /// starts over.
    pub(super) fn missed(&mut self, part: HomePart) {
        self.answered.entry(part).or_insert(false);
        if self.settled(false) && !self.answered.values().any(|arrived| *arrived) {
            self.answered.clear();
        }
    }

    fn continue_shelf(&self) -> Option<&Shelf> {
        (self.shelves.iter()).find(|shelf| shelf.is_called(CONTINUE_WATCHING))
    }

    /// The answer for the whole server may take long or never come, so those of all the
    /// libraries do as well. By library, only theirs do.
    fn settled(&self, by_library: bool) -> bool {
        let answered = |part: &HomePart| self.answered.contains_key(part);
        let libraries = (self.awaited.as_ref()).map(|parts| parts.iter().all(answered));
        let shelves = match self.answered.get(&HomePart::Shelves) {
            Some(arrived) => (*arrived && !by_library) || libraries != Some(false),
            None => libraries == Some(true),
        };
        shelves && answered(&HomePart::ContinueWatching) && answered(&HomePart::Libraries)
    }

    pub(super) fn items_mut(&mut self) -> impl Iterator<Item = &mut Item> {
        let shelves = self.by_library.values_mut().flatten();
        let shelved = (shelves.chain(&mut self.shelves)).flat_map(|shelf| &mut shelf.items);
        self.continue_watching.iter_mut().chain(shelved)
    }
}

/// The shelf of this name from `items` of every server, which are in the order of the servers.
pub(super) fn as_one_shelf(name: &str, items: Vec<Item>) -> Vec<Item> {
    if name == POPULAR {
        let mut turns: HashMap<ServerId, usize> = HashMap::new();
        let mut items: Vec<_> = (items.into_iter())
            .map(|item| {
                let turn = turns.entry(item.server).or_default();
                *turn += 1;
                (*turn, item)
            })
            .collect();
        items.sort_by_key(|(turn, _)| *turn);
        return fold(items.into_iter().map(|(_, item)| item));
    }
    let mut items = fold(items);
    items.sort_by_key(|item| std::cmp::Reverse(item.added_at));
    items
}

fn shelves_of(server: ServerId, mut shelves: Vec<Shelf>) -> Vec<Shelf> {
    for shelf in &mut shelves {
        shelf.items = owned_by(server, std::mem::take(&mut shelf.items)).collect();
    }
    shelves
}

impl App {
    pub(super) fn hides(&self, shelf: &Shelf) -> bool {
        self.hidden_shelves.iter().any(|name| shelf.is_called(name))
    }

    /// Each shelf of this server once, without the titles of unpinned libraries. Those that
    /// the libraries gave are in the order of the pins, where the server has the first of them.
    /// One without titles left is dropped, unless there can be others behind it.
    pub(super) fn shelves_of(&self, id: ServerId) -> Vec<Shelf> {
        let home = &self.servers[id.0].home;
        let from_pinned =
            |shelf: &Shelf| (home.givers(shelf)).any(|library| self.is_pinned(id, library));
        let first = home.shelves.iter().position(from_pinned);
        let (before, after) = (home.shelves).split_at(first.unwrap_or(home.shelves.len()));
        let of_libraries = (self.pinned_on(id))
            .filter_map(|library| home.by_library.get(&library.id))
            .flatten();
        let ungiven = |shelf: &&Shelf| home.givers(shelf).next().is_none();
        (before.iter().filter(ungiven).chain(of_libraries))
            .chain(after.iter().filter(ungiven))
            .cloned()
            .filter_map(|mut shelf| {
                shelf.items.retain(|item| self.is_on_home(item));
                let of_whole_server =
                    shelf.is_called(CONTINUE_WATCHING) || shelf.is_called(POPULAR);
                (of_whole_server || !shelf.items.is_empty()).then_some(shelf)
            })
            .collect()
    }

    fn continues(&self, id: ServerId) -> bool {
        let home = &self.servers[id.0].home;
        if let Some(shelf) = home.continue_shelf() {
            return !self.hides(shelf);
        }
        let unnamed = Shelf {
            names: [CONTINUE_WATCHING, "hub.home.continue", "continue"]
                .map(String::from)
                .into(),
            ..Shelf::default()
        };
        let is_visible = |shelf: &Shelf| {
            let mut givers = home.givers(shelf).peekable();
            !self.hides(shelf)
                && (givers.peek().is_none() || givers.any(|library| self.is_pinned(id, library)))
                && shelf.items.iter().any(|item| self.is_on_home(item))
        };
        !self.hides(&unnamed) && !home.shelves.iter().any(is_visible)
    }

    pub(super) fn rebuild_home(&mut self, arrived: Option<(ServerId, HomePart)>) {
        let several = self.servers.len() > 1;
        let by_library = several && self.account.pins.by_library;
        // While the first parts are still coming the cursor stays at the top, unless the
        // viewer moved it; after that it keeps to its row. Any one server is enough,
        // because another may never answer.
        let settled = self
            .servers
            .iter()
            .any(|known| known.home.settled(by_library));
        if let Some((from, part)) = arrived {
            self.servers[from.0].home.answered.insert(part, true);
        }

        let known = || (self.servers.iter().enumerate()).map(|(id, known)| (ServerId(id), known));
        let connected =
            || known().filter_map(|(id, known)| Some((id, known, known.server.as_ref()?)));
        let named = |id| self.name_among_several(id).map(String::from);
        let several_owned = self.servers.iter().filter(|known| known.owned).count() > 1;

        let mut rows: Vec<Row> = connected()
            .filter(|(_, known, _)| known.owned)
            .map(|(id, _, server)| Row::Header {
                title: "Now Playing".into(),
                name: named(id).filter(|_| several_owned),
                key: Some((id, server.sessions_listing())),
            })
            .collect();

        let mut watching: Vec<Item> = known()
            .filter(|(id, _)| self.continues(*id))
            .flat_map(|(_, known)| &known.home.continue_watching)
            .filter(|item| self.is_on_home(item))
            .cloned()
            .collect();
        if several {
            watching.sort_by_key(|item| std::cmp::Reverse(item.last_played_at));
            watching = fold(watching);
        }
        let watching = watching.into_iter().map(Row::Item).collect();
        let mut watching = under("Continue Watching", None, None, watching);
        if several || known().all(|(_, known)| known.home.continue_shelf().is_none()) {
            rows.append(&mut watching);
        }
        let shelves: Vec<_> = known().map(|(id, _)| (id, self.shelves_of(id))).collect();
        let is_merged = |name: &str| several && (!by_library || name == POPULAR);
        let heading = |title: &str, key| Row::Header {
            title: title.into(),
            name: None,
            key,
        };
        let merged = |name, title| heading(title, Some((NOBODY, Listing::new(name))));
        // A merged shelf and those it is made of have different headings, so one takes the place of
        // the other when the layout changes or a second server comes.
        let mut heirs = Vec::new();
        for (name, title) in SHARED.into_iter().filter(|(name, _)| is_merged(name)) {
            let mut items = Vec::new();
            for (id, shelves) in &shelves {
                let called = |shelf: &&Shelf| shelf.is_called(name) && !self.hides(shelf);
                for shelf in shelves.iter().filter(called) {
                    items.extend(shelf.items.iter().cloned());
                    let key = shelf.key.clone().map(|key| (*id, key));
                    let own = shelf.title.as_ref().map(|own| heading(own, key));
                    heirs.extend(own.map(|own| (own, merged(name, title))));
                }
            }
            let items = as_one_shelf(name, items).into_iter();
            let items = items.take(SHELF_LIMIT as usize).map(Row::Item).collect();
            let key = Some((NOBODY, Listing::new(name)));
            rows.extend(under(title, None, key, items));
        }
        let mut libraries: Vec<Row> = (EVERYWHERE.into_iter())
            .filter(|(kind, _)| {
                several && self.parts(&Source::Everywhere((*kind).into())).len() > 1
            })
            .map(|(kind, title)| Row::Section {
                server: NOBODY,
                key: kind.into(),
                title: title.into(),
                kind: kind.into(),
            })
            .collect();
        let shelves = match by_library {
            false => shelves,
            true => (self.pinned().into_iter())
                .filter_map(|(id, library)| {
                    let given = self.servers[id.0].home.by_library.get(&library.id)?;
                    Some((id, given.clone()))
                })
                .collect(),
        };
        for (id, shelves) in shelves {
            for shelf in shelves.into_iter().filter(|shelf| !self.hides(shelf)) {
                let shared = SHARED.iter().find(|(name, _)| shelf.is_called(name));
                if shelf.is_called(CONTINUE_WATCHING) {
                    // Nothing is left here if it already went to the top.
                    rows.append(&mut watching);
                } else if let Some(title) = (shelf.title.as_ref())
                    .filter(|_| !shared.is_some_and(|(name, _)| is_merged(name)))
                {
                    let key = shelf.key.clone().map(|key| (id, key));
                    if let Some((name, all)) = shared {
                        heirs.push((merged(name, all), heading(title, key.clone())));
                    }
                    let items = (shelf.items.into_iter())
                        .filter(|item| self.is_on_home(item))
                        .map(Row::Item)
                        .collect();
                    rows.extend(under(title, named(id), key, items));
                }
            }
        }
        libraries.extend(self.library_rows(self.pinned()));
        rows.extend(under("Libraries", None, None, libraries));
        rows.extend(self.more_libraries_heading());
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
            home.succeed(old, &heirs);
            if !settled && !old.touched {
                home.select_first();
            }
        }
        match self.stack.first_mut() {
            Some(bottom) => *bottom = home,
            None => self.stack.push(home),
        }
        self.rebuild_more_libraries();
    }

    pub fn load_home(&mut self) {
        for id in (0..self.servers.len()).map(ServerId) {
            if self.server(id).is_some() {
                self.load_home_of(id);
            }
        }
    }

    pub(super) fn load_home_of(&mut self, id: ServerId) {
        let missing = |part| move |error| Load::Missing(part, error);
        self.spawn(id, None, move |server| async move {
            let answer = server.continue_watching().await;
            Ok(answer.map_or_else(missing(HomePart::ContinueWatching), Load::ContinueWatching))
        });
        self.spawn(id, None, move |server| async move {
            let answer = server.promoted(SHELF_LIMIT).await;
            Ok(answer.map_or_else(missing(HomePart::Shelves), Load::Promoted))
        });
        self.spawn(id, None, move |server| async move {
            let answer = server.sections().await;
            Ok(answer.map_or_else(missing(HomePart::Libraries), Load::Libraries))
        });
    }

    /// The shelves that Jellyfin promotes are already made from its libraries.
    pub(super) fn load_libraries_of(&mut self, id: ServerId) {
        if !matches!(self.server(id), Some(Server::Plex(_))) {
            return;
        }
        let pinned: Vec<String> = self.pinned_on(id).map(|known| known.id.clone()).collect();
        (self.servers[id.0].home.awaited)
            .get_or_insert_with(|| pinned.iter().cloned().map(HomePart::Library).collect());
        for library in pinned {
            self.load_library(id, library);
        }
    }

    pub(super) fn load_library(&mut self, id: ServerId, library: String) {
        let Some(Server::Plex(plex)) = self.server(id).cloned() else {
            return;
        };
        let pinned: Vec<_> = self.pinned_on(id).map(|known| known.id.as_str()).collect();
        let pinned = pinned.join(",");
        self.run(id, None, async move {
            let answer = plex.promoted_in(&library, &pinned, SHELF_LIMIT).await;
            Ok(match answer {
                Ok(shelves) => Load::PromotedIn(library, shelves),
                Err(error) => Load::Missing(HomePart::Library(library), error),
            })
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::all::tests::{choosing_all, home_settles, joined, DEAD};
    use super::super::fixtures::*;
    use super::super::search::tests::answer;
    use super::*;
    use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use wiremock::matchers::{any, path, query_param, query_param_is_missing};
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
    /// What its only library gives of that.
    const PROMOTED_IN_MOVIES: &str = r#"{"MediaContainer":{"Hub":[
        {"title":"Recently Added","hubIdentifier":"movie.recentlyadded.1",
         "context":"hub.movie.recentlyadded","key":"/library/sections/1/all",
         "Metadata":[{"type":"movie","title":"Solaris","ratingKey":"9"}]}]}}"#;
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

    fn promoted_in(server: ServerId, library: &str, hubs: &str) -> Msg {
        from(server, Load::PromotedIn(library.into(), shelves(hubs)))
    }

    async fn serving(watching: &str) -> MockServer {
        let mock = MockServer::start().await;
        answer(&mock, "/hubs/continueWatching", watching).await;
        answer(&mock, "/library/sections/all", LIBRARIES).await;
        whole_server(&mock, giving(PROMOTED)).await;
        library(&mock, "1", giving(PROMOTED_IN_MOVIES)).await;
        mock
    }

    fn giving(body: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_string(body)
    }

    async fn whole_server(mock: &MockServer, answer: ResponseTemplate) {
        Mock::given(path("/hubs/promoted"))
            .and(query_param_is_missing("contentDirectoryID"))
            .respond_with(answer)
            .mount(mock)
            .await;
    }

    async fn library(mock: &MockServer, id: &str, answer: ResponseTemplate) {
        Mock::given(path("/hubs/promoted"))
            .and(query_param("contentDirectoryID", id))
            .respond_with(answer)
            .mount(mock)
            .await;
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
            "# Recently Added Movies",
            "Solaris",
            "Solaris",
            "# On Deck · poemu",
            "Stalker",
            "# On Deck · uwu",
            "Stalker",
            "# Libraries",
            "[All Movies]",
            "[Movies · poemu]",
            "[Movies · uwu]",
            "# Playlists · poemu",
            "# Playlists · uwu",
        ];
        for turned in 0..8 {
            let (mut app, _rx) = beside(test_app(), test_app());
            let mut parts = all_parts();
            parts.extend(
                [ServerId::default(), SECOND].map(|id| promoted_in(id, "1", PROMOTED_IN_MOVIES)),
            );
            parts.rotate_left(turned);
            for part in parts.into_iter().rev() {
                app.handle(part);
            }
            assert_eq!(labels(&app), expected, "turned by {turned}");
        }
    }

    /// Shelves given as title and identifier, each with one film called the same.
    fn hubs(hubs: &[(&str, &str)]) -> String {
        let hubs: Vec<_> = (hubs.iter())
            .map(|(title, id)| {
                serde_json::json!({ "title": title, "hubIdentifier": id, "Metadata": [
                    { "type": "movie", "title": title, "ratingKey": title }] })
            })
            .collect();
        serde_json::json!({ "MediaContainer": { "Hub": hubs } }).to_string()
    }

    const THREE_LIBRARIES: &str = r#"{"MediaContainer":{"Directory":[
        {"key":"1","title":"Movies","type":"movie"},
        {"key":"2","title":"TV","type":"show"},
        {"key":"3","title":"Music","type":"artist"}]}}"#;

    /// The headings of shelves with something on them.
    fn headings(app: &App) -> Vec<String> {
        let shown = labels(app);
        let shelves = shown.windows(2).filter(|pair| {
            pair[0].starts_with("# ") && !pair[1].starts_with("# ") && !pair[1].starts_with('[')
        });
        shelves.map(|pair| pair[0][2..].to_string()).collect()
    }

    #[tokio::test]
    async fn shelves_of_libraries_are_where_the_server_has_the_first_in_library_order() {
        let given = |server| {
            vec![
                from(server, Load::Libraries(sections(THREE_LIBRARIES))),
                from(
                    server,
                    Load::Promoted(shelves(&hubs(&[
                        ("Popular", "home.popular"),
                        ("Songs", "music.3"),
                        ("Films", "movie.1"),
                        ("Unanswered", "custom.2.9.9"),
                        ("Lists", "home.playlists"),
                    ]))),
                ),
                promoted_in(
                    server,
                    "1",
                    &hubs(&[("Films", "movie.1"), ("Best", "movie.curated.1.1")]),
                ),
                promoted_in(server, "3", &hubs(&[("Songs", "music.3")])),
            ]
        };
        let expected = ["Popular", "Films", "Best", "Songs", "Unanswered", "Lists"];
        for turned in 0..4 {
            let (mut app, _rx) = test_app();
            let mut parts = given(ServerId::default());
            parts.rotate_left(turned);
            for part in parts {
                app.handle(part);
            }
            assert_eq!(headings(&app), expected, "turned by {turned}");
        }
        let mut both = vec!["Popular in Your Libraries".to_string()];
        for name in ["poemu", "uwu"] {
            both.extend(
                expected[1..]
                    .iter()
                    .map(|title| format!("{title} · {name}")),
            );
        }
        for turned in 0..8 {
            let (mut app, _rx) = beside(test_app(), test_app());
            let mut parts = given(ServerId::default());
            parts.extend(given(SECOND));
            parts.rotate_left(turned);
            for part in parts {
                app.handle(part);
            }
            assert_eq!(headings(&app), both, "turned by {turned}");
        }
    }

    #[tokio::test]
    async fn a_server_that_does_not_answer_for_itself_shows_its_libraries() {
        let mock = MockServer::start().await;
        answer(&mock, "/hubs/continueWatching", WATCHING_FIRST).await;
        answer(&mock, "/library/sections/all", LIBRARIES).await;
        let hanging = giving(PROMOTED).set_delay(std::time::Duration::from_secs(60));
        whole_server(&mock, hanging).await;
        library(&mock, "1", giving(PROMOTED_IN_MOVIES)).await;
        let (mut app, mut rx) = app_against(&mock);
        app.load_home();
        settle(&mut app, &mut rx, "the libraries", |app| app.pending == 1).await;
        assert_eq!(headings(&app), ["Continue Watching", "Recently Added"]);

        let _guard = logging(&app);
        app.handle(missing(ServerId::default(), HomePart::Shelves));
        assert_eq!(headings(&app), ["Continue Watching", "Recently Added"]);
        assert_eq!((app.pending, logged(&app)), (0, vec!["gone".to_string()]));

        let unnamed = Load::Promoted(shelves(PROMOTED_IN_MOVIES));
        app.handle(from(ServerId::default(), unnamed));
        assert_eq!(headings(&app), ["Recently Added"], "the server's choice");
    }

    #[tokio::test]
    async fn a_library_that_fails_leaves_the_others_and_what_the_server_gave_for_it() {
        let mock = MockServer::start().await;
        answer(&mock, "/library/sections/all", THREE_LIBRARIES).await;
        answer(&mock, "/hubs/continueWatching", WATCHING_FIRST).await;
        let ok = |shelves: &[(&str, &str)]| giving(&hubs(shelves));
        let (films, shows, songs) = (
            ("Films", "movie.1"),
            ("Shows", "tv.2"),
            ("Songs", "music.3"),
        );
        whole_server(&mock, ok(&[films, shows])).await;
        library(&mock, "1", ok(&[films])).await;
        library(&mock, "2", ResponseTemplate::new(500)).await;
        library(&mock, "3", ok(&[songs])).await;
        let (mut app, mut rx) = app_against(&mock);
        let _guard = logging(&app);
        loaded(&mut app, &mut rx).await;
        assert_eq!(headings(&app), ["Films", "Songs", "Shows"]);
        let logged = logged(&app);
        assert_eq!(logged.len(), 1, "{logged:?}");
        assert!(logged[0].contains("500"), "{logged:?}");
        assert_eq!(app.status.as_ref(), logged.last());
    }

    #[tokio::test]
    async fn a_library_that_is_gone_takes_its_shelves_with_it() {
        let first = ServerId::default();
        let songs = hubs(&[("Songs", "music.3")]);
        let whole = || {
            let hubs = hubs(&[("Films", "movie.1"), ("Songs", "music.3")]);
            from(first, Load::Promoted(shelves(&hubs)))
        };
        let (mut app, _rx) = test_app();
        app.handle(from(first, Load::Libraries(sections(THREE_LIBRARIES))));
        app.handle(whole());
        app.handle(promoted_in(first, "3", &songs));
        assert_eq!(headings(&app), ["Films", "Songs"]);

        app.handle(from(first, Load::Libraries(sections(LIBRARIES))));
        assert_eq!(headings(&app), ["Films"]);
        app.handle(promoted_in(first, "3", &songs));
        app.handle(whole());
        assert_eq!(headings(&app), ["Films"], "answers from before");
    }

    #[tokio::test]
    async fn a_shelf_its_library_says_is_empty_is_neither_shown_nor_opened() {
        let (mut app, _rx) = test_app();
        let empty = r#"{"MediaContainer":{"Hub":[{"title":"Recently Added","size":0,
            "hubIdentifier":"movie.recentlyadded.1","context":"hub.movie.recentlyadded",
            "key":"/library/sections/1/all"}]}}"#;
        app.handle(Msg::Loaded(Box::new(promoted_load())));
        app.handle(Msg::Loaded(Box::new(Load::Libraries(sections(LIBRARIES)))));
        app.handle(promoted_in(ServerId::default(), "1", empty));
        assert_eq!(headings(&app), ["On Deck"]);
        let added = Source::ShelfEverywhere("movie.recentlyadded".into());
        assert!(app.parts(&added).is_empty());
    }

    #[tokio::test]
    async fn the_cursor_settles_once_the_libraries_answered_for_a_slow_server() {
        let first = ServerId::default();
        let nothing = || page(r#"{"MediaContainer":{}}"#);
        let films = || promoted_in(first, "1", &hubs(&[("Films", "movie.1")]));
        let (mut app, _rx) = test_app();
        app.handle(from(first, Load::ContinueWatching(nothing())));
        app.handle(from(first, Load::Libraries(sections(LIBRARIES))));
        app.handle(films());
        assert_eq!(selected(&app), "Films");
        let popular = hubs(&[("Popular", "home.popular"), ("Films", "movie.1")]);
        app.handle(from(first, Load::Promoted(shelves(&popular))));
        assert_eq!(headings(&app), ["Popular", "Films"]);
        assert_eq!(selected(&app), "Films");

        let (mut app, _rx) = test_app();
        app.handle(from(first, Load::ContinueWatching(nothing())));
        app.handle(missing(first, HomePart::Shelves));
        app.handle(from(first, Load::Libraries(sections(LIBRARIES))));
        app.handle(films());
        assert_eq!(selected(&app), "Films", "the first ones it gave");

        let (mut app, _rx) = beside(test_app(), test_app());
        app.account.pins.by_library = true;
        app.handle(from(first, Load::ContinueWatching(nothing())));
        app.handle(from(first, Load::Libraries(sections(LIBRARIES))));
        app.handle(from(first, Load::Promoted(shelves(PROMOTED))));
        app.handle(films());
        assert_eq!(selected(&app), "Films", "by library only they matter");
    }

    #[tokio::test]
    async fn one_server_naming_continue_watching_after_a_shelf_has_it_there() {
        let (mut app, _rx) = test_app();
        for part in all_parts().into_iter().take(3) {
            app.handle(part);
        }
        assert_eq!(
            labels(&app)[..4],
            [
                "# Now Playing",
                "# Recently Added",
                "Solaris",
                "# Continue Watching"
            ]
        );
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
    async fn a_server_that_cannot_be_reached_is_named_shortly_and_logged_whole() {
        let first = serving(WATCHING_FIRST).await;
        let (mut app, mut rx) = choosing_all(&["a", "b"]);
        app.handle(joined(0, "a", &first.uri()));
        home_settles(&mut app, &mut rx).await;
        let _guard = logging(&app);
        app.handle(joined(0, "b", DEAD));
        home_settles(&mut app, &mut rx).await;

        let expected = "name-b: could not connect, r to retry";
        assert_eq!(app.status_line().as_deref(), Some(expected));
        let logged = logged(&app);
        assert_eq!(logged.len(), 3, "{logged:?}");
        for error in logged {
            assert!(error.starts_with("name-b: GET /"), "{error}");
            assert!(error.contains("client error (Connect)"), "{error}");
        }
    }

    #[tokio::test]
    async fn one_server_that_cannot_be_reached_is_asked_again_from_an_empty_home() {
        for switched in [
            switched_to("spare", "server-2", DEAD),
            switched_to_jellyfin("pharos", "jf-1", DEAD),
        ] {
            let (mut app, mut rx) = test_app();
            let _guard = logging(&app);
            app.handle(switched);
            home_settles(&mut app, &mut rx).await;
            let expected = "could not connect, r to retry";
            assert_eq!(app.status_line().as_deref(), Some(expected));
            let logged = logged(&app);
            assert_eq!(logged.len(), 3, "{logged:?}");
            assert!(logged.iter().all(|error| error.starts_with("GET /")));

            press(&mut app, KeyCode::Char('r'));
            assert_eq!(app.pending, 3);
        }
    }

    #[tokio::test]
    async fn an_http_error_is_shown_and_logged_whole() {
        let failing = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(500))
            .mount(&failing)
            .await;
        let (mut app, mut rx) = app_against(&failing);
        let _guard = logging(&app);
        loaded(&mut app, &mut rx).await;
        let status = app.status.clone().expect("a failure");
        assert!(status.starts_with("HTTP status server error (500"));
        let logged = logged(&app);
        assert_eq!(logged.len(), 3, "{logged:?}");
        assert_eq!(logged.last(), Some(&status));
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
        from(server, Load::Missing(part, anyhow!("gone")))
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
            ("# Recently Added", "# Recently Added Movies"),
            ("Solaris", "Solaris"),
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
        select(&mut app, "[Movies · uwu]");
        for part in parts {
            app.handle(part);
            assert_eq!(selected(&app), "[Movies · uwu]");
        }
    }

    #[tokio::test]
    async fn a_mark_outlives_the_arrival_of_another_servers_rows() {
        for (row, server) in [("Between", SECOND), ("Solaris", ServerId::default())] {
            let (mut app, _rx) = beside(test_app(), test_app());
            let mut parts = all_parts();
            let late = parts.remove(0);
            parts.push(promoted_in(server, "1", PROMOTED_IN_MOVIES));
            for part in parts {
                app.handle(part);
            }
            select(&mut app, row);
            press(&mut app, KeyCode::Char('w'));
            app.handle(late);
            let Some(Row::Item(item)) = app.stack[0].selected() else {
                panic!("a film");
            };
            assert_eq!((item.server, item.is_watched()), (server, true));
        }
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

    const SHARED_FIRST: &str = r#"{"MediaContainer":{"Metadata":[
        {"type":"movie","title":"Newest","ratingKey":"56","guid":"plex://movie/n","lastViewedAt":300},
        {"type":"movie","title":"Solaris","ratingKey":"57","guid":"plex://movie/s",
         "duration":1000,"viewOffset":100,"lastViewedAt":100}]}}"#;
    const SHARED_SECOND: &str = r#"{"MediaContainer":{"Metadata":[
        {"type":"movie","title":"Solaris","ratingKey":"8","guid":"plex://movie/s",
         "duration":1000,"viewOffset":200,"lastViewedAt":200},
        {"type":"movie","title":"Oldest","ratingKey":"57","guid":"plex://movie/o","lastViewedAt":50}]}}"#;

    fn watching(server: ServerId, films: &str) -> Msg {
        from(server, Load::ContinueWatching(page(films)))
    }

    /// Two servers with Solaris half watched on both, last played on the second.
    fn sharing(first: Running, second: Running) -> Running {
        let (mut app, rx) = beside(first, second);
        for part in all_parts() {
            app.handle(part);
        }
        app.handle(watching(ServerId::default(), SHARED_FIRST));
        app.handle(watching(SECOND, SHARED_SECOND));
        select(&mut app, "Solaris");
        (app, rx)
    }

    fn solaris(app: &App) -> &Item {
        match app.stack[0].selected() {
            Some(Row::Item(item)) if item.title.as_deref() == Some("Solaris") => item,
            _ => panic!("the cursor left Solaris"),
        }
    }

    #[tokio::test]
    async fn a_film_on_two_servers_is_one_row_led_by_the_copy_played_last() {
        let (mut app, _rx) = sharing(test_app(), test_app());
        assert_eq!(
            labels(&app)[1..5],
            ["# Continue Watching", "Newest", "Solaris", "Oldest"]
        );
        let film = solaris(&app);
        assert_eq!((film.server, film.offset_ms), (SECOND, Some(200)));

        assert!(drawn(&mut app, 160).join("\n").contains("on poemu · uwu"));
        press(&mut app, KeyCode::Up);
        let shown = drawn(&mut app, 160).join("\n");
        assert!(shown.contains("on poemu "), "not folded: {shown}");
        assert!(!shown.contains("on poemu ·"), "{shown}");
    }

    /// Each line of the screen, a column for each character but the second of a wide one.
    fn drawn(app: &mut App, width: u16) -> Vec<String> {
        let backend = ratatui::backend::TestBackend::new(width, 30);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| crate::ui::draw::draw(frame, app))
            .unwrap();
        let cells = terminal.backend().buffer().content.chunks(width.into());
        cells
            .map(|line| line.iter().map(|cell| cell.symbol()).collect())
            .collect()
    }

    /// The list's part of the line that holds `title`, without the blanks around it.
    fn listed(app: &mut App, width: u16, title: &str) -> String {
        let lines = drawn(app, width);
        let mut left = lines
            .iter()
            .skip(1)
            .filter_map(|line| line.split('│').next());
        let line = left.find(|line| line.contains(title));
        let line = line.unwrap_or_else(|| panic!("no {title} in {lines:#?}"));
        line.trim().into()
    }

    #[tokio::test]
    async fn rows_of_several_servers_name_theirs_at_the_right_edge() {
        let (mut app, _rx) = sharing(test_app(), test_app());
        // 60 columns of list, less the padding, the cursor and the marker.
        let row = |mark: &str, title: &str, names: &str| {
            let gap = 51 - title.chars().count() - names.chars().count();
            format!("{mark} {title}{}{names}", " ".repeat(gap))
        };
        assert_eq!(listed(&mut app, 100, "Newest"), row("•", "Newest", "poemu"));
        assert_eq!(listed(&mut app, 100, "Oldest"), row("•", "Oldest", "uwu"));
        let folded = row("▌  20%", "Solaris", "poemu · uwu");
        assert_eq!(listed(&mut app, 100, "Solaris"), folded);

        app.servers[1].name = Some("a server with quite a long name".into());
        let cut = row("▌  20%", "Solaris", "poemu · a server with quite…");
        assert_eq!(listed(&mut app, 100, "Solaris"), cut);
    }

    #[tokio::test]
    async fn a_long_title_is_cut_before_the_names_in_terminal_columns() {
        // The list has 36 columns, which leaves 20 for the title.
        for (title, shown) in [
            ("Exactly twenty chars", "Exactly twenty chars  poemu"),
            ("One more than it takes", "One more than it ta…  poemu"),
            // Cut before a character that would take the last two columns.
            (
                "惑星ソラリス惑星ソラリス",
                "惑 星 ソ ラ リ ス 惑 星 ソ …   poemu",
            ),
            (
                "惑星ソラリス惑星ソラ",
                "惑 星 ソ ラ リ ス 惑 星 ソ ラ   poemu",
            ),
            ("❤️❤️ Exactly 20 wide", "❤️ ❤️  Exactly 20 wide  poemu"),
            ("ｶﾞ Exactly 20 columns", "ｶﾞ  Exactly 20 colum…  poemu"),
        ] {
            let (mut app, _rx) = beside(test_app(), test_app());
            let film = serde_json::json!({ "MediaContainer": { "Metadata": [
                { "type": "movie", "title": title, "ratingKey": "1",
                  "lastViewedAt": 900 }] } });
            app.handle(watching(ServerId::default(), &film.to_string()));
            for part in all_parts().into_iter().skip(1) {
                app.handle(part);
            }
            let line = listed(&mut app, 60, "poemu");
            assert!(line.ends_with(&format!("• {shown}")), "{line:?}");
        }
    }

    #[tokio::test]
    async fn a_screen_of_one_server_names_none_in_its_rows() {
        let (mut app, _rx) = test_app();
        app.servers[0].name = Some("poemu".into());
        app.handle(watching(ServerId::default(), SHARED_FIRST));
        for part in all_parts().into_iter().skip(1).take(2) {
            app.handle(part);
        }
        assert_eq!(listed(&mut app, 100, "Newest"), "• Newest");
        assert!(!drawn(&mut app, 100)[1..].join("").contains("poemu"));

        let (mut app, _rx) = beside(test_app(), test_app());
        app.handle(from(SECOND, library_load()));
        assert_eq!(app.server_name(), Some("uwu"));
        assert_eq!(listed(&mut app, 100, "Aliens"), "• Aliens (1986)");
        assert!(drawn(&mut app, 100).join("\n").contains("on uwu"));
    }

    #[tokio::test]
    async fn every_row_in_sight_names_its_server_wherever_the_list_was_scrolled() {
        let film = |n: i32| {
            Row::Item(Item {
                server: SECOND,
                title: Some(format!("Film {n}")),
                ..Item::default()
            })
        };
        let (mut app, _rx) = beside(test_app(), test_app());
        let rows = (0..200).map(film).collect();
        let source = Source::Everywhere("movie".into());
        app.place(Screen::new(NOBODY, "All Movies".into(), source, rows, 200));
        for key in ['G', 'g'] {
            press(&mut app, KeyCode::Char(key));
            let lines = drawn(&mut app, 100);
            let named = lines.iter().filter(|line| line.contains(" uwu │"));
            assert_eq!(named.count(), 28, "after {key}: {lines:#?}");
        }
    }

    #[tokio::test]
    async fn one_server_with_the_same_film_twice_shows_it_twice() {
        let (mut app, _rx) = test_app();
        let twice = SHARED_FIRST.replace("plex://movie/n", "plex://movie/s");
        app.handle(watching(ServerId::default(), &twice));
        assert_eq!(labels(&app)[2..4], ["Newest", "Solaris"]);
    }

    #[tokio::test]
    async fn the_cursor_stays_on_a_folded_row_when_another_copy_comes_to_lead_it() {
        let (mut app, _rx) = beside(test_app(), test_app());
        let mut parts = all_parts();
        parts.truncate(3);
        parts[0] = watching(ServerId::default(), SHARED_FIRST);
        for part in parts {
            app.handle(part);
        }
        select(&mut app, "Solaris");
        assert_eq!(solaris(&app).server, ServerId::default());

        app.handle(watching(SECOND, SHARED_SECOND));
        assert_eq!(solaris(&app).server, SECOND, "a server came late");

        let newer = SHARED_FIRST.replace(":100}", ":400}");
        app.handle(watching(ServerId::default(), &newer));
        assert_eq!(solaris(&app).server, ServerId::default(), "refreshed");
        assert_eq!(selected(&app), labels(&app)[2], "at the top");

        let gone = r#"{"MediaContainer":{}}"#;
        app.handle(watching(ServerId::default(), gone));
        assert_eq!(solaris(&app).server, SECOND, "the leading copy went");
    }

    async fn marking(ids: &[&str]) -> MockServer {
        let mock = serving(r#"{"MediaContainer":{}}"#).await;
        for id in ids {
            Mock::given(path("/:/scrobble"))
                .and(query_param("key", *id))
                .respond_with(ResponseTemplate::new(200))
                .expect(1..)
                .mount(&mock)
                .await;
        }
        mock
    }

    async fn marked(app: &mut App, rx: &mut mpsc::Receiver<Msg>) {
        press(app, KeyCode::Char('w'));
        assert!(solaris(app).is_watched(), "at once");
        settle(app, rx, "the marks", |app| app.marks.is_empty()).await;
    }

    #[tokio::test]
    async fn a_mark_on_a_folded_row_reaches_every_copy() {
        let (first, second) = (marking(&["57"]).await, marking(&["8"]).await);
        let (mut app, mut rx) = sharing(app_against(&first), app_against(&second));
        marked(&mut app, &mut rx).await;
        assert_eq!(app.status, None);
        assert_eq!(app.pending, 6, "home is asked for once");
        for known in &mut app.servers {
            let mut films = known.home.continue_watching.iter();
            let film = films.find(|item| item.title.as_deref() == Some("Solaris"));
            assert!(film.expect("the film").is_watched());
        }
    }

    #[tokio::test]
    async fn a_mark_that_fails_on_one_server_is_reported_and_kept_on_the_other() {
        let (none, on_first, on_second): (&[&str], &[&str], &[&str]) = (&[], &["57"], &["8"]);
        for (first, second, failing, shown) in [
            (on_first, none, "uwu", (false, Some(200))),
            (none, on_second, "poemu", (true, None)),
        ] {
            let (first, second) = (marking(first).await, marking(second).await);
            let (mut app, mut rx) = sharing(app_against(&first), app_against(&second));
            marked(&mut app, &mut rx).await;

            let film = solaris(&app);
            assert_eq!((film.is_watched(), film.offset_ms), shown, "{failing}");
            let watched = [ServerId(0), SECOND].map(|server| {
                let mut films = app.servers[server.0].home.continue_watching.iter();
                let film = films.find(|item| item.title.as_deref() == Some("Solaris"));
                film.expect("the film").is_watched()
            });
            assert_eq!(watched, [failing == "uwu", failing == "poemu"]);

            settle(&mut app, &mut rx, "home", |app| app.pending == 0).await;
            let status = app.status.clone().expect("a failure");
            assert!(
                status.starts_with(&format!("{failing}: Solaris: ")),
                "{status}"
            );
            assert!(!status.contains(", "), "only the one: {status}");
        }
    }

    #[tokio::test]
    async fn marks_that_cannot_connect_name_the_title_and_do_not_offer_to_retry() {
        let (mut app, mut rx) = choosing_all(&["a", "b"]);
        app.handle(joined(0, "a", DEAD));
        app.handle(joined(0, "b", DEAD));
        home_settles(&mut app, &mut rx).await;
        app.handle(watching(ServerId::default(), SHARED_FIRST));
        app.handle(watching(SECOND, SHARED_SECOND));
        for (row, expected) in [
            ("Oldest", "name-b: Oldest: could not connect"),
            (
                "Solaris",
                "marking failed on name-b, name-a - \
                 name-b: Solaris: could not connect, name-a: Solaris: could not connect",
            ),
        ] {
            select(&mut app, row);
            let _guard = logging(&app);
            press(&mut app, KeyCode::Char('w'));
            settle(&mut app, &mut rx, "the marks", |app| app.marks.is_empty()).await;
            assert_eq!(app.status_line().as_deref(), Some(expected));
        }
        let logged = logged(&app);
        assert_eq!(logged.len(), 3, "{logged:?}");
        let whole = "name-b: Oldest: error sending request for url (http://127.0.0.1:1/:/scrobble";
        assert!(logged[0].starts_with(whole), "{logged:?}");
    }

    #[tokio::test]
    async fn a_failed_mark_of_one_copy_gives_a_folded_row_back_what_it_showed() {
        let first = marking(&[]).await;
        let (mut app, mut rx) = sharing(app_against(&first), test_app());
        let library = item_rows(ServerId::default(), page(SHARED_FIRST).items).collect();
        let source = Source::Section("1".into());
        app.place(Screen::new(
            ServerId::default(),
            "Movies".into(),
            source,
            library,
            2,
        ));
        press(&mut app, KeyCode::Down);
        marked(&mut app, &mut rx).await;
        assert_eq!(solaris(&app).offset_ms, Some(200));
    }

    #[tokio::test]
    async fn a_failed_mark_does_not_restore_what_an_earlier_one_only_showed() {
        let (first, second) = (marking(&["57"]).await, marking(&[]).await);
        let (mut app, mut rx) = sharing(app_against(&first), app_against(&second));
        let promoted = PROMOTED.replace(r#""ratingKey":"9""#, r#""ratingKey":"57""#);
        app.handle(from(
            ServerId::default(),
            Load::Promoted(shelves(&promoted)),
        ));
        select(&mut app, "# Recently Added Movies");
        press(&mut app, KeyCode::Char('w'));

        select(&mut app, "Solaris");
        marked(&mut app, &mut rx).await;
        let film = solaris(&app);
        assert_eq!((film.server, film.offset_ms), (SECOND, Some(200)));
        assert!(!film.is_watched());
    }

    #[tokio::test]
    async fn the_copy_just_played_leads_its_row_at_once() {
        for (position_ms, watched, offset_ms) in [(700, false, Some(700)), (1900, true, None)] {
            let (mut app, _rx) = sharing(test_app(), test_app());
            let longer = SHARED_FIRST.replace("1000", "2000");
            app.handle(watching(ServerId::default(), &longer));
            app.handle(Msg::Playback(
                Epoch::default(),
                Playback::Advanced {
                    id: "57".into(),
                    position_ms,
                    duration_ms: 2000,
                },
            ));
            let film = solaris(&app);
            assert_eq!(film.key(), Some(Key::on_first("57")));
            assert_eq!((film.offset_ms, film.duration_ms), (offset_ms, Some(2000)));
            assert_eq!(film.is_watched(), watched);
            assert_eq!(selected(&app), labels(&app)[2], "the newest of all");
        }
    }

    #[tokio::test]
    async fn a_cursor_moved_while_home_loads_stays_on_its_row() {
        let newer = SHARED_SECOND.replace(":200}", ":400}");
        let newest = r#"{"MediaContainer":{"Metadata":[
            {"type":"movie","title":"Alien","ratingKey":"3","guid":"plex://movie/a","lastViewedAt":600},
            {"type":"movie","title":"Solaris","ratingKey":"4","guid":"plex://movie/s","lastViewedAt":500}]}}"#;
        let click = Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 4,
            modifiers: KeyModifiers::NONE,
        });
        let down = Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        for input in [down, click] {
            let (mut app, _rx) = beside(beside(test_app(), test_app()), test_app());
            app.handle(watching(ServerId::default(), SHARED_FIRST));
            app.hits.list = ratatui::layout::Rect::new(0, 0, 80, 20);
            app.handle(Msg::Input(input));
            app.handle(watching(SECOND, &newer));
            assert_eq!(solaris(&app).server, SECOND);
            app.handle(watching(ServerId(2), newest));
            assert_eq!(
                solaris(&app).server,
                ServerId(2),
                "it was sorted to the top"
            );
        }

        let filter = |text: &str| text.chars().map(KeyCode::Char).collect();
        let cancelled = vec![KeyCode::Char('/'), KeyCode::Esc];
        for (before, keys, after, row) in [
            (0, vec![KeyCode::Down], &[1][..], "Newest"),
            (0, vec![KeyCode::End], &[1], "# Playlists"),
            (0, filter("/est"), &[1], "Oldest"),
            // Nothing matches until the first reply.
            (2, filter("/l"), &[0, 1], "Oldest"),
            (2, cancelled, &[0], "Undated"),
        ] {
            let (mut app, _rx) = test_app();
            app.handle(all_parts().remove(before));
            for key in &keys {
                press(&mut app, *key);
            }
            for part in after {
                app.handle(all_parts().remove(*part));
            }
            assert_eq!(selected(&app), row, "with one server, after {keys:?}");
        }
    }

    /// A shelf of films given as id, guid and when each was added.
    fn recent(name: &str, films: &[(&str, &str, i64)]) -> serde_json::Value {
        let films: Vec<_> = (films.iter())
            .map(|(id, guid, added)| {
                serde_json::json!({ "type": "movie", "title": guid, "ratingKey": id,
                    "guid": format!("plex://movie/{guid}"), "addedAt": added })
            })
            .collect();
        serde_json::json!({ "title": format!("New in {name}"), "context": format!("hub.{name}"),
            "hubIdentifier": format!("{name}.1"), "key": format!("/{name}"), "Metadata": films })
    }

    fn promoting(server: ServerId, hubs: &[serde_json::Value]) -> Msg {
        let hubs = serde_json::json!({ "MediaContainer": { "Hub": hubs } });
        from(server, Load::Promoted(shelves(&hubs.to_string())))
    }

    #[tokio::test]
    async fn what_was_added_to_several_servers_is_one_shelf_per_kind() {
        let (mut app, _rx) = beside(test_app(), test_app());
        app.hidden_shelves = vec!["music.recent.added.1".into()];
        let mut other_music = recent("music.recent.added", &[("5", "Shown", 1)]);
        other_music["hubIdentifier"] = "music.recent.added.2".into();
        app.handle(promoting(
            SECOND,
            &[
                other_music,
                recent("tv.recentlyadded", &[("4", "Late", 40)]),
                recent(
                    "movie.recentlyadded",
                    &[("1", "Both", 30), ("2", "New", 20)],
                ),
            ],
        ));
        app.handle(promoting(
            ServerId::default(),
            &[
                recent("music.recent.added", &[("5", "Hidden", 2)]),
                recent("movie.recentlyadded", &[("1", "Old", 5), ("2", "Both", 10)]),
                recent("tv.recentlyadded", &[("3", "Early", 3)]),
            ],
        ));
        assert_eq!(
            labels(&app)[1..11],
            [
                "# Recently Added Movies",
                "New",
                "Both",
                "Old",
                "# Recently Added TV",
                "Late",
                "Early",
                "# Recently Added Music",
                "Shown",
                "# Playlists · poemu",
            ]
        );
        let rows = &app.stack[0].rows;
        let Row::Item(both) = &rows[3] else {
            panic!("a film");
        };
        let second = Key {
            server: SECOND,
            id: "1".into(),
        };
        assert!(both.keys().eq([Key::on_first("2"), second]));
    }

    #[tokio::test]
    async fn a_shared_title_takes_one_of_the_twelve_places() {
        let (mut app, _rx) = beside(test_app(), test_app());
        let names: Vec<String> = (0..14).map(|n| format!("film{n}")).collect();
        let films: Vec<_> = (names.iter().zip(1..))
            .map(|(name, n)| (name.as_str(), name.as_str(), 100 - n))
            .collect();
        for (server, films) in [(ServerId::default(), &films[2..]), (SECOND, &films[..12])] {
            app.handle(promoting(server, &[recent("movie.recentlyadded", films)]));
        }
        assert_eq!(labels(&app)[2..14], names[..12]);
        assert_eq!(labels(&app)[14], "# Playlists · poemu");
    }

    #[tokio::test]
    async fn popular_titles_take_turns_in_the_order_of_the_servers() {
        let first = [("1", "One", 0), ("2", "Two", 0), ("3", "Both", 0)];
        let second = [("1", "Uno", 0), ("2", "Both", 0), ("3", "Tres", 99)];
        let popular = [first, second].map(|films| recent("home.popular", &films));
        let added = recent("movie.recentlyadded", &[("9", "Added", 1)]);
        for turned in [false, true] {
            let (mut app, _rx) = beside(test_app(), test_app());
            let mut parts = vec![
                promoting(ServerId::default(), &[added.clone(), popular[0].clone()]),
                promoting(SECOND, &[popular[1].clone()]),
            ];
            if turned {
                parts.reverse();
            }
            for part in parts {
                app.handle(part);
            }
            assert_eq!(
                labels(&app)[1..9],
                [
                    "# Popular in Your Libraries",
                    "One",
                    "Uno",
                    "Two",
                    "Both",
                    "Tres",
                    "# Recently Added Movies",
                    "Added",
                ]
            );
            let Row::Item(both) = &app.stack[0].rows[5] else {
                panic!("a film");
            };
            assert_eq!(both.server, SECOND, "the copy at the best place leads");

            app.hidden_shelves = vec!["home.popular".into()];
            app.rebuild_home(None);
            assert_eq!(headings(&app), ["Recently Added Movies"]);
        }
    }

    #[tokio::test]
    async fn a_late_server_merges_into_the_shelf_shown_and_the_cursor_stays() {
        for (name, title, merged) in [
            (
                "movie.recentlyadded",
                "# Recently Added Movies",
                ["New", "Both", "Old"],
            ),
            (
                "home.popular",
                "# Popular in Your Libraries",
                ["Both", "New", "Old"],
            ),
        ] {
            let alone = format!("# New in {name}");
            for (row, renamed) in [("Old", "Old"), (alone.as_str(), title)] {
                let (mut app, rx) = test_app();
                app.handle(from(
                    ServerId::default(),
                    Load::ContinueWatching(page(WATCHING_SECOND)),
                ));
                let shelf = recent(name, &[("1", "Both", 20), ("2", "Old", 10)]);
                app.handle(promoting(ServerId::default(), &[shelf]));
                select(&mut app, row);

                let (mut app, _rx) = beside((app, rx), test_app());
                app.handle(from(SECOND, Load::ContinueWatching(page(WATCHING_FIRST))));
                assert_eq!(selected(&app), renamed);
                let shelf = recent(name, &[("8", "New", 30), ("9", "Both", 25)]);
                app.handle(promoting(SECOND, &[shelf]));
                let shown = labels(&app);
                let at = shown.iter().position(|label| label == title);
                assert_eq!(shown[at.expect("the shelf") + 1..][..3], merged);
                assert_eq!(selected(&app), renamed);
            }
        }
    }
}
