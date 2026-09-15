//! The list on screen: its rows, its filter, and where the cursor is.
//!
//! Deliberately knows nothing about how rows are fetched or what happens when one is
//! chosen; it is a list with a cursor that `App` drives.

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

pub struct Screen {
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

    pub(crate) fn select_first(&mut self) {
        self.state
            .select((0..self.view.len()).find(|&i| !self.is_header(i)));
    }

    /// Land back on `position`, or as close after it as there is room for. Refreshing a
    /// screen must not move the cursor: marking an item watched drops it out of Continue
    /// Watching, and the row that slides up into its place is the one wanted next.
    pub(crate) fn select_near(&mut self, position: usize) {
        match (position..self.view.len()).find(|&i| !self.is_header(i)) {
            Some(i) => self.state.select(Some(i)),
            None => self.select_first(),
        }
    }

    pub(crate) fn select_last(&mut self) {
        self.state
            .select((0..self.view.len()).rfind(|&i| !self.is_header(i)));
    }

    /// Move the cursor by `delta`, skipping over headers and stopping at the ends.
    pub(crate) fn move_by(&mut self, delta: isize) {
        let len = self.view.len() as isize;
        if len == 0 {
            return;
        }
        let mut index = self.state.selected().unwrap_or(0) as isize;
        loop {
            let next = index + delta;
            if next < 0 || next >= len {
                return;
            }
            index = next;
            if !self.is_header(index as usize) {
                break;
            }
        }
        self.state.select(Some(index as usize));
    }
}
