//! What a keypress does, and the one-line prompts that swallow keys while they are open.
//!
//! Two prompts share the bar and not the behaviour: the filter narrows the rows already on
//! screen as it is typed, while search asks the server once it is submitted. Either one
//! takes every key while it is open, so the list underneath cannot be steered by accident.

use super::*;

impl App {
    pub(super) fn on_key(&mut self, key: KeyEvent) {
        if self.prompt.is_some() {
            self.on_prompt_key(key);
            return;
        }

        // Any key dismisses help, so it never traps someone who opened it by accident.
        if self.help {
            self.help = false;
            return;
        }

        // The log pane is read rather than glanced at, so unlike help it is scrolled
        // and closed deliberately instead of dismissed by the next keystroke.
        if self.logs_open {
            self.on_log_key(key);
            return;
        }

        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => self.quit = true,
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Tab => self.open_servers(),
            KeyCode::Char('j') | KeyCode::Down => self.move_by(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_by(-1),
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => self.move_by(10),
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_by(-10)
            }
            KeyCode::Char('g') | KeyCode::Home => {
                if let Some(screen) = self.stack.last_mut() {
                    screen.select_first();
                }
            }
            KeyCode::Char('G') | KeyCode::End => {
                if let Some(screen) = self.stack.last_mut() {
                    screen.select_last();
                }
                self.maybe_load_more();
            }
            KeyCode::Enter | KeyCode::Char('l') | KeyCode::Right => self.activate(),
            KeyCode::Char('w') => self.mark_watched(true),
            KeyCode::Char('u') => self.mark_watched(false),
            KeyCode::Char('r') => self.refresh(),
            KeyCode::Esc | KeyCode::Char('h') | KeyCode::Left | KeyCode::Backspace => self.back(),
            KeyCode::Char('/') => self.open_prompt(PromptKind::Filter),
            KeyCode::Char('f') => self.open_prompt(PromptKind::Search),
            KeyCode::Char('s') => self.open_sorts(),
            KeyCode::Char('F') => self.open_filters(),
            KeyCode::Char('i') => self.open_letters(),
            KeyCode::Char('Q') => self.open_quality(),
            KeyCode::Char('L') => self.open_logs(),
            KeyCode::Char('?') => self.help = true,
            _ => {}
        }
    }

    fn open_logs(&mut self) {
        self.logs_open = true;
        // Opened on the newest, which is what a warning in the corner is about.
        self.logs_scroll = 0;
        self.logs_seen = self.logs.alarming();
    }

    /// Put the pane down, and take what it was showing as read.
    pub(super) fn close_logs(&mut self) {
        self.logs_open = false;
        self.logs_seen = self.logs.alarming();
    }

    /// Back through the logs by `rows`, or forward again on a negative one. Clamped at
    /// the newest here and at the oldest when the pane is drawn, which is the only place
    /// that knows how many rows there were to scroll through.
    pub(super) fn scroll_logs(&mut self, rows: isize) {
        self.logs_scroll = match rows < 0 {
            true => self.logs_scroll.saturating_sub(rows.unsigned_abs()),
            false => self.logs_scroll.saturating_add(rows as usize),
        };
    }

    fn on_log_key(&mut self, key: KeyEvent) {
        // How far a page is cannot be known here, since the pane is sized when it is
        // drawn. Ten rows is what the list uses for the same keys.
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => self.scroll_logs(-1),
            KeyCode::Char('k') | KeyCode::Up => self.scroll_logs(1),
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.scroll_logs(-10)
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.scroll_logs(10)
            }
            KeyCode::Char('G') | KeyCode::End => self.logs_scroll = 0,
            KeyCode::Char('g') | KeyCode::Home => self.logs_scroll = usize::MAX,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => self.quit = true,
            KeyCode::Esc | KeyCode::Char('q' | 'L') => self.close_logs(),
            _ => {}
        }
    }

    fn open_prompt(&mut self, kind: PromptKind) {
        self.prompt = Some(Prompt {
            kind,
            text: String::new(),
        });
        self.status = None;
    }

    fn on_prompt_key(&mut self, key: KeyEvent) {
        let Some(prompt) = self.prompt.as_mut() else {
            return;
        };
        let kind = prompt.kind;
        match key.code {
            KeyCode::Esc => {
                self.prompt = None;
                if kind == PromptKind::Filter {
                    self.filter_screen(None);
                }
            }
            KeyCode::Backspace => {
                prompt.text.pop();
                let text = prompt.text.clone();
                if kind == PromptKind::Filter {
                    self.filter_screen(Some(text));
                }
            }
            KeyCode::Char(c) => {
                prompt.text.push(c);
                let text = prompt.text.clone();
                if kind == PromptKind::Filter {
                    self.filter_screen(Some(text));
                }
            }
            KeyCode::Enter => {
                let text = prompt.text.trim().to_string();
                self.prompt = None;
                // A filter is applied as it is typed, so Enter only closes the prompt
                // and hands the keyboard back to the list.
                if kind == PromptKind::Search && !text.is_empty() {
                    self.open(format!("Search: {text}"), Source::Search(text));
                }
            }
            _ => {}
        }
    }

    fn filter_screen(&mut self, filter: Option<String>) {
        if let Some(screen) = self.stack.last_mut() {
            screen.set_filter(filter);
        }
        // Typing a filter is also the signal to go and fetch what it cannot yet see.
        self.maybe_load_more();
    }

    pub(super) fn move_by(&mut self, delta: isize) {
        if let Some(screen) = self.stack.last_mut() {
            screen.move_by(delta);
        }
        self.maybe_load_more();
    }

    pub(super) fn back(&mut self) {
        // A filter is a view of this screen, not a screen of its own, so the first
        // escape lifts it and only the second leaves.
        if let Some(screen) = self.stack.last_mut() {
            if screen.filter.is_some() {
                screen.set_filter(None);
                return;
            }
        }
        if self.stack.len() > 1 {
            self.stack.pop();
            self.status = None;
        }
    }

    pub(super) fn activate(&mut self) {
        let Some(screen) = self.stack.last() else {
            return;
        };
        match screen.selected() {
            Some(Row::Header {
                title,
                key: Some(key),
            }) => {
                let (title, key) = (title.clone(), key.clone());
                // Every other heading's key is a hub to be paged through. This one names a
                // list the server hands over whole and reports changes to, so it is worth
                // telling apart here rather than everywhere downstream.
                let source = if key == self.server.sessions_listing() {
                    Source::Sessions
                } else {
                    Source::Listing(key)
                };
                self.open(title, source);
            }
            Some(Row::Section { key, title, .. }) => {
                let (key, title) = (key.clone(), title.clone());
                self.open_library(title, key);
            }
            Some(Row::Server {
                kind,
                id,
                name,
                current,
            }) => {
                if *current {
                    self.back();
                    return;
                }
                let (kind, id, name) = (*kind, id.clone(), name.clone());
                self.switch_to(kind, id, name);
            }
            Some(Row::Choice {
                pick: Pick::Quality(quality),
                ..
            }) => {
                let quality = *quality;
                self.choose_quality(quality);
            }
            Some(Row::Choice { pick, title, .. }) => {
                let (pick, title) = (pick.clone(), title.clone());
                self.pick(pick, title);
            }
            Some(Row::Item(item)) => {
                let Some(rating_key) = item.id.clone() else {
                    self.status = Some("item has no ratingKey".into());
                    return;
                };
                let title = item.display_title();
                match item.kind.as_deref() {
                    Some("show" | "season" | "artist" | "album") => {
                        self.open(title, Source::Children(rating_key))
                    }
                    Some("playlist") => self.open(title, Source::Playlist(rating_key)),
                    _ => self.play(),
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::fixtures::*;
    use super::*;

    #[tokio::test]
    async fn the_cursor_starts_on_the_first_real_row_not_a_header() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        assert_eq!(app.screen().unwrap().state.selected(), Some(2));
    }

    #[tokio::test]
    async fn moving_down_steps_over_headers() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.screen().unwrap().state.selected(), Some(4));
    }

    #[tokio::test]
    async fn the_cursor_stops_at_the_ends_instead_of_wrapping() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        // Row 0 is the way in to what is playing, which can be landed on, so moving up
        // from the first item stops there - and then stops again rather than wrapping.
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.screen().unwrap().state.selected(), Some(0));
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(
            app.screen().unwrap().state.selected(),
            Some(0),
            "stopped, not wrapped"
        );

        press(&mut app, KeyCode::Char('G'));
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.screen().unwrap().state.selected(), Some(6));
    }

    #[tokio::test]
    async fn first_and_last_jumps_land_on_real_rows() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.screen().unwrap().state.selected(), Some(6));

        press(&mut app, KeyCode::Char('g'));
        assert_eq!(app.screen().unwrap().state.selected(), Some(2));
    }

    #[tokio::test]
    async fn drilling_into_a_show_pushes_a_screen_and_going_back_pops_it() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: "The Bear".into(),
            source: Source::Children("10713".into()),
            page: page(
                r#"{"MediaContainer":{"size":2,"Metadata":[
                    {"type":"season","title":"Season 1","ratingKey":"1"},
                    {"type":"season","title":"Season 2","ratingKey":"2"}
                ]}}"#,
            ),
        })));

        assert_eq!(app.stack.len(), 2);
        assert_eq!(labels(&app), ["Season 1", "Season 2"]);

        press(&mut app, KeyCode::Esc);
        assert_eq!(app.stack.len(), 1);
        assert_eq!(app.screen().unwrap().title, "shelfmpv");
    }

    #[tokio::test]
    async fn back_at_the_root_is_a_no_op() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        press(&mut app, KeyCode::Esc);
        assert_eq!(app.stack.len(), 1);
        assert!(!app.quit);
    }

    #[tokio::test]
    async fn an_item_without_a_rating_key_cannot_be_opened() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: "Broken".into(),
            source: Source::Children("1".into()),
            page: page(r#"{"MediaContainer":{"Metadata":[{"type":"show","title":"X"}]}}"#),
        })));

        press(&mut app, KeyCode::Enter);
        assert_eq!(app.status.as_deref(), Some("item has no ratingKey"));
    }

    #[tokio::test]
    async fn the_search_prompt_edits_and_cancels() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        press(&mut app, KeyCode::Char('f'));
        assert_eq!(typed(&app), Some(""));

        type_in(&mut app, "bearz");
        press(&mut app, KeyCode::Backspace);
        assert_eq!(typed(&app), Some("bear"));

        press(&mut app, KeyCode::Esc);
        assert_eq!(typed(&app), None);
    }

    #[tokio::test]
    async fn keys_typed_into_the_search_prompt_do_not_reach_the_list() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        let before = app.screen().unwrap().state.selected();

        press(&mut app, KeyCode::Char('f'));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('q'));

        assert_eq!(typed(&app), Some("jq"));
        assert!(!app.quit);
        assert_eq!(app.screen().unwrap().state.selected(), before);
    }

    #[tokio::test]
    async fn an_empty_search_does_not_open_a_screen() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        press(&mut app, KeyCode::Char('f'));
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Enter);

        assert_eq!(typed(&app), None);
        assert_eq!(app.pending, 0);
        assert_eq!(app.stack.len(), 1);
    }

    #[tokio::test]
    async fn filtering_narrows_the_rows_on_the_keystroke_not_on_a_reply() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));

        press(&mut app, KeyCode::Char('/'));
        type_in(&mut app, "ali");

        // Nothing has been handled between those keystrokes and this assertion, so the
        // narrowing can only have come from matching locally against the rows we hold.
        assert_eq!(
            labels(&app),
            ["# Recently Added", "Alien (1979)", "Aliens (1986)"],
            "the unmatched group and its header should both go"
        );
    }

    #[tokio::test]
    async fn a_filter_keeps_the_cursor_on_a_real_row() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));

        press(&mut app, KeyCode::Char('/'));
        type_in(&mut app, "rublev");

        // Only one item survives, under its header, so the cursor has to move to it.
        assert_eq!(labels(&app), ["# All Movies", "Andrei Rublev (1966)"]);
        let Some(Row::Item(item)) = app.screen().and_then(Screen::selected) else {
            panic!("the surviving item should be selected");
        };
        assert_eq!(item.title.as_deref(), Some("Andrei Rublev"));
    }

    #[tokio::test]
    async fn enter_keeps_the_filter_but_escape_lifts_it_before_leaving() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.handle(Msg::Loaded(Box::new(library_load())));

        press(&mut app, KeyCode::Char('/'));
        type_in(&mut app, "ali");
        press(&mut app, KeyCode::Enter);
        assert_eq!(typed(&app), None, "enter closes the prompt");
        assert_eq!(app.screen().unwrap().filter.as_deref(), Some("ali"));

        press(&mut app, KeyCode::Esc);
        assert_eq!(app.screen().unwrap().filter, None);
        assert_eq!(app.stack.len(), 2, "the first escape only lifts the filter");

        press(&mut app, KeyCode::Esc);
        assert_eq!(app.stack.len(), 1, "the second one leaves");
    }

    #[tokio::test]
    async fn cancelling_the_filter_prompt_restores_every_row() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));
        let all = labels(&app);

        press(&mut app, KeyCode::Char('/'));
        type_in(&mut app, "ali");
        press(&mut app, KeyCode::Esc);

        assert_eq!(typed(&app), None);
        assert_eq!(labels(&app), all);
    }

    #[tokio::test]
    async fn help_opens_on_question_mark_and_any_key_dismisses_it() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);

        press(&mut app, KeyCode::Char('?'));
        assert!(app.help);

        // The dismissing key is swallowed rather than acted on.
        press(&mut app, KeyCode::Char('q'));
        assert!(!app.help);
        assert!(!app.quit);
    }

    /// Unlike help, the pane is read rather than glanced at, so it takes the keyboard
    /// until it is closed rather than going away on the next keystroke.
    #[tokio::test]
    async fn the_log_pane_opens_scrolls_and_closes_without_the_list_hearing_a_thing() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        let before = app.screen().unwrap().state.selected();

        press(&mut app, KeyCode::Char('L'));
        assert!(app.logs_open);

        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.logs_scroll, 1, "scrolled back through the logs");
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.logs_scroll, 0, "back on the newest");
        press(&mut app, KeyCode::Char('q'));

        assert!(!app.logs_open, "closed deliberately");
        assert!(!app.quit, "the key that closed it did not also quit");
        assert_eq!(app.screen().unwrap().state.selected(), before);
    }

    /// The marker in the corner is the only sign a warning happened at all, now that
    /// nothing is printed over the screen, so looking has to be what clears it.
    #[tokio::test]
    async fn looking_at_the_logs_is_what_stops_the_warning_being_new() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.logs.record(crate::logging::Record::said(
            tracing::Level::WARN,
            "shelfmpv::cast",
            "could not reach the server".into(),
        ));

        assert_eq!(app.logs.alarming() - app.logs_seen, 1, "something to say");

        press(&mut app, KeyCode::Char('L'));
        press(&mut app, KeyCode::Esc);

        assert!(!app.logs_open);
        assert_eq!(
            app.logs.alarming() - app.logs_seen,
            0,
            "seen, so no longer new"
        );
    }

    #[tokio::test]
    async fn browsing_starts_on_something_to_watch_rather_than_on_a_heading() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));

        assert_eq!(
            app.screen().unwrap().selected().map(Row::label),
            Some("Alien (1979)".into())
        );
    }

    #[tokio::test]
    async fn a_heading_that_opens_can_be_moved_onto_and_one_that_does_not_cannot() {
        let (mut app, _rx) = test_app();
        app.handle(Msg::Loaded(Box::new(library_load())));

        press(&mut app, KeyCode::Char('k'));
        assert_eq!(
            app.screen().unwrap().selected().map(Row::label),
            Some("Recently Added".into())
        );

        press(&mut app, KeyCode::Char('G'));
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(
            app.screen().unwrap().selected().map(Row::label),
            Some("Aliens (1986)".into()),
            "moving up off the full list skips the heading that goes nowhere"
        );
    }
}
