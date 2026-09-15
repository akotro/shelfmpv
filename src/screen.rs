//! The list on screen: its rows, its filter, and where the cursor is.
//!
//! Deliberately knows nothing about how rows are fetched or what happens when one is
//! chosen; it is a list with a cursor that `App` drives.

use std::sync::atomic::{AtomicU64, Ordering};

use ratatui::widgets::ListState;

use crate::event::Source;
use crate::plex::models::Metadata;

// Most rows are items, so boxing the big variant would not buy anything.
#[allow(clippy::large_enum_variant)]
#[derive(Clone)]
pub enum Row {
    Header(String),
    Section {
        key: String,
        title: String,
        kind: String,
    },
    Item(Metadata),
    /// A server to switch to, from the Tab list.
    Server {
        id: String,
        name: String,
        /// The one already in use, so the list can say which.
        current: bool,
    },
}

/// A one-line text prompt. `Filter` narrows the rows already on screen as you type;
/// `Search` asks the server, and only does anything on Enter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    pub kind: PromptKind,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    Filter,
    Search,
}

impl PromptKind {
    pub fn sigil(self) -> &'static str {
        match self {
            PromptKind::Filter => "/",
            PromptKind::Search => "search: ",
        }
    }
}

impl Row {
    pub fn label(&self) -> String {
        match self {
            Row::Header(title) => title.clone(),
            Row::Section { title, .. } => title.clone(),
            Row::Item(item) => item.display_title(),
            Row::Server { name, .. } => name.clone(),
        }
    }
}

/// Screens are told apart by identity, not by what they show: two screens can carry the
/// same source, and a page fetched for one must not land in the other.
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

pub struct Screen {
    pub id: u64,
    pub title: String,
    pub source: Source,
    pub rows: Vec<Row>,
    pub state: ListState,
    pub total: i64,
    pub loading_more: bool,
    /// How many items of the paginated tail are loaded. Not the same as `rows.len()`
    /// once shelves sit above the list, and it is this that drives the next offset.
    pub paged: usize,
    pub filter: Option<String>,
    /// Indices into `rows` that survive the filter, in order. The cursor indexes into
    /// this, not into `rows`, so everything on screen stays reachable.
    pub view: Vec<usize>,
}

impl Screen {
    pub(crate) fn new(title: String, source: Source, rows: Vec<Row>, total: i64) -> Self {
        let paged = rows
            .iter()
            .filter(|row| matches!(row, Row::Item(_)))
            .count();
        let mut screen = Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            title,
            source,
            rows,
            state: ListState::default(),
            total,
            loading_more: false,
            paged,
            filter: None,
            view: Vec::new(),
        };
        screen.refresh_view();
        screen.select_first();
        screen
    }

    /// Recompute which rows survive the filter. A header earns its place only if one of
    /// the rows beneath it matched, so filtering never leaves a group heading stranded.
    pub(crate) fn refresh_view(&mut self) {
        self.view = match self.filter.as_deref().map(str::to_lowercase) {
            None => (0..self.rows.len()).collect(),
            Some(needle) => {
                let mut view = Vec::new();
                let mut header = None;
                for (index, row) in self.rows.iter().enumerate() {
                    match row {
                        Row::Header(_) => header = Some(index),
                        _ => {
                            if row.label().to_lowercase().contains(&needle) {
                                view.extend(header.take());
                                view.push(index);
                            }
                        }
                    }
                }
                view
            }
        };

        let landed_on_a_real_row = self
            .selected()
            .is_some_and(|row| !matches!(row, Row::Header(_)));
        if !landed_on_a_real_row {
            self.select_first();
        }
    }

    pub(crate) fn set_filter(&mut self, filter: Option<String>) {
        self.filter = filter.filter(|f| !f.is_empty());
        self.refresh_view();
    }

    pub fn selected(&self) -> Option<&Row> {
        self.rows.get(*self.view.get(self.state.selected()?)?)
    }

    pub fn visible(&self) -> impl Iterator<Item = &Row> {
        self.view.iter().map(|&index| &self.rows[index])
    }

    fn is_header(&self, position: usize) -> bool {
        self.view
            .get(position)
            .is_some_and(|&index| matches!(self.rows[index], Row::Header(_)))
    }

    /// Pull the view up far enough to show the header sitting directly above the cursor.
    /// Ratatui scrolls only as far as it must to reveal the selected row, which leaves the
    /// heading that says what the row is scrolled off the top the moment you arrive from
    /// below. Groups are never empty, so this is at most one row of slack.
    fn reveal_heading(&mut self) {
        let Some(selected) = self.state.selected() else {
            return;
        };
        let mut top = selected;
        while top > 0 && self.is_header(top - 1) {
            top -= 1;
        }
        if self.state.offset() > top {
            *self.state.offset_mut() = top;
        }
    }

    pub(crate) fn select_first(&mut self) {
        self.state
            .select((0..self.view.len()).find(|&i| !self.is_header(i)));
        self.reveal_heading();
    }

    /// Land back on `position`, or as close after it as there is room for. Refreshing a
    /// screen must not move the cursor: marking an item watched drops it out of Continue
    /// Watching, and the row that slides up into its place is the one wanted next.
    pub(crate) fn select_near(&mut self, position: usize) {
        match (position..self.view.len()).find(|&i| !self.is_header(i)) {
            Some(i) => {
                self.state.select(Some(i));
                self.reveal_heading();
            }
            None => self.select_first(),
        }
    }

    pub(crate) fn select_last(&mut self) {
        self.state
            .select((0..self.view.len()).rfind(|&i| !self.is_header(i)));
        self.reveal_heading();
    }

    /// Move the cursor by `delta`, skipping over headers. A jump that overshoots lands on
    /// the last row it can reach rather than refusing to move: `ctrl-u` a few rows from
    /// the top should still get you to the top.
    pub(crate) fn move_by(&mut self, delta: isize) {
        if self.view.is_empty() {
            return;
        }
        let last = self.view.len() - 1;
        let from = self.state.selected().unwrap_or(0) as isize;
        let target = (from + delta).clamp(0, last as isize) as usize;

        // Headers cannot be sat on, so carry on past them in the direction of travel and
        // only turn back if that runs out of rows.
        let forwards = |from: usize| (from..=last).find(|&i| !self.is_header(i));
        let backwards = |from: usize| (0..=from).rfind(|&i| !self.is_header(i));
        let landed = if delta < 0 {
            backwards(target).or_else(|| forwards(target))
        } else {
            forwards(target).or_else(|| backwards(target))
        };

        if let Some(index) = landed {
            self.state.select(Some(index));
            self.reveal_heading();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two shelves, each a header followed by two items.
    fn shelved() -> Screen {
        let item = |title: &str| {
            Row::Item(Metadata {
                title: Some(title.into()),
                ..Metadata::default()
            })
        };
        let rows = vec![
            Row::Header("Recently Released Movies".into()),
            item("Solaris"),
            item("Stalker"),
            Row::Header("All Movies".into()),
            item("Andrei Rublev"),
            item("Mirror"),
        ];
        Screen::new("Movies".into(), Source::Section("1".into()), rows, 4)
    }

    #[test]
    fn coming_back_up_to_the_top_row_brings_its_heading_with_it() {
        let mut screen = shelved();
        screen.select_last();
        // What ratatui would have left behind after scrolling down a short list.
        *screen.state.offset_mut() = 5;

        while screen.state.selected() != Some(1) {
            screen.move_by(-1);
        }

        assert_eq!(
            screen.state.offset(),
            0,
            "the heading above the first row must be on screen with it"
        );
    }

    #[test]
    fn arriving_under_a_heading_from_below_shows_the_heading() {
        let mut screen = shelved();
        screen.select_last();
        *screen.state.offset_mut() = 5;

        // Row 4 is the first item of "All Movies", with its header directly above.
        screen.move_by(-1);

        assert_eq!(screen.state.selected(), Some(4));
        assert_eq!(screen.state.offset(), 3, "scrolled up onto the heading");
    }

    #[test]
    fn a_heading_already_in_view_does_not_drag_the_list_further_up() {
        let mut screen = shelved();
        *screen.state.offset_mut() = 0;
        screen.move_by(1);

        assert_eq!(screen.state.selected(), Some(2));
        assert_eq!(screen.state.offset(), 0);
    }

    #[test]
    fn a_jump_that_overshoots_the_top_lands_on_the_first_row_with_its_heading() {
        let mut screen = shelved();
        screen.select_last();
        *screen.state.offset_mut() = 5;

        screen.move_by(-10);

        assert_eq!(screen.state.selected(), Some(1), "clamped, not refused");
        assert_eq!(screen.state.offset(), 0);
    }

    #[test]
    fn a_jump_that_overshoots_the_bottom_lands_on_the_last_row() {
        let mut screen = shelved();
        screen.move_by(10);

        assert_eq!(screen.state.selected(), Some(5));
    }

    #[test]
    fn moving_up_onto_a_heading_carries_on_past_it() {
        let mut screen = shelved();
        screen.select_last();
        screen.move_by(-1);
        screen.move_by(-1);

        assert_eq!(
            screen.state.selected(),
            Some(2),
            "skipped the All Movies heading"
        );
    }

    #[test]
    fn screens_are_told_apart_even_when_they_show_the_same_thing() {
        assert_ne!(shelved().id, shelved().id);
    }
}
