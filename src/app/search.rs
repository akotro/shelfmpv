use super::*;
use std::time::Duration;

const PATIENCE: Duration = Duration::from_secs(5);

impl App {
    pub(super) fn search(&mut self, query: String) {
        if self.all_plex.is_none() {
            let title = format!("Search: {query}");
            return self.open(self.primary(), title, Source::Search(query));
        }
        self.clear_to_open();
        let mut asked = JoinSet::new();
        for (id, known) in self.servers.iter().enumerate() {
            let Some(server) = known.server.clone() else {
                continue;
            };
            let query = query.clone();
            asked.spawn(async move {
                let answer = match tokio::time::timeout(PATIENCE, server.search(&query)).await {
                    Ok(answer) => answer,
                    Err(_) => Err(anyhow!("no answer in {} s", PATIENCE.as_secs())),
                };
                (ServerId(id), answer)
            });
        }
        if asked.is_empty() {
            self.status = Some("no server is connected".into());
            return;
        }
        self.run(NOBODY, None, async move {
            let mut answers = asked.join_all().await;
            answers.sort_by_key(|(id, _)| id.0);
            Ok(Load::Found { query, answers })
        });
    }

    pub(super) fn found(&mut self, query: String, answers: PerServer<Result<Vec<Shelf>>>) {
        let source = Source::Search(query.clone());
        let Some((arrived, missing)) = self.arrived("search", &source, answers) else {
            return;
        };
        let found: Vec<Shelf> = (arrived.into_iter())
            .flat_map(|(id, shelves)| {
                shelves.into_iter().map(move |shelf| Shelf {
                    items: owned_by(id, shelf.items).collect(),
                    ..shelf
                })
            })
            .collect();
        let copies = found.iter().flat_map(|shelf| shelf.items.clone()).collect();
        let rows: Vec<Row> = (merged(found).into_iter())
            .flat_map(|shelf| {
                let title = shelf.title.as_deref().unwrap_or("Results");
                let items = shelf.items.into_iter().map(Row::Item).collect();
                under(title, None, None, items)
            })
            .collect();
        let total = rows.len() as i64;
        let title = format!("Search: {query}");
        let mut screen = Screen::new(NOBODY, title, source, rows, total);
        screen.copies = copies;
        screen.missing = self.names_of(&missing);
        self.place(screen);
    }

    /// What was answered, and the servers with an answer missing. Nothing if all are, which is
    /// said on the screen that was asked again, or else on the status line.
    pub(super) fn arrived<T>(
        &mut self,
        what: &str,
        source: &Source,
        answers: PerServer<Result<T>>,
    ) -> Option<(PerServer<T>, Vec<ServerId>)> {
        let mut arrived = Vec::new();
        let (mut missing, mut errors) = (Vec::new(), Vec::new());
        let mut unconnected = false;
        for (id, answer) in answers {
            match answer {
                Ok(answer) => arrived.push((id, answer)),
                Err(error) => {
                    let name = self.name_of(id).unwrap_or_default();
                    tracing::warn!("{what} on {name}: {error:#}");
                    missing.push(id);
                    unconnected |= is_unconnected(&error);
                    errors.push(brief(&error));
                }
            }
        }
        missing.dedup();
        if !arrived.is_empty() || missing.is_empty() {
            return Some((arrived, missing));
        }
        let names = self.names_of(&missing);
        if let Some(old) = (self.stack.iter_mut()).find(|old| Some(old.id) == self.again) {
            old.missing = names;
        } else {
            let (names, errors) = (names.join(", "), errors.join(", "));
            self.status = Some(format!("{what} failed on {names} - {errors}"));
            if unconnected {
                self.offer_retry(NOBODY, source.clone(), false);
            }
        }
        None
    }

    pub(super) fn names_of(&self, servers: &[ServerId]) -> Vec<String> {
        let names = servers.iter().filter_map(|id| self.name_of(*id));
        names.map(String::from).collect()
    }
}

/// One shelf per type of result, in the order they are first met.
fn merged(shelves: Vec<Shelf>) -> Vec<Shelf> {
    let kind = |shelf: &Shelf| shelf.items.first().and_then(|item| item.kind.clone());
    let mut merged: Vec<Shelf> = Vec::new();
    for shelf in shelves.into_iter().filter(|shelf| !shelf.items.is_empty()) {
        match merged.iter_mut().find(|first| kind(first) == kind(&shelf)) {
            Some(first) => first.items.extend(shelf.items),
            None => merged.push(shelf),
        }
    }
    for shelf in &mut merged {
        let score = |item: &Item| item.score.unwrap_or(f64::NEG_INFINITY);
        (shelf.items).sort_by(|a, b| score(b).total_cmp(&score(a)));
        shelf.items = fold(std::mem::take(&mut shelf.items));
    }
    merged
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::all::tests::{choosing_all, home_settles, joined};
    use super::super::fixtures::*;
    use super::*;
    use wiremock::matchers::{any, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const FIRST: &str = r#"{"MediaContainer":{"Hub":[
        {"title":"Shows","Metadata":[
            {"type":"show","title":"Solar","ratingKey":"1","score":"0.2"}]},
        {"title":"Artists","Metadata":[]},
        {"title":"Movies","Metadata":[
            {"type":"movie","title":"Unscored","ratingKey":"2"},
            {"type":"movie","title":"Solaris","ratingKey":"3","guid":"plex://movie/s",
             "score":"0.9","viewOffset":100},
            {"type":"movie","title":"Sun","ratingKey":"4","score":"0.10"}]}]}}"#;
    const SECOND: &str = r#"{"MediaContainer":{"Hub":[
        {"title":"Episodes","Metadata":[
            {"type":"episode","title":"Pilot","ratingKey":"7","score":"1"}]},
        {"title":"Films","Metadata":[
            {"type":"movie","title":"Solaris","ratingKey":"8","guid":"plex://movie/s",
             "score":"0.9","viewOffset":200},
            {"type":"movie","title":"Sunshine","ratingKey":"9","score":"0.5"}]},
        {"title":"Shows","Metadata":[
            {"type":"show","title":"Sol","ratingKey":"1","score":"0.7"}]}]}}"#;

    async fn finding(found: &str) -> MockServer {
        let mock = MockServer::start().await;
        answer(&mock, "/hubs/search", found).await;
        mock
    }

    pub(in crate::app) async fn answer(mock: &MockServer, at: &str, body: &str) {
        Mock::given(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(mock)
            .await;
    }

    pub(in crate::app) async fn asking(
        servers: &[(&str, &MockServer)],
    ) -> (App, mpsc::Receiver<Msg>) {
        let (mut app, mut rx) = choosing_all(&["a", "b", "c"]);
        for (id, mock) in servers {
            app.handle(joined(0, id, &mock.uri()));
            home_settles(&mut app, &mut rx).await;
        }
        (app, rx)
    }

    async fn search(app: &mut App, rx: &mut mpsc::Receiver<Msg>) {
        press(app, KeyCode::Char('f'));
        type_in(app, "sol");
        press(app, KeyCode::Enter);
        home_settles(app, rx).await;
    }

    pub(in crate::app) fn select(app: &mut App, label: &str) {
        let at = labels(app).iter().position(|shown| shown == label);
        let screen = app.stack.last_mut().expect("a screen");
        screen.select_near(at.expect("on screen"));
    }

    pub(in crate::app) fn offset(screen: &Screen, title: &str) -> Option<i64> {
        let mut rows = screen.rows.iter();
        rows.find_map(|row| match row {
            Row::Item(item) if item.title.as_deref() == Some(title) => Some(item.offset_ms),
            _ => None,
        })
        .expect("on screen")
    }

    #[tokio::test]
    async fn results_of_every_server_are_one_list_by_score_with_each_title_once() {
        let (first, second) = (finding(FIRST).await, finding(SECOND).await);
        answer(&second, "/library/metadata/1/children", FIRST).await;
        let (mut app, mut rx) = asking(&[("a", &first), ("b", &second)]).await;
        search(&mut app, &mut rx).await;
        let expected = [
            "# Shows",
            "Sol",
            "Solar",
            "# Movies",
            "Solaris",
            "Sunshine",
            "Sun",
            "Unscored",
            "# Episodes",
            "Unknown - S00E00 - Pilot",
        ];
        assert_eq!(labels(&app), expected);
        assert_eq!(app.server_name(), Some("all servers"));
        assert_eq!(app.status, None);

        type_in(&mut app, "/sola");
        press(&mut app, KeyCode::Enter);
        select(&mut app, "Solaris");
        press(&mut app, KeyCode::Char('r'));
        home_settles(&mut app, &mut rx).await;
        assert_eq!(app.stack.len(), 2, "refreshed in place");
        assert_eq!(labels(&app), ["# Shows", "Solar", "# Movies", "Solaris"]);
        let Some(Row::Item(film)) = app.stack[1].selected() else {
            panic!("a film");
        };
        assert_eq!(app.sharing(film), ["name-a", "name-b"]);

        press(&mut app, KeyCode::Esc);
        select(&mut app, "Sol");
        press(&mut app, KeyCode::Enter);
        home_settles(&mut app, &mut rx).await;
        assert_eq!(app.stack.len(), 3);
        assert_eq!(app.server_name(), Some("name-b"));
    }

    #[tokio::test]
    async fn a_slow_server_is_named_and_the_rest_is_shown_without_the_primary() {
        let (second, slow) = (finding(SECOND).await, MockServer::start().await);
        Mock::given(path("/hubs/search"))
            .respond_with(ResponseTemplate::new(200).set_delay(PATIENCE * 6))
            .mount(&slow)
            .await;
        let (mut app, mut rx) = asking(&[("b", &second), ("c", &slow)]).await;
        press(&mut app, KeyCode::Char('f'));
        type_in(&mut app, "sol");
        press(&mut app, KeyCode::Enter);
        // Longer than `settle` waits.
        let found = rx.recv().await.expect("an answer");
        app.handle(found);
        assert_eq!(
            labels(&app)[..2],
            ["# Episodes", "Unknown - S00E00 - Pilot"]
        );
        assert_eq!(app.stack[1].missing, ["name-c"]);
        assert_eq!(app.status, None);
    }

    #[tokio::test]
    async fn a_search_that_fails_everywhere_is_an_error_and_shows_nothing_new() {
        let (first, second) = (finding(FIRST).await, finding(SECOND).await);
        let (mut app, mut rx) = asking(&[("a", &first), ("b", &second)]).await;
        search(&mut app, &mut rx).await;
        let whole = labels(&app);
        first.reset().await;
        second.reset().await;

        press(&mut app, KeyCode::Char('r'));
        press(&mut app, KeyCode::Char('r'));
        home_settles(&mut app, &mut rx).await;
        assert_eq!(labels(&app), whole);
        assert_eq!(app.stack[1].missing, ["name-a", "name-b"]);
        assert_eq!(app.status, None);

        press(&mut app, KeyCode::Esc);
        search(&mut app, &mut rx).await;
        assert_eq!(app.stack.len(), 1);
        let status = app.status.clone().expect("an error");
        assert!(status.starts_with("search failed on name-a, name-b - HTTP"));
    }

    #[tokio::test]
    async fn every_server_missing_from_the_results_is_named_whatever_else_the_header_holds() {
        let (mut app, _rx) = choosing_all(&["a", "b", "c"]);
        app.servers[0].name = Some("Home Plex".into());
        app.servers[1].name = Some("Plex".into());
        app.handle(Msg::Loaded(Box::new(library_load())));
        app.stack[0].title = "Recently Added in Movies · Home Plex".into();
        let warning = "slow".to_string();
        (app.logs).record(crate::logging::Record::said(
            tracing::Level::WARN,
            "",
            warning,
        ));
        let error = format!("GET /hubs/search?query={}", "sol".repeat(40));
        let answers = vec![
            (ServerId(0), Err(anyhow!(error.clone()))),
            (ServerId(1), Err(anyhow!(error))),
            (ServerId(2), Ok(shelves(FIRST))),
        ];
        let query = "sol".into();
        app.handle(Msg::Loaded(Box::new(Load::Found { query, answers })));

        let backend = ratatui::backend::TestBackend::new(100, 30);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| crate::ui::draw::draw(frame, &mut app))
            .unwrap();
        let drawn = terminal.backend().to_string();
        assert!(drawn.contains("Solaris"), "{drawn}");
        let header = drawn.lines().next().expect("a header");
        assert!(header.contains("⚠ 1 L"), "{header}");
        let named = "all servers without Home Plex, Plex (plex)";
        assert!(header.contains(named), "{header}");
    }

    #[tokio::test]
    async fn a_mark_from_a_search_leaves_what_is_playing_at_its_live_position() {
        let (first, second) = (finding(FIRST).await, finding(SECOND).await);
        answer(&first, "/:/scrobble", "").await;
        let (mut app, mut rx) = asking(&[("a", &first), ("b", &second)]).await;
        let live = r#"{"MediaContainer":{"Metadata":[
            {"type":"movie","title":"Solaris","ratingKey":"8","viewOffset":900,
             "Player":{"state":"playing"}}]}}"#;
        let sessions = item_rows(ServerId(1), page(live).items).collect();
        let title = "Now Playing".into();
        app.place(Screen::new(
            ServerId(1),
            title,
            Source::Sessions,
            sessions,
            1,
        ));
        search(&mut app, &mut rx).await;
        select(&mut app, "Solaris");

        press(&mut app, KeyCode::Char('w'));
        assert_eq!(offset(&app.stack[2], "Solaris"), None);
        assert_eq!(offset(&app.stack[1], "Solaris"), Some(900), "at once");
        settle(&mut app, &mut rx, "the marks", |app| app.marks.is_empty()).await;
        assert_eq!(
            offset(&app.stack[1], "Solaris"),
            Some(900),
            "after it failed"
        );
    }

    #[tokio::test]
    async fn a_mark_that_fails_on_one_copy_gives_every_screen_back_what_it_showed() {
        let (first, second) = (finding(FIRST).await, finding(SECOND).await);
        answer(&first, "/:/scrobble", "").await;
        let (mut app, mut rx) = asking(&[("a", &first), ("b", &second)]).await;
        let copy = r#"{"MediaContainer":{"Metadata":[
            {"type":"movie","title":"Solaris","ratingKey":"8","viewOffset":200}]}}"#;
        let library = item_rows(ServerId(1), page(copy).items).collect();
        let source = Source::Section("1".into());
        app.place(Screen::new(ServerId(1), "Films".into(), source, library, 1));
        search(&mut app, &mut rx).await;
        select(&mut app, "Solaris");

        press(&mut app, KeyCode::Char('w'));
        assert_eq!(offset(&app.stack[1], "Solaris"), None, "at once");
        settle(&mut app, &mut rx, "the marks", |app| app.marks.is_empty()).await;
        assert_eq!(offset(&app.stack[1], "Solaris"), Some(200));
        assert_eq!(offset(&app.stack[2], "Solaris"), None, "kept on the other");

        // Home fails on both, which must not hide the mark.
        home_settles(&mut app, &mut rx).await;
        let status = app.status.clone().expect("a failure");
        assert!(status.starts_with("name-b: Solaris: "), "{status}");

        second.reset().await;
        press(&mut app, KeyCode::Char('w'));
        settle(&mut app, &mut rx, "the marks", |app| app.marks.is_empty()).await;
        home_settles(&mut app, &mut rx).await;
        let status = app.status.clone().expect("the mark");
        assert!(status.starts_with("name-b: Solaris: "), "{status}");
        assert_eq!(app.stack[2].missing, ["name-b"]);
    }

    #[tokio::test]
    async fn a_mark_that_fails_everywhere_names_both_and_outlives_news_from_one() {
        let (first, second) = (finding(FIRST).await, finding(SECOND).await);
        let (mut app, mut rx) = asking(&[("a", &first), ("b", &second)]).await;
        search(&mut app, &mut rx).await;
        select(&mut app, "Solaris");
        press(&mut app, KeyCode::Char('w'));
        settle(&mut app, &mut rx, "the marks", |app| app.marks.is_empty()).await;
        app.handle(Msg::Refresh(ServerId(0)));
        let status = app.status.clone().expect("a failure");
        let names = status.split(" - ").next().expect("the names");
        assert!(names.starts_with("marking failed on "), "{status}");
        assert!(names.contains("name-a") && names.contains("name-b"));
    }

    #[tokio::test]
    async fn news_asks_a_search_again_and_keeps_only_failures_that_still_hold() {
        async fn whole(mock: &MockServer, found: &str) {
            answer(mock, "/hubs/search", found).await;
            Mock::given(any())
                .respond_with(ResponseTemplate::new(200).set_body_string(NOTHING))
                .with_priority(9)
                .mount(mock)
                .await;
        }
        const NOTHING: &str = r#"{"MediaContainer":{}}"#;
        let (first, second) = (MockServer::start().await, MockServer::start().await);
        whole(&first, FIRST).await;
        whole(&second, SECOND).await;
        let (a, b) = (ServerId(0), ServerId(1));
        let (mut app, mut rx) = asking(&[("a", &first), ("b", &second)]).await;
        search(&mut app, &mut rx).await;
        select(&mut app, "Unknown - S00E00 - Pilot");
        let mark = "name-a: Solaris: gone";
        app.status = Some(mark.into());

        for _ in 0..2 {
            app.handle(Msg::Refresh(b));
            assert_eq!(app.pending, 4, "the search, and home of one server");
            home_settles(&mut app, &mut rx).await;
            assert_eq!(app.status.as_deref(), Some(mark));
            assert!(app.stack[1].missing.is_empty());

            first.reset().await;
            app.handle(Msg::Refresh(b));
            home_settles(&mut app, &mut rx).await;
            assert_eq!(app.status.as_deref(), Some(mark));
            assert_eq!(app.stack[1].missing, ["name-a"]);
            whole(&first, FIRST).await;
        }

        app.handle(Msg::Refresh(a));
        assert_eq!(app.status, None);
        assert_eq!(app.stack[1].missing, ["name-a"], "its results still are");
        home_settles(&mut app, &mut rx).await;
        assert!(
            app.stack[1].missing.is_empty(),
            "though it had no rows here"
        );

        assert_eq!(app.stack.len(), 2);
        let selected = app.stack[1].selected().map(Row::label);
        assert_eq!(selected.as_deref(), Some("Unknown - S00E00 - Pilot"));
    }

    #[tokio::test]
    async fn a_failed_mark_of_a_copy_that_does_not_lead_gives_the_result_back_its_own() {
        let (first, second) = (finding(FIRST).await, finding(SECOND).await);
        let (mut app, mut rx) = asking(&[("a", &first), ("b", &second)]).await;
        search(&mut app, &mut rx).await;
        let copy = r#"{"MediaContainer":{"Metadata":[
            {"type":"movie","title":"Solaris","ratingKey":"8","viewOffset":200}]}}"#;
        let source = Source::Children("5".into());
        let rows = item_rows(ServerId(1), page(copy).items).collect();
        app.place(Screen::new(ServerId(1), "Set".into(), source, rows, 1));

        press(&mut app, KeyCode::Char('w'));
        assert_eq!(offset(&app.stack[1], "Solaris"), None, "at once");
        settle(&mut app, &mut rx, "the mark", |app| app.marks.is_empty()).await;
        assert_eq!(offset(&app.stack[1], "Solaris"), Some(100));
        assert_eq!(offset(&app.stack[2], "Solaris"), Some(200));
    }
}
