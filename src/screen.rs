//! The list on screen: its rows, its filter, and where the cursor is.
//!
//! Deliberately knows nothing about how rows are fetched or what happens when one is
//! chosen; it is a list with a cursor that `App` drives.

use std::sync::atomic::{AtomicU64, Ordering};

use ratatui::widgets::ListState;

use crate::event::Source;
use crate::media::{Item, Letter, Listing, Sort};
use crate::quality::Quality;

/// Which kind of server a row in the Tab list is. The two are reached differently, and
/// their ids are each other's strangers, so a row has to say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Plex,
    Jellyfin,
}

impl std::fmt::Display for Backend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Backend::Plex => "plex",
            Backend::Jellyfin => "jellyfin",
        })
    }
}

// Most rows are items, so boxing the big variant would not buy anything.
#[allow(clippy::large_enum_variant)]
#[derive(Clone)]
pub enum Row {
    Header {
        title: String,
        /// Set when the shelf is a window onto a longer list. A heading with nothing
        /// here is a label rather than a place.
        key: Option<Listing>,
    },
    Section {
        key: String,
        title: String,
        kind: String,
    },
    Item(Item),
    /// A server to switch to, from the Tab list.
    Server {
        kind: Backend,
        id: String,
        name: String,
        /// The one already in use, so the list can say which.
        current: bool,
    },
    /// A line on the sort or filter menus. What picking it does is spelled out by `pick`
    /// rather than inferred from the screen it sits on.
    Choice {
        pick: Pick,
        title: String,
        /// Whether this is the choice already in force, so the menu can say so.
        current: bool,
    },
}

/// What picking a line on a menu does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    /// Order the list by this ordering, in whichever direction it is normally wanted.
    Sort(Sort),
    /// Open the list of values behind a facet.
    Facet {
        param: String,
        /// Where the values are listed.
        key: Listing,
    },
    /// Narrow by one value. A yes-or-no facet arrives here directly, since picking the
    /// facet is the whole of the choice.
    Value { param: String, value: String },
    /// Jump to a letter of the index.
    Letter(Letter),
    /// Go back to whatever order the server lists the section in.
    ClearSort,
    /// Drop the narrowing and list the whole section again.
    ClearFilter,
    /// Leave the letter index and take the section from the top.
    ClearLetter,
    /// Ask the server for this much of a file from here on. Unlike every other pick this
    /// is about playback rather than about a list, which is why it never reaches the
    /// refinement machinery.
    Quality(Quality),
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
            Row::Header { title, .. } => title.clone(),
            Row::Section { title, .. } => title.clone(),
            Row::Item(item) => item.display_title(),
            Row::Server { name, .. } => name.clone(),
            Row::Choice { title, .. } => title.clone(),
        }
    }

    /// The list this row opens onto, for rows that are a way somewhere.
    pub fn shelf(&self) -> Option<&Listing> {
        match self {
            Row::Header { key, .. } => key.as_ref(),
            _ => None,
        }
    }

    /// A heading with nowhere to go is a label, not a stop, and the cursor glides past
    /// it. One that opens a list is somewhere you can be.
    fn lands(&self) -> bool {
        !matches!(self, Row::Header { key: None, .. })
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
                        Row::Header { .. } => header = Some(index),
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

        let landed_on_a_real_row = self.selected().is_some_and(Row::lands);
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
            .is_some_and(|&index| matches!(self.rows[index], Row::Header { .. }))
    }

    /// Whether the cursor can come to rest here.
    fn lands(&self, position: usize) -> bool {
        self.view
            .get(position)
            .is_some_and(|&index| self.rows[index].lands())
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

    /// Arriving somewhere puts the cursor on something to watch rather than on a way to
    /// more things, even though a heading that opens can be moved onto afterwards.
    pub(crate) fn select_first(&mut self) {
        self.state
            .select((0..self.view.len()).find(|&i| !self.is_header(i)));
        self.reveal_heading();
    }

    /// Land back on `position`, or as close after it as there is room for. Refreshing a
    /// screen must not move the cursor: marking an item watched drops it out of Continue
    /// Watching, and the row that slides up into its place is the one wanted next.
    pub(crate) fn select_near(&mut self, position: usize) {
        match (position..self.view.len()).find(|&i| self.lands(i)) {
            Some(i) => {
                self.state.select(Some(i));
                self.reveal_heading();
            }
            None => self.select_first(),
        }
    }

    pub(crate) fn select_last(&mut self) {
        self.state
            .select((0..self.view.len()).rfind(|&i| self.lands(i)));
        self.reveal_heading();
    }

    /// Move the cursor by `delta`, skipping headings that go nowhere. A jump that
    /// overshoots lands on
    /// the last row it can reach rather than refusing to move: `ctrl-u` a few rows from
    /// the top should still get you to the top.
    pub(crate) fn move_by(&mut self, delta: isize) {
        if self.view.is_empty() {
            return;
        }
        let last = self.view.len() - 1;
        let from = self.state.selected().unwrap_or(0) as isize;
        let target = (from + delta).clamp(0, last as isize) as usize;

        // Carry on past anything unlandable in the direction of travel, and only turn
        // back if that runs out of rows.
        let forwards = |from: usize| (from..=last).find(|&i| self.lands(i));
        let backwards = |from: usize| (0..=from).rfind(|&i| self.lands(i));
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
            Row::Item(Item {
                title: Some(title.into()),
                ..Item::default()
            })
        };
        let rows = vec![
            Row::Header {
                title: "Recently Released Movies".into(),
                key: None,
            },
            item("Solaris"),
            item("Stalker"),
            Row::Header {
                title: "All Movies".into(),
                key: None,
            },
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
