use super::*;

impl App {
    pub(super) fn refine(&self) -> Option<(ServerId, Refine)> {
        let screen = self.stack.last()?;
        let refine = match &screen.source {
            Source::Section(section) | Source::Everywhere(section) => {
                Refine::new(section.clone(), screen.title.clone())
            }
            Source::Refined(refine)
            | Source::Sorts(refine)
            | Source::Filters(refine)
            | Source::Letters(refine)
            | Source::Values { refine, .. } => refine.clone(),
            _ => return None,
        };
        Some((screen.server, refine))
    }

    pub(super) fn open_sorts(&mut self) {
        let Some((server, refine)) = self.refine() else {
            return;
        };
        self.open(
            server,
            format!("Sort {}", refine.library),
            Source::Sorts(refine),
        );
    }

    pub(super) fn open_filters(&mut self) {
        let Some((server, refine)) = self.refine() else {
            return;
        };
        self.open(
            server,
            format!("Filter {}", refine.library),
            Source::Filters(refine),
        );
    }

    pub(super) fn open_letters(&mut self) {
        let Some((server, refine)) = self.refine() else {
            return;
        };
        self.open(
            server,
            format!("{} by letter", refine.library),
            Source::Letters(refine),
        );
    }

    pub(super) fn pick(&mut self, pick: Pick, title: String) {
        let Some((server, mut refine)) = self.refine() else {
            return;
        };
        match pick {
            Pick::Quality(_) => (),
            Pick::Sort(sort) => {
                refine.sort = Some(sort);
                self.show(server, refine);
            }
            Pick::Value { param, value } => {
                refine.filter = Some(Narrowing {
                    param,
                    value,
                    label: title,
                });
                self.show(server, refine);
            }
            Pick::Facet { param, key } => {
                self.open(server, title, Source::Values { refine, param, key });
            }
            Pick::Letter(letter) => {
                refine.letter = Some(letter);
                self.show(server, refine);
            }
            Pick::ClearSort => {
                refine.sort = None;
                self.show(server, refine);
            }
            Pick::ClearFilter => {
                refine.filter = None;
                self.show(server, refine);
            }
            Pick::ClearLetter => {
                refine.letter = None;
                self.show(server, refine);
            }
        }
    }

    pub(super) fn show(&mut self, server: ServerId, refine: Refine) {
        while self.stack.len() > 1
            && self
                .stack
                .last()
                .is_some_and(|screen| screen.source.is_refinement())
        {
            self.stack.pop();
        }
        if refine.sort.is_none() && refine.filter.is_none() && refine.letter.is_none() {
            self.status = None;
            return;
        }
        self.open(server, refine.title(), Source::Refined(refine));
    }
}

pub(super) fn sort_rows(plain: &str, sorts: Vec<Sort>, refine: &Refine) -> Vec<Row> {
    let mut rows = vec![Row::Choice {
        pick: Pick::ClearSort,
        title: plain.into(),
        current: refine.sort.is_none(),
    }];
    rows.extend(sorts.into_iter().map(|sort| {
        Row::Choice {
            current: refine
                .sort
                .as_ref()
                .is_some_and(|in_force| *in_force == sort),
            title: sort.label.clone(),
            pick: Pick::Sort(sort),
        }
    }));
    rows
}

pub(super) fn filter_rows(facets: Vec<Facet>, refine: &Refine) -> Vec<Row> {
    let mut rows = vec![Row::Choice {
        pick: Pick::ClearFilter,
        title: "Everything".into(),
        current: refine.filter.is_none(),
    }];
    rows.extend(facets.into_iter().map(|facet| {
        let current = refine
            .filter
            .as_ref()
            .is_some_and(|filter| filter.param == facet.param);
        let pick = match facet.values {
            Some(key) => Pick::Facet {
                param: facet.param,
                key,
            },
            None => Pick::Value {
                param: facet.param,
                value: "1".into(),
            },
        };
        Row::Choice {
            pick,
            title: facet.label,
            current,
        }
    }));
    rows
}

pub(super) fn letter_rows(letters: Vec<Letter>, refine: &Refine) -> Vec<Row> {
    let mut rows = vec![Row::Choice {
        pick: Pick::ClearLetter,
        title: "From the top".into(),
        current: refine.letter.is_none(),
    }];
    rows.extend(letters.into_iter().map(|letter| {
        Row::Choice {
            current: refine
                .letter
                .as_ref()
                .is_some_and(|in_force| in_force.key == letter.key),
            title: letter.label.clone(),
            pick: Pick::Letter(letter),
        }
    }));
    rows
}

pub(super) fn value_rows(choices: Vec<Choice>, refine: &Refine, param: &str) -> Vec<Row> {
    choices
        .into_iter()
        .map(|choice| Row::Choice {
            current: refine
                .filter
                .as_ref()
                .is_some_and(|filter| filter.param == param && filter.value == choice.value),
            title: choice.label,
            pick: Pick::Value {
                param: param.to_string(),
                value: choice.value,
            },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::fixtures::*;
    use super::*;
    use wiremock::matchers::{header, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn movies_refine() -> Refine {
        Refine::new("1".into(), "Movies".into())
    }

    fn sorts_load(refine: Refine) -> Load {
        Load::Menu {
            title: format!("Sort {}", refine.library),
            source: Source::Sorts(refine),
            menu: Menu::Sorts(
                container(
                    r#"{"MediaContainer":{"Directory":[
                    {"key":"titleSort","title":"Title","defaultDirection":"asc",
                     "descKey":"titleSort:desc"},
                    {"key":"addedAt","title":"Date Added","defaultDirection":"desc",
                     "descKey":"addedAt:desc"}
                ]}}"#,
                )
                .sorts(),
            ),
        }
    }

    fn filters_load(refine: Refine) -> Load {
        Load::Menu {
            title: format!("Filter {}", refine.library),
            source: Source::Filters(refine),
            menu: Menu::Facets(
                container(
                    r#"{"MediaContainer":{"Directory":[
                    {"filter":"genre","title":"Genre","filterType":"string",
                     "key":"/library/sections/1/genre"},
                    {"filter":"year","title":"Year","filterType":"integer",
                     "key":"/library/sections/1/year"},
                    {"filter":"unwatched","title":"Unwatched","filterType":"boolean",
                     "key":"/library/sections/1/unwatched"}
                ]}}"#,
                )
                .facets(),
            ),
        }
    }

    fn values_load(refine: Refine) -> Load {
        Load::Menu {
            title: "Genre".into(),
            source: Source::Values {
                refine,
                param: "genre".into(),
                key: Listing::new("/library/sections/1/genre"),
            },
            menu: Menu::Values(
                container(
                    r#"{"MediaContainer":{"Directory":[
                    {"key":"13201","title":"Action","type":"genre"},
                    {"key":"9","title":"Horror","type":"genre"}
                ]}}"#,
                )
                .choices(),
            ),
        }
    }

    fn picks(app: &App) -> Vec<Pick> {
        app.screen()
            .expect("a screen is loaded")
            .visible()
            .filter_map(|row| match row {
                Row::Choice { pick, .. } => Some(pick.clone()),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn the_sort_menu_offers_the_orderings_and_a_way_back_to_none() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));

        press(&mut app, KeyCode::Char('s'));
        assert_eq!(app.pending, 1, "the orderings come from the server");
        app.handle(Msg::Loaded(Box::new(sorts_load(movies_refine()))));

        assert_eq!(
            labels(&app),
            ["* Server's own order", "Title", "Date Added"],
            "nothing is ordered yet, so that is the choice in force"
        );
    }

    #[tokio::test]
    async fn an_ordering_usually_wanted_newest_first_says_so_when_picked() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));
        press(&mut app, KeyCode::Char('s'));
        app.handle(Msg::Loaded(Box::new(sorts_load(movies_refine()))));

        assert_eq!(
            picks(&app),
            [
                Pick::ClearSort,
                Pick::Sort(Sort {
                    key: "titleSort".into(),
                    label: "Title".into(),
                    descending_by_default: false,
                }),
                Pick::Sort(Sort {
                    key: "addedAt".into(),
                    label: "Date Added".into(),
                    descending_by_default: true,
                }),
            ]
        );
    }

    #[tokio::test]
    async fn a_yes_or_no_facet_is_its_own_answer_while_the_rest_lead_to_a_list() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));

        press(&mut app, KeyCode::Char('F'));
        assert_eq!(app.pending, 1);
        app.handle(Msg::Loaded(Box::new(filters_load(movies_refine()))));

        assert_eq!(labels(&app), ["* Everything", "Genre", "Year", "Unwatched"]);
        assert_eq!(
            picks(&app),
            [
                Pick::ClearFilter,
                Pick::Facet {
                    param: "genre".into(),
                    key: Listing::new("/library/sections/1/genre"),
                },
                Pick::Facet {
                    param: "year".into(),
                    key: Listing::new("/library/sections/1/year"),
                },
                Pick::Value {
                    param: "unwatched".into(),
                    value: "1".into(),
                },
            ]
        );
    }

    #[tokio::test]
    async fn picking_a_facet_opens_the_values_behind_it() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));
        press(&mut app, KeyCode::Char('F'));
        app.handle(Msg::Loaded(Box::new(filters_load(movies_refine()))));

        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.pending, 1, "the genres come from the server");
        app.handle(Msg::Loaded(Box::new(values_load(movies_refine()))));

        assert_eq!(labels(&app), ["Action", "Horror"]);
        assert_eq!(
            picks(&app),
            [
                Pick::Value {
                    param: "genre".into(),
                    value: "13201".into(),
                },
                Pick::Value {
                    param: "genre".into(),
                    value: "9".into(),
                },
            ]
        );
    }

    #[tokio::test]
    async fn choosing_leaves_the_library_under_the_result_not_the_menus() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));
        press(&mut app, KeyCode::Char('F'));
        app.handle(Msg::Loaded(Box::new(filters_load(movies_refine()))));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Enter);
        app.handle(Msg::Loaded(Box::new(values_load(movies_refine()))));
        assert_eq!(app.stack.len(), 3, "library, facets, genres");

        press(&mut app, KeyCode::Enter);

        assert_eq!(app.stack.len(), 1, "both menus have been cleared away");
        assert_eq!(app.screen().expect("the library").title, "Movies");
        assert_eq!(app.pending, 1, "the narrowed list is on its way");
    }

    #[tokio::test]
    async fn returning_to_no_ordering_at_all_just_leaves_the_menu() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));
        press(&mut app, KeyCode::Char('s'));
        app.handle(Msg::Loaded(Box::new(sorts_load(movies_refine()))));
        assert_eq!(app.pending, 0);

        press(&mut app, KeyCode::Enter);

        assert_eq!(app.stack.len(), 1);
        assert_eq!(app.screen().expect("the library").title, "Movies");
        assert_eq!(app.pending, 0, "the plain library is already on screen");
    }

    #[tokio::test]
    async fn a_menu_marks_the_choice_already_in_force() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));
        press(&mut app, KeyCode::Char('s'));

        let sorted = Refine {
            sort: Some(Sort {
                key: "addedAt".into(),
                label: "Date Added".into(),
                descending_by_default: true,
            }),
            ..movies_refine()
        };
        app.handle(Msg::Loaded(Box::new(sorts_load(sorted))));

        assert_eq!(
            labels(&app),
            ["Server's own order", "Title", "* Date Added"]
        );
    }

    fn letters_load(refine: Refine) -> Load {
        Load::Menu {
            title: format!("{} by letter", refine.library),
            source: Source::Letters(refine),
            menu: Menu::Letters(
                container(
                    r##"{"MediaContainer":{"Directory":[
                    {"key":"%23","title":"#"},
                    {"key":"A","title":"A"},
                    {"key":"B","title":"B"}
                ]}}"##,
                )
                .letters(),
            ),
        }
    }

    #[tokio::test]
    async fn the_letter_index_offers_each_bucket_and_a_way_back_to_the_top() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));

        press(&mut app, KeyCode::Char('i'));
        assert_eq!(app.pending, 1, "the index comes from the server");
        app.handle(Msg::Loaded(Box::new(letters_load(movies_refine()))));

        assert_eq!(labels(&app), ["* From the top", "#", "A", "B"]);
        assert_eq!(
            picks(&app),
            [
                Pick::ClearLetter,
                Pick::Letter(Letter {
                    key: "%23".into(),
                    label: "#".into(),
                }),
                Pick::Letter(Letter {
                    key: "A".into(),
                    label: "A".into(),
                }),
                Pick::Letter(Letter {
                    key: "B".into(),
                    label: "B".into(),
                }),
            ]
        );
    }

    #[tokio::test]
    async fn jumping_to_a_letter_leaves_the_library_underneath() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));
        press(&mut app, KeyCode::Char('i'));
        app.handle(Msg::Loaded(Box::new(letters_load(movies_refine()))));
        assert_eq!(app.stack.len(), 2);

        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Enter);

        assert_eq!(app.stack.len(), 1, "the index was a detour");
        assert_eq!(app.screen().expect("the library").title, "Movies");
        assert_eq!(app.pending, 1, "the letter's own list is on its way");
    }

    #[tokio::test]
    async fn a_menu_opened_over_a_refinement_keeps_what_is_already_chosen() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));

        let narrowed = Refine {
            filter: Some(Narrowing {
                param: "genre".into(),
                value: "13201".into(),
                label: "Action".into(),
            }),
            ..movies_refine()
        };
        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: narrowed.title(),
            source: Source::Refined(narrowed.clone()),
            page: page(r#"{"MediaContainer":{"size":0,"totalSize":0}}"#),
        })));
        assert_eq!(
            app.screen().expect("the list").title,
            "Movies \u{b7} Action"
        );

        press(&mut app, KeyCode::Char('s'));
        app.handle(Msg::Loaded(Box::new(sorts_load(narrowed))));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Enter);

        assert_eq!(
            app.stack.len(),
            1,
            "the menu and the old list both gave way"
        );
        assert_eq!(app.screen().expect("the library").title, "Movies");
    }

    #[tokio::test]
    async fn a_refined_list_pages_in_behind_the_prompt_too() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));

        let narrowed = Refine {
            filter: Some(Narrowing {
                param: "genre".into(),
                value: "13201".into(),
                label: "Action".into(),
            }),
            ..movies_refine()
        };
        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: narrowed.title(),
            source: Source::Refined(narrowed),
            page: page(
                r#"{"MediaContainer":{"size":1,"totalSize":3,"Metadata":[
                    {"type":"movie","title":"Aliens","year":1986,"ratingKey":"2"}
                ]}}"#,
            ),
        })));

        press(&mut app, KeyCode::Char('/'));
        type_in(&mut app, "predator");

        assert!(labels(&app).is_empty(), "nothing paged in so far matches");
        assert_eq!(app.pending, 1, "so the rest of the genre is asked for");

        let id = app.screen().expect("the narrowed list").id;
        app.handle(Msg::Loaded(Box::new(Load::Page {
            screen: id,
            start: 1,
            page: Ok(page(
                r#"{"MediaContainer":{"size":2,"totalSize":3,"Metadata":[
                    {"type":"movie","title":"Predator","year":1987,"ratingKey":"6"},
                    {"type":"movie","title":"Commando","year":1985,"ratingKey":"7"}
                ]}}"#,
            )),
        })));

        assert_eq!(labels(&app), ["Predator (1987)"]);
        assert_eq!(app.pending, 0, "everything the genre has is in now");
    }

    #[tokio::test]
    async fn there_is_nothing_to_sort_or_narrow_on_the_home_screen() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        press(&mut app, KeyCode::Char('s'));
        press(&mut app, KeyCode::Char('F'));
        press(&mut app, KeyCode::Char('i'));

        assert_eq!(app.pending, 0);
        assert_eq!(app.stack.len(), 1);
        assert!(app.status.is_none());
    }

    #[tokio::test]
    async fn a_film_watched_from_a_search_leaves_the_narrowed_list_below() {
        let films = |ids: std::ops::Range<i64>| {
            let films: Vec<_> = ids
                .map(|id| {
                    serde_json::json!({ "type": "movie", "ratingKey": format!("{id}"),
                        "title": format!("Film {id}") })
                })
                .collect();
            serde_json::json!({ "MediaContainer": {
                "size": films.len(), "totalSize": films.len(), "Metadata": films } })
        };
        for marked in [true, false] {
            let mock = MockServer::start().await;
            let found = serde_json::json!({ "MediaContainer": { "Hub": [
                { "title": "Movies", "Metadata": [
                    { "type": "movie", "title": "Film 10", "ratingKey": "10" }] }] } });
            for (at, body) in [("/hubs/search", found), ("/:/scrobble", films(0..0))] {
                Mock::given(path(at))
                    .respond_with(ResponseTemplate::new(200).set_body_json(body))
                    .mount(&mock)
                    .await;
            }
            Mock::given(path("/library/sections/1/all"))
                .and(query_param("unwatched", "1"))
                .and(header("X-Plex-Container-Size", "60"))
                .respond_with(ResponseTemplate::new(200).set_body_json(films(11..70)))
                .expect(1)
                .mount(&mock)
                .await;
            let (mut app, mut rx) = app_against(&mock);
            fill_home(&mut app);
            app.handle(Msg::Loaded(Box::new(library_load())));
            let unwatched = Refine {
                filter: Some(Narrowing {
                    param: "unwatched".into(),
                    value: "1".into(),
                    label: "Unwatched".into(),
                }),
                ..movies_refine()
            };
            app.handle(Msg::Loaded(Box::new(Load::Screen {
                title: unwatched.title(),
                source: Source::Refined(unwatched),
                page: page(&films(10..70).to_string()),
            })));
            type_in(&mut app, "/film 6");
            press(&mut app, KeyCode::Enter);
            press(&mut app, KeyCode::Char('j'));

            type_in(&mut app, "ffilm");
            press(&mut app, KeyCode::Enter);
            settle(&mut app, &mut rx, "the search", |app| app.pending == 0).await;
            if marked {
                press(&mut app, KeyCode::Char('w'));
                settle(&mut app, &mut rx, "the mark", |app| app.marks.is_empty()).await;
            } else {
                app.handle(Msg::Playback(
                    Epoch::default(),
                    Playback::Ended {
                        id: "10".into(),
                        position_ms: 950,
                        duration_ms: 1000,
                    },
                ));
            }
            settle(&mut app, &mut rx, "the lists", |app| app.pending == 0).await;
            assert_eq!((labels(&app).len(), app.stack.len()), (2, 4));

            press(&mut app, KeyCode::Esc);
            let screen = app.screen().expect("the narrowed list");
            assert_eq!(screen.rows.len(), 59, "without the film");
            assert_eq!(screen.filter.as_deref(), Some("film 6"));
            let selected = screen.selected().map(Row::label);
            assert_eq!(selected.as_deref(), Some("Film 61"));
        }
    }
}
