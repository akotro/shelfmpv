use std::time::Duration;

use ratatui::crossterm::event::{self, Event};
use tokio::sync::mpsc;

use crate::cast;
use crate::details::Detail;
use crate::media::events::News;
use crate::media::{Choice, Facet, Letter, Listing, PageItems, Section, Shelf, Sort};
use crate::playback::Kind;
use crate::plex::timeline::Slot;
use crate::screen::Row;
use crate::server::Server;

const TICK: Duration = Duration::from_millis(250);

/// Everything that can drive a redraw.
pub enum Msg {
    Input(Event),
    Loaded(Box<Load>),
    Failed(String),
    Playback(Playback),
    /// Another device is driving us.
    Cast(cast::Remote),
    /// Artwork for a rating key, already decoded so the UI thread only has to encode it
    /// for the terminal.
    Poster(String, Box<image::DynamicImage>),
    /// The whole of an item whose listing described only part of it, together with what
    /// it is made of where it is a container rather than a file.
    Details(Box<Detail>),
    /// What the server at `base` is called. Not a `Loaded`, which ends a load the
    /// spinner is waiting on and clears the status line; asking a name does neither.
    Named {
        base: String,
        name: String,
    },
    /// A write landed on the server, so what home is showing is now out of date.
    Refresh,
    /// A session somewhere on the server moved on without settling - someone is part way
    /// through something. Distinct from `Refresh` because it is worth acting on only where
    /// sessions are what is being looked at: it arrives every few seconds for as long as
    /// anybody is watching anything.
    Sessions,
    Tick,
}

/// Which screens a backend's news is worth waking. Settled news may be showing anywhere,
/// so it refreshes everything; a session part way through only changes the list of what is
/// playing. The mapping lives here rather than with the news so that a backend reading its
/// own change feed never has to know what this app draws.
impl From<News> for Msg {
    fn from(news: News) -> Self {
        match news {
            News::Settled => Msg::Refresh,
            News::Playing => Msg::Sessions,
        }
    }
}

/// Progress of the mpv session, for the status bar and the watch markers.
#[derive(Debug, Clone, PartialEq)]
pub enum Playback {
    /// A new entry is on screen. Sent again each time the playlist moves on, because
    /// to everything downstream that is the start of a different item.
    Started {
        title: String,
        id: String,
        key: String,
        kind: Kind,
        duration_ms: i64,
        /// Where this sits in the server's play queue, when it was reached through one.
        queued: Option<Slot>,
    },
    /// The play queue, which arrives a moment after playback starts because building one
    /// is a round trip. Nothing about what is playing changes; only what follows it.
    Queued(Option<Slot>),
    Progress {
        position_ms: i64,
        duration_ms: i64,
        paused: bool,
    },
    /// An episode finished but the player lives on, having moved to the next entry in
    /// the playlist. Distinct from `Ended` because tearing the player down here would
    /// drop the handle that keeps mpv alive.
    Advanced {
        id: String,
        position_ms: i64,
        duration_ms: i64,
    },
    Ended {
        id: String,
        position_ms: i64,
        duration_ms: i64,
        /// Which playback this is the end of. A playback that has been replaced still has
        /// a task finishing behind it, and its ending must not be taken for its
        /// successor's.
        epoch: Epoch,
    },
    Failed {
        error: String,
        epoch: Epoch,
    },
}

/// Which playback something is about. Handed out by whoever starts one and echoed back by
/// the task running it, so an ending can be told from a *later* playback's ending - which
/// naming the item cannot do, since restarting the same item at a different quality is
/// exactly the case that needs telling apart.
pub type Epoch = u64;

/// A facet narrowed to one of its values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Narrowing {
    /// The query parameter: `genre`.
    pub param: String,
    /// The value it takes: `13201`, or `1` for a yes-or-no facet.
    pub value: String,
    /// What to call it on screen: `Action`.
    pub label: String,
}

/// A section's list as it is currently narrowed and ordered.
///
/// The parts are held separately rather than as a finished path so that picking a sort
/// replaces the sort instead of appending a second `sort=`, and so a sort survives a
/// change of filter. The backend puts them back together, since the query is its to
/// spell.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Refine {
    pub section: String,
    /// The library's own name, kept so the title can be rebuilt as choices change.
    pub library: String,
    pub sort: Option<Sort>,
    pub filter: Option<Narrowing>,
    /// Which letter of the index, if the list has been jumped into.
    pub letter: Option<Letter>,
}

impl Refine {
    pub fn new(section: String, library: String) -> Self {
        Self {
            section,
            library,
            sort: None,
            filter: None,
            letter: None,
        }
    }

    /// The library's name with the narrowing spelled out, so the screen says what it is
    /// showing rather than just "Movies" for a list that is nothing like all of it.
    pub fn title(&self) -> String {
        let mut title = self.library.clone();
        if let Some(letter) = &self.letter {
            title.push_str(" · ");
            title.push_str(&letter.label);
        }
        if let Some(filter) = &self.filter {
            title.push_str(" · ");
            title.push_str(&filter.label);
        }
        if let Some(sort) = &self.sort {
            title.push_str(" by ");
            title.push_str(&sort.label);
        }
        title
    }
}

impl Source {
    /// Whether this screen is a refinement of a library's list or one of the menus that
    /// sets one up. All of it is a detour from the library, replaced rather than stacked
    /// on, so that escaping from a sorted list goes back to the library and not through
    /// every menu that led there.
    pub fn is_refinement(&self) -> bool {
        matches!(
            self,
            Source::Refined(_)
                | Source::Sorts(_)
                | Source::Filters(_)
                | Source::Letters(_)
                | Source::Values { .. }
        )
    }
}

/// Where a screen's rows come from. Doubles as the request description.
#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    Home,
    Section(String),
    Children(String),
    /// A shelf opened out into the full list it was a window onto. Where that list is,
    /// and in what words, is the server's business rather than ours.
    Listing(Listing),
    /// What is on one playlist, by its id. Named rather than left as the path it resolves
    /// to, because playing out of a playlist has to say which playlist it was.
    Playlist(String),
    Search(String),
    /// The quality ladder. Local like the server list: the choices are ours rather than
    /// the server's, so there is nothing to fetch and nothing to page.
    Quality,
    /// The server list. Not fetched from a server at all, so it never paginates.
    Servers,
    /// What is playing on the server right now. A handful of rows at most, handed over
    /// whole, and the one screen worth rebuilding as the server reports it.
    Sessions,
    /// A section narrowed or reordered. Carries the whole refinement rather than just the
    /// path it resolves to, so the menus stay reachable from the result.
    Refined(Refine),
    /// A section's sort menu, over whatever refinement is in force.
    Sorts(Refine),
    /// A section's facet menu.
    Filters(Refine),
    /// A section's letter index.
    Letters(Refine),
    /// The values behind one facet.
    Values {
        refine: Refine,
        /// The parameter that picking a value here will set.
        param: String,
        /// Where the values are listed.
        key: Listing,
    },
}

// Variant sizes differ a lot, but these are one-shot messages.
#[allow(clippy::large_enum_variant)]
pub enum Load {
    // Home's three parts are fetched separately so the quick ones paint straight away
    // instead of waiting on the shelves, which are by far the slowest.
    ContinueWatching(PageItems),
    /// The shelves the server wants on its home screen, in its order.
    Promoted(Vec<Shelf>),
    Libraries(Vec<Section>),
    Screen {
        title: String,
        source: Source,
        page: PageItems,
    },
    /// What a search found: not one list but a shelf per kind of thing that matched.
    Results {
        title: String,
        source: Source,
        shelves: Vec<Shelf>,
    },
    /// One of the menus over a library. Typed rather than a container, because what a sort
    /// or a facet is cannot be read off a response without knowing the server that sent it.
    Menu {
        title: String,
        source: Source,
        menu: Menu,
    },
    Library {
        title: String,
        section: String,
        shelves: Vec<Shelf>,
        page: PageItems,
    },
    /// The screen that asked, so a page that outlived it can be dropped instead of
    /// appended at an offset the screen on top no longer has.
    Page {
        screen: u64,
        page: PageItems,
    },
    /// An item to start at a given point rather than wherever Plex left it: what a
    /// remote controller asked for, or what was already playing when the quality
    /// changed under it.
    StartAt {
        page: PageItems,
        offset_ms: i64,
    },
    /// What a remote controller asked for, found.
    Chosen {
        page: PageItems,
        chosen: Box<crate::cast::Chosen>,
    },
    /// Every server there is to switch to, already made into the switcher's rows.
    Servers(Vec<Row>),
    /// A different server, already reached and written down.
    Switched {
        server: Box<Server>,
        id: String,
        name: String,
        /// A Plex cast target started for the new server, where there was none to point
        /// at it: switching from Jellyfin, or after one failed to start.
        cast: Option<cast::plex::Cast>,
    },
}

/// A short list of choices the server hands over whole. Which menu it is says how to
/// draw it, so the screen does not have to work that out from its source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Menu {
    Sorts(Vec<Sort>),
    Facets(Vec<Facet>),
    Letters(Vec<Letter>),
    /// One facet's values.
    Values(Vec<Choice>),
}

/// `event::read` blocks, so it gets its own OS thread rather than a runtime worker.
pub fn spawn_input(tx: mpsc::Sender<Msg>) {
    std::thread::spawn(move || {
        while let Ok(ev) = event::read() {
            if tx.blocking_send(Msg::Input(ev)).is_err() {
                break;
            }
        }
    });
}

pub fn spawn_ticks(tx: mpsc::Sender<Msg>) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(TICK);
        loop {
            interval.tick().await;
            if tx.send(Msg::Tick).await.is_err() {
                break;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn movies() -> Refine {
        Refine::new("1".into(), "Movies".into())
    }

    fn by_added() -> Sort {
        Sort {
            key: "addedAt".into(),
            label: "Date Added".into(),
            descending_by_default: true,
        }
    }

    fn action() -> Narrowing {
        Narrowing {
            param: "genre".into(),
            value: "13201".into(),
            label: "Action".into(),
        }
    }

    fn letter_a() -> Letter {
        Letter {
            key: "A".into(),
            label: "A".into(),
        }
    }

    /// The point of the title is that a list which is nothing like all of a library does
    /// not claim to be the library, so every choice in force has to show up in it.
    #[test]
    fn the_title_spells_out_whatever_has_been_chosen() {
        assert_eq!(movies().title(), "Movies");

        let sorted = Refine {
            sort: Some(by_added()),
            ..movies()
        };
        assert_eq!(sorted.title(), "Movies by Date Added");

        let narrowed = Refine {
            filter: Some(action()),
            ..movies()
        };
        assert_eq!(narrowed.title(), "Movies \u{b7} Action");

        let both = Refine {
            sort: Some(by_added()),
            filter: Some(action()),
            ..movies()
        };
        assert_eq!(both.title(), "Movies \u{b7} Action by Date Added");

        let lettered = Refine {
            letter: Some(letter_a()),
            ..movies()
        };
        assert_eq!(lettered.title(), "Movies \u{b7} A");

        let everything = Refine {
            letter: Some(letter_a()),
            filter: Some(action()),
            sort: Some(by_added()),
            ..movies()
        };
        assert_eq!(
            everything.title(),
            "Movies \u{b7} A \u{b7} Action by Date Added"
        );
    }

    #[test]
    fn the_menus_and_their_result_all_count_as_a_detour_from_the_library() {
        assert!(Source::Refined(movies()).is_refinement());
        assert!(Source::Sorts(movies()).is_refinement());
        assert!(Source::Filters(movies()).is_refinement());
        assert!(Source::Letters(movies()).is_refinement());
        assert!(Source::Values {
            refine: movies(),
            param: "genre".into(),
            key: Listing::new("/library/sections/1/genre"),
        }
        .is_refinement());

        assert!(!Source::Section("1".into()).is_refinement());
        assert!(!Source::Home.is_refinement());
        assert!(!Source::Listing(Listing::new("/hubs/x")).is_refinement());
    }
}
