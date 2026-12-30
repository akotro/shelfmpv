use std::sync::atomic::{AtomicU64, Ordering};

use ratatui::widgets::ListState;

use crate::event::Source;
use crate::media::{Item, Letter, Listing, ServerId, Sort};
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
        /// The server it belongs to, shown after the title where that is not obvious.
        name: Option<String>,
        key: Option<(ServerId, Listing)>,
    },
    Section {
        server: ServerId,
        key: String,
        title: String,
        kind: String,
    },
    Item(Item),
    Server {
        kind: Backend,
        /// Missing on the row for every Plex server at once.
        id: Option<String>,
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

pub(crate) fn with_name(title: &str, name: Option<&str>) -> String {
    match name {
        Some(name) => format!("{title} · {name}"),
        None => title.into(),
    }
}

impl Row {
    pub fn label(&self) -> String {
        match self {
            Row::Header { title, name, .. } => with_name(title, name.as_deref()),
            Row::Section { title, .. } => title.clone(),
            Row::Item(item) => item.display_title(),
            Row::Server { name, .. } => name.clone(),
            Row::Choice { title, .. } => title.clone(),
        }
    }

    pub fn shelf(&self) -> Option<&Listing> {
        match self {
            Row::Header { key, .. } => key.as_ref().map(|(_, listing)| listing),
            _ => None,
        }
    }

    fn lands(&self) -> bool {
        !matches!(self, Row::Header { key: None, .. })
    }

    pub(crate) fn is_same(&self, other: &Row) -> bool {
        match (self, other) {
            (Row::Item(a), Row::Item(b)) if a.id.is_some() => {
                a.keys().any(|key| b.stands_for(&key))
            }
            (
                Row::Section {
                    server: from, key, ..
                },
                Row::Section {
                    server, key: other, ..
                },
            ) => (from, key) == (server, other),
            (
                Row::Header {
                    title: a,
                    key: from,
                    ..
                },
                Row::Header { title: b, key, .. },
            ) => {
                let server = |key: &Option<(ServerId, _)>| key.as_ref().map(|(server, _)| *server);
                a == b && server(from) == server(key)
            }
            (Row::Server { id: a, .. }, Row::Server { id: b, .. }) => a == b,
            (Row::Choice { pick: a, .. }, Row::Choice { pick: b, .. }) => a == b,
            _ => {
                std::mem::discriminant(self) == std::mem::discriminant(other)
                    && self.label() == other.label()
            }
        }
    }
}

/// Every row under a heading of this title that is the same thing as `wanted`: a playlist can hold
/// one twice, and home can list one on several shelves. A heading is under itself, so that what
/// comes before it does not matter.
fn places<'a>(
    rows: impl Iterator<Item = &'a Row>,
    heading: Option<&Row>,
    wanted: &Row,
) -> Vec<usize> {
    let title = |row: &Row| match row {
        Row::Header { title, .. } => Some(title.clone()),
        _ => None,
    };
    let heading = heading.and_then(title);
    let mut under = None;
    let mut found = Vec::new();
    for (index, row) in rows.enumerate() {
        under = title(row).or(under);
        if under == heading && row.is_same(wanted) {
            found.push(index);
        }
    }
    found
}

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

pub struct Screen {
    pub id: u64,
    pub server: ServerId,
    pub title: String,
    pub source: Source,
    pub rows: Vec<Row>,
    /// Each copy behind the folded rows as its own server has it. Home keeps its own.
    pub(crate) copies: Vec<Item>,
    /// The servers that did not answer for all of this list.
    pub(crate) missing: Vec<String>,
    pub state: ListState,
    /// The viewer has moved the cursor or filtered, even if its row has come to the top since.
    pub(crate) touched: bool,
    pub total: i64,
    pub loading_more: bool,
    pub paged: usize,
    pub filter: Option<String>,
    pub view: Vec<usize>,
}

impl Screen {
    pub(crate) fn new(
        server: ServerId,
        title: String,
        source: Source,
        rows: Vec<Row>,
        total: i64,
    ) -> Self {
        let paged = rows
            .iter()
            .filter(|row| matches!(row, Row::Item(_)))
            .count();
        let mut screen = Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            server,
            title,
            source,
            rows,
            copies: Vec::new(),
            missing: Vec::new(),
            state: ListState::default(),
            touched: false,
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
        let filter = filter.filter(|f| !f.is_empty());
        self.touched |= filter != self.filter;
        self.filter = filter;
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

    /// Take the place of an older copy: its filter, and the row it was on wherever that has
    /// gone, or whatever is where it was. `heirs` are headings that are gone, each with one that
    /// has its rows now.
    pub(crate) fn succeed(&mut self, old: &Screen, heirs: &[(Row, Row)]) {
        self.id = old.id;
        self.filter = old.filter.clone();
        self.refresh_view();
        let Some(position) = old.state.selected().filter(|_| !old.is_waiting()) else {
            self.touched = old.touched;
            return;
        };
        self.select_near(self.find(old, position, heirs).unwrap_or(position));
        self.touched = old.touched;
    }

    fn find(&self, old: &Screen, position: usize, heirs: &[(Row, Row)]) -> Option<usize> {
        let wanted = old.visible().nth(position)?;
        let above = old.visible().take(position + 1);
        let heading = above.filter(|row| matches!(row, Row::Header { .. })).last();
        let nth = places(old.visible().take(position), heading, wanted).len();
        let now = places(self.visible(), heading, wanted);
        if let Some(at) = now.get(nth).or(now.last()) {
            return Some(*at);
        }
        let heirs = (heirs.iter())
            .filter(|(gone, _)| {
                // One server can call several shelves the same.
                heading.is_some_and(|above| above.is_same(gone) && above.shelf() == gone.shelf())
            })
            .map(|(_, heir)| heir);
        let under = |heir| places(self.visible(), Some(heir), wanted).first().copied();
        let itself = |heir| self.visible().position(|row| row.is_same(heir));
        heirs
            .clone()
            .find_map(under)
            .or_else(|| heirs.clone().find_map(itself))
    }

    /// No row but headings so far, and the viewer has not chosen one of them.
    pub(crate) fn is_waiting(&self) -> bool {
        let at = self.state.selected();
        !self.touched && at.is_none_or(|at| self.is_header(at))
    }

    /// A heading only if there is nothing else.
    pub(crate) fn select_first(&mut self) {
        let first = (0..self.view.len()).find(|&i| !self.is_header(i));
        let heading = || (0..self.view.len()).find(|&i| self.lands(i));
        self.state.select(first.or_else(heading));
        self.reveal_heading();
    }

    pub(crate) fn select_near(&mut self, position: usize) {
        self.touched = true;
        let after = (position..self.view.len()).find(|&i| self.lands(i));
        match after.or_else(|| (0..self.view.len()).rfind(|&i| self.lands(i))) {
            Some(i) => {
                self.state.select(Some(i));
                self.reveal_heading();
            }
            None => self.select_first(),
        }
    }

    pub(crate) fn select_last(&mut self) {
        self.touched = true;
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
            self.touched = true;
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
                name: None,
                key: None,
            },
            item("Solaris"),
            item("Stalker"),
            Row::Header {
                title: "All Movies".into(),
                name: None,
                key: None,
            },
            item("Andrei Rublev"),
            item("Mirror"),
        ];
        Screen::new(
            ServerId::default(),
            "Movies".into(),
            Source::Section("1".into()),
            rows,
            4,
        )
    }

    fn listed(ids: &[&str]) -> Screen {
        let rows = ids
            .iter()
            .map(|id| {
                Row::Item(Item {
                    id: Some((*id).into()),
                    title: Some(format!("Film {id}")),
                    ..Item::default()
                })
            })
            .collect();
        Screen::new(
            ServerId::default(),
            "Mix".into(),
            Source::Playlist("7".into()),
            rows,
            0,
        )
    }

    fn after(old: &Screen, ids: &[&str]) -> Option<usize> {
        let mut new = listed(ids);
        new.succeed(old, &[]);
        new.state.selected()
    }

    #[test]
    fn a_refresh_follows_the_row_the_viewer_was_on() {
        let mut old = listed(&["a", "b", "c", "b"]);
        old.select_near(1);
        assert_eq!(after(&old, &["c", "a", "b", "b"]), Some(2), "it moved");
        assert_eq!(after(&old, &["a", "c", "d"]), Some(1), "it went");
        old.select_near(3);
        assert_eq!(after(&old, &["b", "a", "c", "b"]), Some(3), "the second b");
        assert_eq!(after(&old, &["b", "a", "c"]), Some(0), "the only b left");
        assert_eq!(after(&old, &["a", "c"]), Some(1), "the end, not the top");
        assert_eq!(after(&old, &[]), None);
    }

    #[test]
    fn a_refresh_does_not_take_another_servers_row_for_the_one_left() {
        let film = |server| {
            Row::Item(Item {
                server: ServerId(server),
                id: Some("55".into()),
                ..Item::default()
            })
        };
        let library = |server| Row::Section {
            server: ServerId(server),
            key: "1".into(),
            title: "Movies".into(),
            kind: "movie".into(),
        };
        let heading = |server| Row::Header {
            title: "Playlists".into(),
            name: None,
            key: Some((ServerId(server), Listing::new("/playlists"))),
        };
        let screen = |rows| Screen::new(ServerId(0), "Mix".into(), Source::Home, rows, 0);
        for (first, second) in [
            (film(0), film(1)),
            (library(0), library(1)),
            (heading(0), heading(1)),
        ] {
            let mut old = screen(vec![second.clone()]);
            old.select_near(0);
            let mut new = screen(vec![first, second]);
            new.succeed(&old, &[]);
            assert_eq!(new.state.selected(), Some(1));
        }
    }

    #[test]
    fn a_refresh_keeps_the_filter() {
        let mut old = listed(&["a1", "b1", "a2"]);
        old.set_filter(Some("a".into()));
        old.select_last();
        let mut new = listed(&["b1", "b2", "a0", "a1", "a2"]);
        new.succeed(&old, &[]);
        assert_eq!(new.view, [2, 3, 4]);
        assert_eq!(new.state.selected(), Some(2));
    }

    #[test]
    fn a_row_is_looked_for_under_its_own_heading() {
        let mut old = shelved();
        old.select_near(1);
        let mut new = shelved();
        new.rows.remove(1);
        let Row::Item(item) = &mut new.rows[4] else {
            panic!("a film");
        };
        item.title = Some("Solaris".into());
        new.refresh_view();
        new.succeed(&old, &[]);
        assert_eq!(new.state.selected(), Some(1), "not the other shelf's copy");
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
