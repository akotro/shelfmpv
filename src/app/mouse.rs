use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};

use super::*;

const NOTCH: isize = 3;

#[derive(Debug, Default, Clone)]
pub struct Hits {
    pub list: Rect,
    pub first: usize,
    pub logs: Option<Rect>,
    pub versions: Rect,
    pub crumbs: Vec<(Rect, usize)>,
    pub hints: Vec<(Rect, KeyCode)>,
}

impl App {
    pub(super) fn on_mouse(&mut self, ev: MouseEvent) {
        if self.prompt.is_some() {
            return;
        }

        let at = Position::new(ev.column, ev.row);
        match ev.kind {
            MouseEventKind::ScrollDown => self.wheel(at, NOTCH),
            MouseEventKind::ScrollUp => self.wheel(at, -NOTCH),
            MouseEventKind::Down(MouseButton::Left) => self.click(at),
            MouseEventKind::Down(MouseButton::Right) => self.escape(),
            _ => {}
        }
    }

    fn wheel(&mut self, at: Position, delta: isize) {
        if self.help {
            return;
        }
        if self.logs_open {
            if self.hits.logs.is_some_and(|pane| pane.contains(at)) {
                self.scroll_logs(-delta);
            }
            return;
        }
        if self.versions.is_some() {
            self.move_version(delta);
            return;
        }
        self.move_by(delta);
    }

    fn click(&mut self, at: Position) {
        if self.help {
            self.help = false;
            return;
        }
        if self.logs_open {
            if !self.hits.logs.is_some_and(|pane| pane.contains(at)) {
                self.close_logs();
            }
            return;
        }
        if self.versions.is_some() {
            self.click_version(at);
            return;
        }
        if let Some(depth) = self.crumb_at(at) {
            self.jump_to(depth);
            return;
        }
        if let Some(key) = self.hint_at(at) {
            self.on_key(KeyEvent::new(key, KeyModifiers::NONE));
            return;
        }
        self.pick_at(at);
    }

    fn escape(&mut self) {
        if self.help {
            self.help = false;
        } else if self.logs_open {
            self.close_logs();
        } else if self.versions.take().is_none() {
            self.back();
        }
    }

    fn crumb_at(&self, at: Position) -> Option<usize> {
        self.hits
            .crumbs
            .iter()
            .find(|(where_, _)| where_.contains(at))
            .map(|(_, depth)| *depth)
    }

    fn jump_to(&mut self, depth: usize) {
        if depth + 1 == self.stack.len() {
            if let Some(screen) = self.stack.last_mut() {
                if screen.filter.is_some() {
                    screen.set_filter(None);
                    self.maybe_load_more();
                }
            }
            return;
        }
        self.stack.truncate(depth + 1);
        self.status = None;
    }

    fn hint_at(&self, at: Position) -> Option<KeyCode> {
        self.hits
            .hints
            .iter()
            .find(|(where_, _)| where_.contains(at))
            .map(|(_, key)| *key)
    }

    fn pick_at(&mut self, at: Position) {
        let Some(position) = self.row_at(at) else {
            return;
        };
        if self.screen().and_then(|screen| screen.state.selected()) == Some(position) {
            self.activate();
            return;
        }
        if let Some(screen) = self.stack.last_mut() {
            screen.select_near(position);
        }
        self.maybe_load_more();
    }

    fn row_at(&self, at: Position) -> Option<usize> {
        if !self.hits.list.contains(at) {
            return None;
        }
        let position = self.hits.first + usize::from(at.y - self.hits.list.y);
        (position < self.screen()?.view.len()).then_some(position)
    }
}

#[cfg(test)]
mod tests {
    use super::super::fixtures::*;
    use super::*;

    fn drawn(app: &mut App) {
        app.hits = Hits {
            list: Rect::new(0, 1, 48, 22),
            first: 0,
            logs: None,
            versions: Rect::default(),
            crumbs: vec![(Rect::new(2, 0, 7, 1), 0)],
            hints: vec![(Rect::new(1, 23, 8, 1), KeyCode::Char('?'))],
        };
    }

    fn drawn_deep(app: &mut App) {
        drawn(app);
        app.hits.crumbs = vec![(Rect::new(2, 0, 7, 1), 0), (Rect::new(12, 0, 6, 1), 1)];
    }

    fn at(column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn wheel(column: u16, row: u16, down: bool) -> MouseEvent {
        MouseEvent {
            kind: match down {
                true => MouseEventKind::ScrollDown,
                false => MouseEventKind::ScrollUp,
            },
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    const MOVIES: (usize, u16) = (4, 5);

    #[tokio::test]
    async fn clicking_a_row_selects_it_and_clicking_it_again_opens_it() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        drawn(&mut app);
        let (position, y) = MOVIES;

        app.on_mouse(at(10, y));
        assert_eq!(app.screen().unwrap().state.selected(), Some(position));
        assert_eq!(app.pending, 0, "the first click only moves the cursor");

        app.on_mouse(at(10, y));
        assert_eq!(app.pending, 1, "and the second asks for the library");
    }

    #[tokio::test]
    async fn clicking_a_heading_that_goes_nowhere_takes_the_row_under_it() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        drawn(&mut app);
        app.on_mouse(at(4, 2));
        assert_eq!(app.screen().unwrap().state.selected(), Some(2));
        assert_eq!(app.pending, 0, "and nothing was opened by landing there");
    }

    #[tokio::test]
    async fn clicking_a_heading_that_opens_is_still_a_row_worth_clicking() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        drawn(&mut app);

        app.on_mouse(at(4, 1));
        assert_eq!(app.screen().unwrap().state.selected(), Some(0));
        app.on_mouse(at(4, 1));
        assert_eq!(app.pending, 1);
    }

    #[tokio::test]
    async fn clicking_below_the_last_row_leaves_the_cursor_where_it_was() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        drawn(&mut app);
        let before = app.screen().unwrap().state.selected();

        app.on_mouse(at(10, 20));
        assert_eq!(app.screen().unwrap().state.selected(), before);
        assert_eq!(app.stack.len(), 1, "and nothing should have opened");
    }

    #[tokio::test]
    async fn a_click_outside_the_list_is_not_a_row() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        drawn(&mut app);
        let before = app.screen().unwrap().state.selected();

        app.on_mouse(at(60, 3));
        assert_eq!(app.screen().unwrap().state.selected(), before);
    }

    #[tokio::test]
    async fn the_wheel_moves_the_cursor_by_a_few_rows_either_way() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        drawn(&mut app);

        assert_eq!(app.screen().unwrap().state.selected(), Some(2));
        app.on_mouse(wheel(10, 5, true));
        assert_eq!(app.screen().unwrap().state.selected(), Some(5));

        app.on_mouse(wheel(10, 5, false));
        assert_eq!(app.screen().unwrap().state.selected(), Some(2));
    }

    #[tokio::test]
    async fn the_wheel_over_the_detail_pane_still_scrolls_the_list() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        drawn(&mut app);
        let before = app.screen().unwrap().state.selected();

        app.on_mouse(wheel(70, 8, true));
        assert!(
            app.screen().unwrap().state.selected() > before,
            "there is only one thing on screen that scrolls"
        );
    }

    #[tokio::test]
    async fn right_clicking_goes_back() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        drawn(&mut app);
        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: "Films".into(),
            source: Source::Children("1".into()),
            page: page(
                r#"{"MediaContainer":{"Metadata":[{"type":"movie","title":"Heat","ratingKey":"9"}]}}"#,
            ),
        })));
        assert_eq!(app.stack.len(), 2);

        app.on_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: 10,
            row: 3,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.stack.len(), 1);
    }

    #[tokio::test]
    async fn clicking_a_hint_presses_the_key_it_names() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        drawn(&mut app);

        app.on_mouse(at(4, 23));
        assert!(app.help, "clicking `? keys` should open the keys");
    }

    #[tokio::test]
    async fn a_click_anywhere_closes_the_help_it_would_otherwise_land_behind() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        drawn(&mut app);
        app.help = true;
        let before = app.screen().unwrap().state.selected();

        app.on_mouse(at(10, 3));
        assert!(!app.help);
        assert_eq!(
            app.screen().unwrap().state.selected(),
            before,
            "and the click should not also have picked a row"
        );
    }

    #[tokio::test]
    async fn the_wheel_does_not_dismiss_help() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        drawn(&mut app);
        app.help = true;

        app.on_mouse(wheel(10, 5, true));
        assert!(app.help);
    }

    #[tokio::test]
    async fn the_log_pane_takes_the_wheel_and_gives_the_list_nothing() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        drawn(&mut app);
        app.logs_open = true;
        app.hits.logs = Some(Rect::new(2, 2, 76, 20));
        let before = app.screen().unwrap().state.selected();

        app.on_mouse(wheel(10, 5, false));
        assert_eq!(app.logs_scroll, 3, "the pane scrolled back");
        assert_eq!(app.screen().unwrap().state.selected(), before);

        app.on_mouse(wheel(10, 5, true));
        assert_eq!(app.logs_scroll, 0);
    }

    #[tokio::test]
    async fn clicking_away_from_the_log_pane_puts_it_down() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        drawn(&mut app);
        app.logs_open = true;
        app.hits.logs = Some(Rect::new(2, 2, 76, 20));

        app.on_mouse(at(40, 10));
        assert!(app.logs_open, "a click inside the pane is not a way out");

        app.on_mouse(at(40, 23));
        assert!(!app.logs_open);
    }

    #[tokio::test]
    async fn the_mouse_is_left_alone_while_a_prompt_is_open() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        drawn(&mut app);
        press(&mut app, KeyCode::Char('/'));
        let before = app.screen().unwrap().state.selected();

        app.on_mouse(at(10, 5));
        app.on_mouse(wheel(10, 5, true));
        assert!(app.prompt.is_some());
        assert_eq!(app.screen().unwrap().state.selected(), before);
    }

    #[tokio::test]
    async fn clicking_a_name_in_the_header_goes_back_to_that_screen() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.handle(Msg::Loaded(Box::new(library_load())));
        assert_eq!(app.stack.len(), 2);
        drawn_deep(&mut app);

        app.on_mouse(at(4, 0));
        assert_eq!(app.stack.len(), 1, "clicking home should leave only home");
        assert_eq!(app.screen().unwrap().title, "shelfmpv");
    }

    #[tokio::test]
    async fn clicking_the_name_of_the_screen_in_front_lifts_its_filter_and_no_more() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.handle(Msg::Loaded(Box::new(library_load())));
        drawn_deep(&mut app);
        press(&mut app, KeyCode::Char('/'));
        type_in(&mut app, "ali");
        assert!(app.screen().unwrap().filter.is_some());

        press(&mut app, KeyCode::Enter);
        app.on_mouse(at(14, 0));
        assert!(
            app.screen().unwrap().filter.is_none(),
            "the filter should go"
        );
        assert_eq!(app.stack.len(), 2, "and the screen itself should stay");
    }

    #[tokio::test]
    async fn the_header_is_only_clickable_where_something_was_written() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        app.handle(Msg::Loaded(Box::new(library_load())));
        drawn_deep(&mut app);

        app.on_mouse(at(10, 0));
        app.on_mouse(at(40, 0));
        assert_eq!(app.stack.len(), 2);
    }
}
