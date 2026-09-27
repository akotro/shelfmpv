//! What a click does, and how a click is told what it landed on.
//!
//! A mouse event carries a column and a row and nothing else: the terminal has no idea
//! what is drawn there, and neither has ratatui once the frame is gone. So the drawing
//! code leaves behind where it put the things worth clicking, and this reads that back.
//! Written down every frame rather than worked out once, because a resize, a pane opening
//! or a shelf arriving all move them.

use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};

use super::*;

/// How many rows one notch of the wheel moves. A single row makes a library a long
/// scroll, and a whole screenful leaves nothing to follow.
const NOTCH: isize = 3;

/// Where the last frame put the things a click can land on. Empty until something has
/// been drawn, which is why a click before the first frame lands on nothing.
#[derive(Debug, Default, Clone)]
pub struct Hits {
    /// The list, and the view position of whichever row ended up at its top. Rows are
    /// one line each, so those two turn a row on screen into a row in the screen.
    pub list: Rect,
    pub first: usize,
    /// The log pane, while it is open.
    pub logs: Option<Rect>,
    /// Each name in the header trail and how deep in the stack it is, so clicking one is
    /// the way back to it.
    pub crumbs: Vec<(Rect, usize)>,
    /// Each hint on the bar and the key it names, so clicking one is pressing it. Only
    /// the hints that fitted are here, since the rest were never drawn.
    pub hints: Vec<(Rect, KeyCode)>,
}

impl App {
    pub(super) fn on_mouse(&mut self, ev: MouseEvent) {
        // A prompt takes every key while it is open, and the mouse is no different: a
        // click that moved the cursor under a half-typed filter would leave the two
        // disagreeing about which row the next return key means.
        if self.prompt.is_some() {
            return;
        }

        let at = Position::new(ev.column, ev.row);
        match ev.kind {
            MouseEventKind::ScrollDown => self.wheel(at, NOTCH),
            MouseEventKind::ScrollUp => self.wheel(at, -NOTCH),
            MouseEventKind::Down(MouseButton::Left) => self.click(at),
            // Somewhere to put the way back, since a mouse has a button spare and every
            // other program in a window uses it for this.
            MouseEventKind::Down(MouseButton::Right) => self.escape(),
            _ => {}
        }
    }

    fn wheel(&mut self, at: Position, delta: isize) {
        // Help is a page rather than a list, and losing someone's place in it on a
        // stray wheel would be worse than doing nothing.
        if self.help {
            return;
        }
        // While the log pane is open it has the input, exactly as it does with keys, so
        // the list underneath cannot be scrolled away from behind it.
        if self.logs_open {
            if self.hits.logs.is_some_and(|pane| pane.contains(at)) {
                self.scroll_logs(-delta);
            }
            return;
        }
        // Anywhere else, including over the detail pane, scrolls the list. There is only
        // one thing on screen that scrolls, so asking the pointer to be precise about it
        // would only ever be a way to make the wheel do nothing.
        self.move_by(delta);
    }

    fn click(&mut self, at: Position) {
        // Any key closes help, and a click is a key with a place attached.
        if self.help {
            self.help = false;
            return;
        }
        if self.logs_open {
            // Clicking away from a pane is how a pane is put down; clicking inside one
            // is aimed at what it says, and there is nothing in there to press.
            if !self.hits.logs.is_some_and(|pane| pane.contains(at)) {
                self.close_logs();
            }
            return;
        }
        // The header says where you are by naming everywhere you came through, which
        // makes it a set of ways back that were already on screen.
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

    /// Right-clicking, which backs out of whatever is in front.
    fn escape(&mut self) {
        if self.help {
            self.help = false;
        } else if self.logs_open {
            self.close_logs();
        } else {
            self.back();
        }
    }

    /// Which name in the header trail is under the pointer, by its depth in the stack.
    fn crumb_at(&self, at: Position) -> Option<usize> {
        self.hits
            .crumbs
            .iter()
            .find(|(where_, _)| where_.contains(at))
            .map(|(_, depth)| *depth)
    }

    /// Go back to the screen a header name stands for, however deep it is buried.
    ///
    /// Unwound rather than escaped repeatedly, because the point of clicking a name three
    /// screens back is to not press escape three times. Every screen in between keeps
    /// nothing: they are on the stack because they were passed through, and a trail that
    /// forked would no longer describe where you are.
    fn jump_to(&mut self, depth: usize) {
        // Clicking the name of the screen already in front means the plain version of it,
        // since the filter is written in the header right beside it. The same order as
        // escape, which lifts the filter before it leaves.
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

    /// The hint under the pointer, and so the key it stands for. The bar is the only
    /// place in the app that names its own keys, which makes it the one part worth
    /// clicking at: everything it offers is otherwise invisible until `?`.
    fn hint_at(&self, at: Position) -> Option<KeyCode> {
        self.hits
            .hints
            .iter()
            .find(|(where_, _)| where_.contains(at))
            .map(|(_, key)| *key)
    }

    /// Select the row under the pointer, or open it if it is already selected.
    ///
    /// A second click opens rather than a double click: telling the two apart means
    /// holding the first one back for as long as a double click might take, so every
    /// single click would arrive late. This way the first click always does something
    /// and the second says "that one", which is also what selecting then pressing enter
    /// does.
    fn pick_at(&mut self, at: Position) {
        let Some(position) = self.row_at(at) else {
            return;
        };
        if self.screen().and_then(|screen| screen.state.selected()) == Some(position) {
            self.activate();
            return;
        }
        if let Some(screen) = self.stack.last_mut() {
            // Near rather than exactly: a heading that goes nowhere cannot be selected,
            // so clicking one takes the row it is the heading for.
            screen.select_near(position);
        }
        self.maybe_load_more();
    }

    /// Which row of the current screen was drawn under the pointer, if any.
    fn row_at(&self, at: Position) -> Option<usize> {
        if !self.hits.list.contains(at) {
            return None;
        }
        let position = self.hits.first + usize::from(at.y - self.hits.list.y);
        // Past the last row is empty space below the list, not the last row.
        (position < self.screen()?.view.len()).then_some(position)
    }
}

#[cfg(test)]
mod tests {
    use super::super::fixtures::*;
    use super::*;

    /// The geometry of a frame eighty by twenty-four, close enough to what `draw` lays
    /// out: the list fills the left of the body, under a one-row header.
    fn drawn(app: &mut App) {
        app.hits = Hits {
            list: Rect::new(0, 1, 48, 22),
            first: 0,
            logs: None,
            crumbs: vec![(Rect::new(2, 0, 7, 1), 0)],
            hints: vec![(Rect::new(1, 23, 8, 1), KeyCode::Char('?'))],
        };
    }

    /// The same frame with a header two deep: `plexmpv › Movies`, as it is drawn once a
    /// library has been opened.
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

    /// Home's fifth row is the Movies library, which arriving does not select, so a click
    /// on it has somewhere to move the cursor from.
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
        // Row two of home is the Continue Watching heading, which is a label rather than
        // a way anywhere; the row it labels is under it.
        app.on_mouse(at(4, 2));
        assert_eq!(app.screen().unwrap().state.selected(), Some(2));
        assert_eq!(app.pending, 0, "and nothing was opened by landing there");
    }

    #[tokio::test]
    async fn clicking_a_heading_that_opens_is_still_a_row_worth_clicking() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        drawn(&mut app);

        // Now Playing is a heading with a list behind it, and home opens with the cursor
        // below it rather than on it.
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

        // The detail pane, which shows what is selected rather than offering rows.
        app.on_mouse(at(60, 3));
        assert_eq!(app.screen().unwrap().state.selected(), before);
    }

    #[tokio::test]
    async fn the_wheel_moves_the_cursor_by_a_few_rows_either_way() {
        let (mut app, _rx) = test_app();
        fill_home(&mut app);
        drawn(&mut app);

        // Home arrives with the cursor on row three, and a notch is three rows.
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
            container: container(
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
        assert_eq!(app.screen().unwrap().title, "plexmpv");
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

        // The prompt has to be closed first, since an open one takes the mouse whole.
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

        // The gap between two names is the separator, and the space past the last name is
        // header rather than trail; neither is a way anywhere.
        app.on_mouse(at(10, 0));
        app.on_mouse(at(40, 0));
        assert_eq!(app.stack.len(), 2);
    }
}
