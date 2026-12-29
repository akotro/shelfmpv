use super::home::as_one_shelf;
use super::*;
use std::cmp::Reverse;
use std::collections::{BTreeSet, HashSet};

const CHUNK: i64 = 500;
const ADDED: &str = "addedAt";
const RELEASED: &str = "originallyAvailableAt";

impl App {
    /// The libraries or shelves behind one of these lists, in the order of the servers.
    pub(super) fn parts(&self, source: &Source) -> PerServer<Source> {
        let mut parts = Vec::new();
        for id in (0..self.servers.len()).map(ServerId) {
            match source {
                Source::Everywhere(kind) => {
                    let libraries = (self.pinned_on(id))
                        .filter(|library| library.kind == *kind && !library.home_videos);
                    parts
                        .extend(libraries.map(|library| (id, Source::Section(library.id.clone()))));
                }
                Source::ShelfEverywhere(name) => {
                    let shelves = (self.shelves_of(id).into_iter())
                        .filter(|shelf| shelf.is_called(name) && !self.hides(shelf));
                    let keys = shelves.filter_map(|shelf| shelf.key);
                    parts.extend(keys.map(|key| (id, Source::Listing(key))));
                }
                _ => {}
            }
        }
        // Two libraries can have their shelves open the same list.
        parts.dedup();
        parts
    }

    pub(super) fn list_everywhere(&mut self, title: String, source: Source) {
        self.clear_to_open();
        let asked: Vec<_> = (self.parts(&source).into_iter())
            .filter_map(|(id, part)| {
                let server = self.server(id)?.clone();
                Some((id, tokio::spawn(async move { whole(&server, &part).await })))
            })
            .collect();
        self.run(NOBODY, None, async move {
            let mut answers = Vec::new();
            for (id, answer) in asked {
                answers.push((id, answer.await?));
            }
            Ok(Load::Listed {
                title,
                source,
                answers,
            })
        });
    }

    pub(super) fn listed(
        &mut self,
        title: String,
        source: Source,
        answers: PerServer<Result<Vec<Item>>>,
    ) {
        let Some((arrived, missing)) = self.arrived("listing", &source, answers) else {
            return;
        };
        let mut copies: Vec<Item> = (arrived.into_iter())
            .flat_map(|(id, items)| owned_by(id, items))
            .filter(|item| self.is_on_home(item))
            .collect();
        if let Some(old) = (self.stack.iter()).find(|old| Some(old.id) == self.again) {
            let known: HashSet<Key> = copies.iter().filter_map(Item::key).collect();
            let kept = (old.copies.iter())
                .filter(|copy| missing.contains(&copy.server))
                .filter(|copy| copy.key().is_none_or(|key| !known.contains(&key)));
            copies.extend(kept.cloned());
            // The first copy leads its row.
            copies.sort_by_key(|copy| copy.server.0);
        }

        let items = match &source {
            Source::ShelfEverywhere(name) => as_one_shelf(name, copies.clone()),
            _ => {
                let mut items = fold(copies.iter().cloned());
                items.sort_by_cached_key(|item| sorts_by(item).to_lowercase());
                items
            }
        };
        let total = items.len() as i64;
        let rows = items.into_iter().map(Row::Item).collect();
        let mut screen = Screen::new(NOBODY, title, source, rows, total);
        screen.copies = copies;
        screen.missing = self.names_of(&missing);
        self.place(screen);
        self.refine_everywhere_again();
    }

    /// Everything that was made from a merged list, now that the list has changed.
    pub(super) fn refine_everywhere_again(&mut self) {
        let made: Vec<_> = (self.stack.iter())
            .filter(|screen| screen.is_from_everywhere())
            .map(|screen| (screen.id, screen.title.clone(), screen.source.clone()))
            .collect();
        for (id, title, source) in made {
            self.again = Some(id);
            self.refine_everywhere(title, source);
        }
        self.again = None;
    }

    /// The screen that is asked again for the one in front.
    pub(crate) fn asked_again(&self) -> Option<&Screen> {
        asked_for(&self.stack)
    }

    /// A menu, or what was chosen in one, from the list that is already here.
    pub(super) fn refine_everywhere(&mut self, title: String, source: Source) {
        self.clear_to_open();
        let (Source::Sorts(refine)
        | Source::Filters(refine)
        | Source::Letters(refine)
        | Source::Refined(refine)) = &source
        else {
            return;
        };
        let whole = Source::Everywhere(refine.section.clone());
        let Some(list) = self.stack.iter().rev().find(|list| list.source == whole) else {
            return;
        };
        let filtered = list.rows.iter().filter_map(|row| match row {
            Row::Item(item) if refine.filter.is_none() || !item.is_watched() => Some(item),
            _ => None,
        });
        let menu = match &source {
            Source::Sorts(_) => Menu::Sorts(
                [(ADDED, "Date Added"), (RELEASED, "Release Date")]
                    .map(|(key, label)| Sort {
                        key: key.into(),
                        label: label.into(),
                        descending_by_default: true,
                    })
                    .into(),
            ),
            Source::Filters(_) => Menu::Facets(vec![Facet {
                param: "unwatched".into(),
                label: "Unwatched".into(),
                values: None,
            }]),
            Source::Letters(_) => {
                let letters: BTreeSet<String> = filtered.map(letter).collect();
                let letters = letters.into_iter().map(|letter| Letter {
                    key: letter.clone(),
                    label: letter,
                });
                Menu::Letters(letters.collect())
            }
            _ => {
                let chosen = refine.letter.as_ref();
                let mut items: Vec<Item> = filtered
                    .filter(|item| chosen.is_none_or(|chosen| chosen.key == letter(item)))
                    .cloned()
                    .collect();
                match refine.sort.as_ref().map(|sort| sort.key.as_str()) {
                    Some(ADDED) => items.sort_by_key(|item| Reverse(item.added_at)),
                    Some(RELEASED) => items.sort_by(|a, b| b.released.cmp(&a.released)),
                    _ => {}
                }
                let total = items.len() as i64;
                let rows = items.into_iter().map(Row::Item).collect();
                let copies = list.copies.clone();
                let mut screen = Screen::new(NOBODY, title, source, rows, total);
                screen.copies = copies;
                return self.place(screen);
            }
        };
        self.apply(
            NOBODY,
            Load::Menu {
                title,
                source,
                menu,
            },
        );
    }
}

impl Screen {
    /// Made from a merged list further down, without asking a server.
    fn is_from_everywhere(&self) -> bool {
        self.server == NOBODY && self.source.is_refinement()
    }
}

/// The screen that is asked again for the last of these. "More libraries" is made from home.
pub(super) fn asked_for(stack: &[Screen]) -> Option<&Screen> {
    let mut screens = stack.iter().rev();
    screens.find(|screen| !screen.is_from_everywhere() && screen.source != Source::MoreLibraries)
}

fn sorts_by(item: &Item) -> &str {
    let title = item.sort_title.as_ref().or(item.title.as_ref());
    title.map_or("", String::as_str)
}

fn letter(item: &Item) -> String {
    match sorts_by(item).chars().next() {
        Some(first) if first.is_alphabetic() => first.to_uppercase().collect(),
        _ => "#".into(),
    }
}

async fn whole(server: &Server, source: &Source) -> Result<Vec<Item>> {
    let mut items = Vec::new();
    loop {
        let start = items.len() as i64;
        let page = Page { start, size: CHUNK };
        let page = page_of(server, source, page).await?;
        let (total, last) = (page.total(), page.items.is_empty());
        items.extend(page.items);
        if last || items.len() as i64 >= total {
            return Ok(items);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::all::tests::home_settles;
    use super::super::fixtures::*;
    use super::super::search::tests::{answer, asking, offset, select};
    use super::*;
    use wiremock::matchers::{header, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const LIBRARIES: &str = r#"{"MediaContainer":{"Directory":[
        {"key":"1","title":"Films","type":"movie","agent":"tv.plex.agents.movie"},
        {"key":"2","title":"Home","type":"movie","agent":"tv.plex.agents.none"}]}}"#;
    const FIRST: &str = r#"{"MediaContainer":{"Metadata":[
        {"type":"movie","title":"The Mirror","titleSort":"Mirror","ratingKey":"1"},
        {"type":"movie","title":"Solaris","ratingKey":"2","guid":"plex://movie/s",
         "viewOffset":100}]}}"#;
    const SECOND: &str = r#"{"MediaContainer":{"Metadata":[
        {"type":"movie","title":"alien","ratingKey":"2"},
        {"type":"movie","title":"Solaris","ratingKey":"8","guid":"plex://movie/s",
         "viewOffset":200},
        {"type":"movie","title":"Zodiac","ratingKey":"9"}]}}"#;
    const HOME: &str = r#"{"MediaContainer":{"Metadata":[
        {"type":"movie","title":"Birthday","ratingKey":"7"}]}}"#;
    const MERGED: [&str; 4] = ["alien", "The Mirror", "Solaris", "Zodiac"];

    async fn holding(films: &str) -> MockServer {
        let mock = MockServer::start().await;
        answer(&mock, "/library/sections/all", LIBRARIES).await;
        answer(&mock, "/library/sections/1/all", films).await;
        answer(&mock, "/library/sections/2/all", HOME).await;
        mock
    }

    async fn open(app: &mut App, rx: &mut mpsc::Receiver<Msg>, label: &str) {
        select(app, label);
        press(app, KeyCode::Enter);
        home_settles(app, rx).await;
        assert_eq!(app.stack.len(), 2, "{:?}", app.status);
    }

    #[tokio::test]
    async fn the_films_of_all_servers_are_one_alphabetical_list_with_each_title_once() {
        let (first, second) = (holding(FIRST).await, holding(SECOND).await);
        let (mut app, mut rx) = asking(&[("a", &first), ("b", &second)]).await;
        open(&mut app, &mut rx, "[All Movies]").await;
        assert_eq!(labels(&app), MERGED);
        assert_eq!(app.stack[1].total, 4);
        assert_eq!(app.server_name(), Some("all servers"));
        let Row::Item(shared) = &app.stack[1].rows[2] else {
            panic!("a film");
        };
        assert_eq!(app.sharing(shared), ["name-a", "name-b"]);
        assert_eq!(shared.server, ServerId(0), "the server listed first leads");
    }

    #[tokio::test]
    async fn a_library_larger_than_one_page_is_read_to_its_end() {
        let first = holding(FIRST).await;
        let second = MockServer::start().await;
        answer(&second, "/library/sections/all", LIBRARIES).await;
        for (start, count) in [(0, 500), (500, 500), (1000, 1)] {
            let films: Vec<_> = (start..start + count)
                .map(|n| {
                    serde_json::json!({ "type": "movie", "ratingKey": format!("{n}"),
                        "title": format!("Film {n:04}") })
                })
                .collect();
            let page = serde_json::json!({ "MediaContainer": {
                "size": count, "totalSize": 1001, "Metadata": films } });
            Mock::given(path("/library/sections/1/all"))
                .and(header("X-Plex-Container-Start", start.to_string()))
                .and(header("X-Plex-Container-Size", "500"))
                .respond_with(ResponseTemplate::new(200).set_body_json(page))
                .expect(1)
                .mount(&second)
                .await;
        }
        let (mut app, mut rx) = asking(&[("a", &first), ("b", &second)]).await;
        open(&mut app, &mut rx, "[All Movies]").await;
        let shown = labels(&app);
        assert_eq!(shown.len(), 1003);
        assert_eq!(shown[1000..], ["Film 1000", "The Mirror", "Solaris"]);
    }

    #[tokio::test]
    async fn a_failing_library_is_named_and_keeps_the_rows_it_had() {
        let (first, second) = (holding(FIRST).await, holding(SECOND).await);
        let two = LIBRARIES.replace("agents.none", "agents.movie");
        second.reset().await;
        answer(&second, "/library/sections/all", &two).await;
        answer(&second, "/library/sections/2/all", HOME).await;
        let (mut app, mut rx) = asking(&[("a", &first), ("b", &second)]).await;
        open(&mut app, &mut rx, "[All Movies]").await;
        assert_eq!(labels(&app), ["Birthday", "The Mirror", "Solaris"]);
        assert_eq!(app.stack[1].missing, ["name-b"]);

        answer(&second, "/library/sections/1/all", SECOND).await;
        press(&mut app, KeyCode::Char('r'));
        home_settles(&mut app, &mut rx).await;
        let whole = ["alien", "Birthday", "The Mirror", "Solaris", "Zodiac"];
        assert_eq!(labels(&app), whole);
        assert!(app.stack[1].missing.is_empty());

        second.reset().await;
        answer(&second, "/library/sections/2/all", HOME).await;
        press(&mut app, KeyCode::Char('r'));
        home_settles(&mut app, &mut rx).await;
        assert_eq!(labels(&app), whole, "nothing lost or shown twice");
        assert_eq!(app.stack[1].missing, ["name-b"]);

        answer(&second, "/library/sections/1/all", SECOND).await;
        first.reset().await;
        select(&mut app, "Solaris");
        app.handle(Msg::Refresh(ServerId(1)));
        assert_eq!(labels(&app), whole, "while it is asked");
        press(&mut app, KeyCode::Down);
        home_settles(&mut app, &mut rx).await;
        assert_eq!(labels(&app), whole);
        assert_eq!(app.stack[1].missing, ["name-a"]);
        assert_eq!(
            offset(&app.stack[1], "Solaris"),
            Some(100),
            "the kept copy still leads"
        );
        let selected = app.stack[1].selected().map(Row::label);
        assert_eq!(selected.as_deref(), Some("Zodiac"));

        second.reset().await;
        press(&mut app, KeyCode::Char('r'));
        home_settles(&mut app, &mut rx).await;
        assert_eq!(labels(&app), whole);
        assert_eq!(app.stack[1].missing, ["name-a", "name-b"]);
    }

    #[tokio::test]
    async fn a_mark_that_fails_on_one_copy_gives_every_screen_back_what_it_showed() {
        let (first, second) = (holding(FIRST).await, holding(SECOND).await);
        answer(&first, "/:/scrobble", "").await;
        let (mut app, mut rx) = asking(&[("a", &first), ("b", &second)]).await;
        let source = Source::Section("1".into());
        let rows = item_rows(ServerId(1), page(SECOND).items).collect();
        app.place(Screen::new(ServerId(1), "Films".into(), source, rows, 3));
        app.list_everywhere("All Movies".into(), Source::Everywhere("movie".into()));
        home_settles(&mut app, &mut rx).await;
        select(&mut app, "Solaris");

        press(&mut app, KeyCode::Char('w'));
        assert_eq!(offset(&app.stack[1], "Solaris"), None, "at once");
        settle(&mut app, &mut rx, "the marks", |app| app.marks.is_empty()).await;
        assert_eq!(offset(&app.stack[1], "Solaris"), Some(200));
        assert_eq!(offset(&app.stack[2], "Solaris"), None, "kept on the other");

        home_settles(&mut app, &mut rx).await;
        assert_eq!(labels(&app), MERGED);
        let status = app.status.clone().expect("the mark");
        assert!(status.starts_with("name-b: Solaris: "), "{status}");
    }

    #[tokio::test]
    async fn a_recently_added_heading_opens_all_that_is_behind_the_shelves_by_date() {
        // As from two libraries whose shelves open the same list.
        let shelf = |films: &str| {
            let hub = format!(
                r#"{{"title":"New","key":"/recent","context":"hub.tv.recentlyadded",
                    "Metadata":[{films}]}}"#
            );
            format!(r#"{{"MediaContainer":{{"Hub":[{hub},{hub}]}}}}"#)
        };
        let list = |rows: &str| format!(r#"{{"MediaContainer":{{"Metadata":[{rows}]}}}}"#);
        let season = r#"{"type":"season","parentTitle":"Dark","title":"Season 1",
            "ratingKey":"1","guid":"plex://season/d","addedAt":30}"#;
        let episode = r#"{"type":"episode","grandparentTitle":"Andor","parentIndex":2,"index":3,
            "title":"Harvest","ratingKey":"4","addedAt":40}"#;
        let show = r#"{"type":"show","title":"The Bear","ratingKey":"5","addedAt":20}"#;
        let (first, second) = (MockServer::start().await, MockServer::start().await);
        answer(&first, "/hubs/promoted", &shelf(season)).await;
        answer(&first, "/recent", &list(&format!("{season},{show}"))).await;
        // It fails to answer for the whole server.
        answer(&second, "/library/sections/all", LIBRARIES).await;
        Mock::given(path("/hubs/promoted"))
            .and(query_param("contentDirectoryID", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_string(shelf(episode)))
            .mount(&second)
            .await;
        answer(&second, "/recent", &list(&format!("{episode},{season}"))).await;
        let (mut app, mut rx) = asking(&[("a", &first), ("b", &second)]).await;
        open(&mut app, &mut rx, "# Recently Added TV").await;
        assert_eq!(app.stack[1].title, "Recently Added TV");
        let expected = ["Andor - S02E03 - Harvest", "Dark - Season 1", "The Bear"];
        assert_eq!(labels(&app), expected);
        for menu in ['s', 'F', 'i'] {
            press(&mut app, KeyCode::Char(menu));
        }
        assert_eq!((app.pending, app.stack.len()), (0, 2));
    }

    #[tokio::test]
    async fn the_popular_heading_opens_a_list_that_keeps_its_turns_when_a_server_fails() {
        let films = |titles: &[&str]| {
            let films: Vec<_> = (titles.iter())
                .map(|title| {
                    serde_json::json!({ "type": "movie", "title": title, "ratingKey": title,
                        "guid": format!("plex://movie/{title}") })
                })
                .collect();
            serde_json::json!(films)
        };
        let serving = |titles: &'static [&str]| async move {
            let hubs = serde_json::json!({ "MediaContainer": { "Hub": [{
                "title": "Popular", "hubIdentifier": "home.popular", "key": "/popular",
                "Metadata": films(&titles[..1]) }] } });
            let list = serde_json::json!({ "MediaContainer": { "size": titles.len(),
                "Metadata": films(titles) } });
            let mock = MockServer::start().await;
            answer(&mock, "/hubs/promoted", &hubs.to_string()).await;
            answer(&mock, "/popular", &list.to_string()).await;
            mock
        };
        let first = serving(&["One", "Two", "Both"]).await;
        let second = serving(&["Uno", "Both", "Tres", "Cuatro"]).await;
        let (mut app, mut rx) = asking(&[("a", &first), ("b", &second)]).await;
        open(&mut app, &mut rx, "# Popular in Your Libraries").await;
        let turns = ["One", "Uno", "Two", "Both", "Tres", "Cuatro"];
        assert_eq!(labels(&app), turns);

        first.reset().await;
        press(&mut app, KeyCode::Char('r'));
        home_settles(&mut app, &mut rx).await;
        assert_eq!(labels(&app), turns);
        assert_eq!(app.stack[1].missing, ["name-a"]);
    }

    const DATED: [&str; 2] = [
        r#"{"MediaContainer":{"Metadata":[
            {"type":"movie","title":"The Mirror","titleSort":"Mirror","ratingKey":"1",
             "addedAt":60,"originallyAvailableAt":"1975-03-07"},
            {"type":"movie","title":"Solaris","ratingKey":"2","guid":"plex://movie/s",
             "addedAt":30,"originallyAvailableAt":"1972-03-20","viewOffset":100},
            {"type":"movie","title":"12 Monkeys","ratingKey":"3","viewCount":1,
             "addedAt":20,"originallyAvailableAt":"1995-12-27"}]}}"#,
        r#"{"MediaContainer":{"Metadata":[
            {"type":"movie","title":"alien","ratingKey":"2","addedAt":40},
            {"type":"movie","title":"Solaris","ratingKey":"8","guid":"plex://movie/s",
             "addedAt":70,"viewOffset":200},
            {"type":"movie","title":"Memories","ratingKey":"4",
             "addedAt":50,"originallyAvailableAt":"1995-12-23"}]}}"#,
    ];

    fn choose(app: &mut App, menu: char, choice: &str) {
        press(app, KeyCode::Char(menu));
        select(app, choice);
        press(app, KeyCode::Enter);
        assert_eq!(app.pending, 0, "no server is asked");
    }

    fn title(app: &App) -> &str {
        &app.screen().expect("a screen").title
    }

    #[tokio::test]
    async fn a_merged_list_is_sorted_and_narrowed_without_asking_a_server() {
        let (first, second) = (holding(DATED[0]).await, holding(DATED[1]).await);
        let (mut app, mut rx) = asking(&[("a", &first), ("b", &second)]).await;
        open(&mut app, &mut rx, "[All Movies]").await;
        let plain = ["12 Monkeys", "alien", "Memories", "The Mirror", "Solaris"];
        assert_eq!(labels(&app), plain);

        press(&mut app, KeyCode::Char('s'));
        assert_eq!(labels(&app), ["* Title", "Date Added", "Release Date"]);
        press(&mut app, KeyCode::Esc);
        choose(&mut app, 's', "Date Added");
        let added = ["The Mirror", "Memories", "alien", "Solaris", "12 Monkeys"];
        assert_eq!(labels(&app), added);
        choose(&mut app, 's', "Release Date");
        let released = ["12 Monkeys", "Memories", "The Mirror", "Solaris", "alien"];
        assert_eq!(labels(&app), released, "one without a date is last");
        choose(&mut app, 's', "Title");
        assert_eq!(
            (labels(&app), app.stack.len()),
            (plain.map(String::from).into(), 2)
        );

        press(&mut app, KeyCode::Char('i'));
        assert_eq!(labels(&app), ["* From the top", "#", "A", "M", "S"]);
        press(&mut app, KeyCode::Esc);
        choose(&mut app, 'i', "#");
        assert_eq!(labels(&app), ["12 Monkeys"]);

        choose(&mut app, 'F', "Unwatched");
        assert!(labels(&app).is_empty());
        press(&mut app, KeyCode::Char('i'));
        assert_eq!(labels(&app), ["From the top", "A", "M", "S"]);
        select(&mut app, "M");
        press(&mut app, KeyCode::Enter);
        assert_eq!(labels(&app), ["Memories", "The Mirror"]);
        choose(&mut app, 's', "Date Added");
        assert_eq!(labels(&app), ["The Mirror", "Memories"]);
        assert_eq!(title(&app), "All Movies · M · Unwatched by Date Added");
        choose(&mut app, 'i', "From the top");
        assert_eq!(labels(&app), added[..4]);

        press(&mut app, KeyCode::Esc);
        assert_eq!(
            (labels(&app), app.stack.len()),
            (plain.map(String::from).into(), 2)
        );
    }

    #[tokio::test]
    async fn a_mark_and_news_change_a_narrowed_list_and_the_one_below_it() {
        let (first, second) = (holding(DATED[0]).await, holding(DATED[1]).await);
        let (mut app, mut rx) = asking(&[("a", &first), ("b", &second)]).await;
        let films = item_rows(ServerId(1), page(DATED[1]).items).collect();
        let source = Source::Section("1".into());
        app.place(Screen::new(ServerId(1), "Films".into(), source, films, 3));
        app.list_everywhere("All Movies".into(), Source::Everywhere("movie".into()));
        home_settles(&mut app, &mut rx).await;
        choose(&mut app, 'F', "Unwatched");
        choose(&mut app, 's', "Date Added");
        let shown = ["The Mirror", "Memories", "alien", "Solaris"];
        assert_eq!(labels(&app), shown);

        select(&mut app, "Solaris");
        press(&mut app, KeyCode::Char('w'));
        for screen in &app.stack[1..] {
            assert_eq!(offset(screen, "Solaris"), None, "at once");
        }
        settle(&mut app, &mut rx, "the marks", |app| app.marks.is_empty()).await;
        let offsets = [1, 2, 3].map(|at: usize| offset(&app.stack[at], "Solaris"));
        assert_eq!(offsets, [Some(200), Some(100), Some(100)], "each its own");

        let seen = |films: &str| films.replace("\"viewOffset\"", "\"viewCount\"");
        for (mock, films) in [(&first, DATED[0]), (&second, DATED[1])] {
            mock.reset().await;
            answer(mock, "/library/sections/all", LIBRARIES).await;
            answer(mock, "/library/sections/1/all", &seen(films)).await;
            answer(mock, "/:/scrobble", "").await;
        }
        press(&mut app, KeyCode::Char('w'));
        settle(&mut app, &mut rx, "the marks", |app| app.marks.is_empty()).await;
        assert_eq!(app.pending, 7, "the list once, and home of both servers");
        home_settles(&mut app, &mut rx).await;
        assert_eq!(labels(&app), shown[..3], "it is watched now");

        select(&mut app, "Memories");
        press(&mut app, KeyCode::Char('i'));
        second.reset().await;
        let more = DATED[1].replace("Solaris", "Zodiac").replace("/s", "/z");
        answer(&second, "/library/sections/1/all", &more).await;
        app.handle(Msg::Refresh(ServerId(1)));
        home_settles(&mut app, &mut rx).await;
        assert_eq!(labels(&app), ["* From the top", "A", "M", "Z"]);
        press(&mut app, KeyCode::Esc);
        assert_eq!(labels(&app), ["Zodiac", "The Mirror", "Memories", "alien"]);
        let selected = app.stack[3].selected().map(Row::label);
        assert_eq!(selected.as_deref(), Some("Memories"));
        assert_eq!(title(&app), "All Movies · Unwatched by Date Added");
        press(&mut app, KeyCode::Esc);
        assert!(labels(&app).contains(&"Zodiac".into()));
    }

    #[tokio::test]
    async fn news_from_a_missing_server_asks_a_narrowed_list_again() {
        let (first, second) = (holding(DATED[0]).await, holding(DATED[1]).await);
        let (mut app, mut rx) = asking(&[("a", &first), ("b", &second)]).await;
        second.reset().await;
        open(&mut app, &mut rx, "[All Movies]").await;
        choose(&mut app, 'i', "M");
        assert_eq!(labels(&app), ["The Mirror"]);
        let backend = ratatui::backend::TestBackend::new(100, 30);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| crate::ui::draw::draw(frame, &mut app))
            .unwrap();
        let drawn = terminal.backend().to_string();
        assert!(drawn.contains("without name-b"), "{drawn}");

        answer(&second, "/library/sections/1/all", DATED[1]).await;
        app.handle(Msg::Refresh(ServerId(1)));
        home_settles(&mut app, &mut rx).await;
        assert_eq!(labels(&app), ["Memories", "The Mirror"]);
        assert!(app.stack[1].missing.is_empty());
    }

    #[tokio::test]
    async fn a_mark_from_a_search_reaches_the_narrowed_list_and_the_menu_below() {
        let (first, second) = (holding(DATED[0]).await, holding(DATED[1]).await);
        let (mut app, mut rx) = asking(&[("a", &first), ("b", &second)]).await;
        open(&mut app, &mut rx, "[All Movies]").await;
        choose(&mut app, 'F', "Unwatched");
        select(&mut app, "Memories");
        press(&mut app, KeyCode::Char('i'));
        assert_eq!(labels(&app), ["* From the top", "A", "M", "S"]);
        select(&mut app, "M");

        for (mock, films, id) in [(&first, DATED[0], "2"), (&second, DATED[1], "8")] {
            let found = format!(
                r#"{{"MediaContainer":{{"Hub":[{{"title":"Movies","Metadata":[
                    {{"type":"movie","title":"Sun","ratingKey":"9{id}"}},
                    {{"type":"movie","title":"Solaris","ratingKey":"{id}",
                      "guid":"plex://movie/s"}}]}}]}}}}"#
            );
            mock.reset().await;
            answer(mock, "/hubs/search", &found).await;
            answer(mock, "/:/scrobble", "").await;
            let seen = films.replace("\"viewOffset\"", "\"viewCount\"");
            Mock::given(path("/library/sections/1/all"))
                .respond_with(ResponseTemplate::new(200).set_body_string(seen))
                .expect(1)
                .mount(mock)
                .await;
        }
        press(&mut app, KeyCode::Char('f'));
        type_in(&mut app, "s");
        press(&mut app, KeyCode::Enter);
        home_settles(&mut app, &mut rx).await;
        let found = labels(&app);
        select(&mut app, "Solaris");
        press(&mut app, KeyCode::Char('w'));
        settle(&mut app, &mut rx, "the marks", |app| app.marks.is_empty()).await;
        home_settles(&mut app, &mut rx).await;
        assert_eq!((labels(&app), app.stack.len()), (found, 5));
        let selected = |app: &App| app.screen()?.selected().map(Row::label);
        assert_eq!(selected(&app).as_deref(), Some("Solaris"));

        press(&mut app, KeyCode::Esc);
        assert_eq!(labels(&app), ["* From the top", "A", "M"]);
        assert_eq!(selected(&app).as_deref(), Some("M"));
        press(&mut app, KeyCode::Esc);
        assert_eq!(labels(&app), ["alien", "Memories", "The Mirror"]);
        assert_eq!(selected(&app).as_deref(), Some("Memories"));
    }

    #[tokio::test]
    async fn a_mark_that_fails_brings_the_film_back_to_a_list_made_meanwhile() {
        let (first, second) = (holding(DATED[0]).await, holding(DATED[1]).await);
        let (mut app, mut rx) = asking(&[("a", &first), ("b", &second)]).await;
        open(&mut app, &mut rx, "[All Movies]").await;
        choose(&mut app, 'F', "Unwatched");
        select(&mut app, "Solaris");
        press(&mut app, KeyCode::Char('w'));
        choose(&mut app, 's', "Date Added");
        assert_eq!(labels(&app), ["The Mirror", "Memories", "alien"]);
        select(&mut app, "Memories");

        settle(&mut app, &mut rx, "the marks", |app| app.marks.is_empty()).await;
        assert_eq!(app.pending, 0, "no server is asked");
        let whole = ["The Mirror", "Memories", "alien", "Solaris"];
        assert_eq!(labels(&app), whole);
        assert_eq!(offset(&app.stack[2], "Solaris"), Some(100));
        let selected = app.stack[2].selected().map(Row::label);
        assert_eq!(selected.as_deref(), Some("Memories"));
        let status = app.status.clone().expect("the failure");
        assert!(status.starts_with("marking failed on "), "{status}");
    }
}
