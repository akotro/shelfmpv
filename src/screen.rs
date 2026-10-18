use std::sync::atomic::{AtomicU64, Ordering};

use ratatui::widgets::ListState;

use crate::event::Source;
use crate::media::{Item, Letter, Listing, Sort};
use crate::quality::Quality;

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

#[allow(clippy::large_enum_variant)]
#[derive(Clone)]
pub enum Row {
    Header {
        title: String,
        key: Option<Listing>,
    },
    Section {
        key: String,
        title: String,
        kind: String,
    },
    Item(Item),
    Server {
        kind: Backend,
        id: String,
        name: String,
        current: bool,
    },
    Choice {
        pick: Pick,
        title: String,
        current: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    Sort(Sort),
    Facet { param: String, key: Listing },
    Value { param: String, value: String },
    Letter(Letter),
    ClearSort,
    ClearFilter,
    ClearLetter,
    Quality(Quality),
}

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

    pub fn shelf(&self) -> Option<&Listing> {
        match self {
            Row::Header { key, .. } => key.as_ref(),
            _ => None,
        }
    }

    fn lands(&self) -> bool {
        !matches!(self, Row::Header { key: None, .. })
    }
}

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

pub struct Screen {
    pub id: u64,
    pub title: String,
    pub source: Source,
    pub rows: Vec<Row>,
    pub state: ListState,
    pub total: i64,
    pub loading_more: bool,
    pub paged: usize,
    pub filter: Option<String>,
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

    fn lands(&self, position: usize) -> bool {
        self.view
            .get(position)
            .is_some_and(|&index| self.rows[index].lands())
    }

    /// Ratatui reveals only the selected row, which can leave the heading above it scrolled off the top.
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

    pub(crate) fn move_by(&mut self, delta: isize) {
        if self.view.is_empty() {
            return;
        }
        let last = self.view.len() - 1;
        let from = self.state.selected().unwrap_or(0) as isize;
        let target = (from + delta).clamp(0, last as isize) as usize;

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
