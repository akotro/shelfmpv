use super::*;
use std::cmp::Reverse;
use std::collections::HashSet;

const CHUNK: i64 = 500;

impl App {
    /// The libraries or shelves behind one of these lists, in the order of the servers.
    pub(super) fn parts(&self, source: &Source) -> PerServer<Source> {
        let mut parts = Vec::new();
        for (id, known) in self.servers.iter().enumerate() {
            let home = &known.home;
            match source {
                Source::Everywhere(kind) => {
                    let libraries = (home.libraries.iter())
                        .filter(|library| library.kind == *kind && !library.home_videos);
                    parts.extend(
                        libraries
                            .map(|library| (ServerId(id), Source::Section(library.id.clone()))),
                    );
                }
                Source::AddedEverywhere(name) => {
                    let shelves = (home.shelves.iter())
                        .filter(|shelf| shelf.is_called(name) && !self.hides(shelf));
                    let keys = shelves.filter_map(|shelf| shelf.key.clone());
                    parts.extend(keys.map(|key| (ServerId(id), Source::Listing(key))));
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
        self.run(NOBODY, async move {
            let mut answers = Vec::new();
            for (id, answer) in asked {
                answers.push((id, answer.await?.map_err(|e| format!("{e:#}"))));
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
        answers: PerServer<Result<Vec<Item>, String>>,
    ) {
        let Some((arrived, missing)) = self.arrived("listing", answers) else {
            return;
        };
        let mut copies: Vec<Item> = (arrived.into_iter())
            .flat_map(|(id, items)| owned_by(id, items))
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

        let mut items = fold(copies.iter().cloned());
        match source {
            Source::AddedEverywhere(_) => items.sort_by_key(|item| Reverse(item.added_at)),
            _ => items.sort_by_cached_key(|item| {
                let title = item.sort_title.as_ref().or(item.title.as_ref());
                title.map(|title| title.to_lowercase())
            }),
        }
        let total = items.len() as i64;
        let rows = items.into_iter().map(Row::Item).collect();
        let mut screen = Screen::new(NOBODY, title, source, rows, total);
        screen.copies = copies;
        screen.missing = self.names_of(&missing);
        self.place(screen);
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
    use wiremock::matchers::{header, path};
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

        press(&mut app, KeyCode::Char('s'));
        assert_eq!((app.pending, app.stack.len()), (0, 2));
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
        answer(&second, "/hubs/promoted", &shelf(episode)).await;
        answer(&second, "/recent", &list(&format!("{episode},{season}"))).await;
        let (mut app, mut rx) = asking(&[("a", &first), ("b", &second)]).await;
        open(&mut app, &mut rx, "# Recently Added TV").await;
        assert_eq!(app.stack[1].title, "Recently Added TV");
        let expected = ["Andor - S02E03 - Harvest", "Dark - Season 1", "The Bear"];
        assert_eq!(labels(&app), expected);
    }
}
