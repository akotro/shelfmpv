use std::time::Duration;

use ratatui::crossterm::event::{self, Event};
use tokio::sync::mpsc;

use crate::cast;
use crate::details::Detail;
use crate::playback::Kind;
use crate::plex::client::Resource;
use crate::plex::models::MediaContainer;
use crate::plex::timeline::Queued;
use crate::plex::Server;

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
    /// A write landed on the server, so what home is showing is now out of date.
    Refresh,
    /// A session somewhere on the server moved on without settling - someone is part way
    /// through something. Distinct from `Refresh` because it is worth acting on only where
    /// sessions are what is being looked at: it arrives every few seconds for as long as
    /// anybody is watching anything.
    Sessions,
    Tick,
}

/// Progress of the mpv session, for the status bar and the watch markers.
#[derive(Debug, Clone, PartialEq)]
pub enum Playback {
    /// A new entry is on screen. Sent again each time the playlist moves on, because
    /// to everything downstream that is the start of a different item.
    Started {
        title: String,
        rating_key: String,
        key: String,
        kind: Kind,
        duration_ms: i64,
        /// Where this sits in the server's play queue, when it was reached through one.
        queued: Option<Queued>,
    },
    /// The play queue, which arrives a moment after playback starts because building one
    /// is a round trip. Nothing about what is playing changes; only what follows it.
    Queued(Option<Queued>),
    Progress {
        position_ms: i64,
        duration_ms: i64,
        paused: bool,
    },
    /// An episode finished but the player lives on, having moved to the next entry in
    /// the playlist. Distinct from `Ended` because tearing the player down here would
    /// drop the handle that keeps mpv alive.
    Advanced {
        rating_key: String,
        position_ms: i64,
        duration_ms: i64,
    },
    Ended {
        rating_key: String,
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

/// An ordering picked from a section's sort menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sorting {
    /// What the server is told, direction included: `addedAt:desc`.
    pub key: String,
    /// What to call it on screen: `Date Added`.
    pub label: String,
}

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

/// A letter from a section's index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Letter {
    /// What the server calls it, already escaped: `%23` for the numerals bucket.
    pub key: String,
    /// What to show: `#`.
    pub label: String,
}

/// A section's list as it is currently narrowed and ordered.
///
/// The parts are held separately rather than as a finished path so that picking a sort
/// replaces the sort instead of appending a second `sort=`, and so a sort survives a
/// change of filter. `path` puts them back together.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Refine {
    pub section: String,
    /// The library's own name, kept so the title can be rebuilt as choices change.
    pub library: String,
    pub sort: Option<Sorting>,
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

    /// Where this list lives. Paging travels in headers, so the query string carries only
    /// the narrowing and the ordering.
    pub fn path(&self) -> String {
        // A letter is not a query parameter. Passed as one it is quietly ignored and the
        // whole section comes back, which reads like a working feature until counted.
        let mut path = match &self.letter {
            Some(letter) => format!(
                "/library/sections/{}/firstCharacter/{}",
                self.section, letter.key
            ),
            None => format!("/library/sections/{}/all", self.section),
        };
        let mut separator = '?';
        if let Some(filter) = &self.filter {
            path.push(separator);
            separator = '&';
            path.push_str(&filter.param);
            path.push('=');
            path.push_str(&filter.value);
        }
        if let Some(sort) = &self.sort {
            path.push(separator);
            path.push_str("sort=");
            path.push_str(&sort.key);
        }
        path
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
    /// A shelf opened out into the full list it was a window onto.
    Hub(String),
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
        key: String,
    },
}

// Variant sizes differ a lot, but these are one-shot messages.
#[allow(clippy::large_enum_variant)]
pub enum Load {
    // Home's three parts are fetched separately so the quick ones paint straight away
    // instead of waiting on the shelves, which are by far the slowest.
    ContinueWatching(MediaContainer),
    /// The shelves the server wants on its home screen, in its order.
    Promoted(MediaContainer),
    Libraries(MediaContainer),
    Screen {
        title: String,
        source: Source,
        container: MediaContainer,
    },
    Library {
        title: String,
        section: String,
        hubs: MediaContainer,
        container: MediaContainer,
    },
    /// The screen that asked, so a page that outlived it can be dropped instead of
    /// appended at an offset the screen on top no longer has.
    Page {
        screen: u64,
        container: MediaContainer,
    },
    /// An item to start at a given point rather than wherever Plex left it: what a
    /// remote controller asked for, or what was already playing when the quality
    /// changed under it.
    StartAt {
        container: MediaContainer,
        offset_ms: i64,
    },
    /// The account's servers, for the switcher.
    Servers {
        resources: Vec<Resource>,
        current: Option<String>,
    },
    /// A different server, already reached and written down.
    Switched {
        server: Box<Server>,
        id: String,
        name: String,
    },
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

    fn by_added() -> Sorting {
        Sorting {
            key: "addedAt:desc".into(),
            label: "Date Added".into(),
        }
    }

    fn action() -> Narrowing {
        Narrowing {
            param: "genre".into(),
            value: "13201".into(),
            label: "Action".into(),
        }
    }

    #[test]
    fn an_untouched_section_is_just_its_own_list() {
        assert_eq!(movies().path(), "/library/sections/1/all");
        assert_eq!(movies().title(), "Movies");
    }

    #[test]
    fn a_sort_and_a_filter_both_fit_in_the_one_query() {
        let refine = Refine {
            sort: Some(by_added()),
            filter: Some(action()),
            ..movies()
        };
        assert_eq!(
            refine.path(),
            "/library/sections/1/all?genre=13201&sort=addedAt:desc"
        );
        assert_eq!(refine.title(), "Movies \u{b7} Action by Date Added");
    }

    #[test]
    fn either_one_alone_still_opens_the_query_properly() {
        let sorted = Refine {
            sort: Some(by_added()),
            ..movies()
        };
        assert_eq!(sorted.path(), "/library/sections/1/all?sort=addedAt:desc");
        assert_eq!(sorted.title(), "Movies by Date Added");

        let narrowed = Refine {
            filter: Some(action()),
            ..movies()
        };
        assert_eq!(narrowed.path(), "/library/sections/1/all?genre=13201");
        assert_eq!(narrowed.title(), "Movies \u{b7} Action");
    }

    /// Changing one must not disturb the other: that is the whole reason the refinement
    /// is held in pieces rather than as the path it ends up as.
    #[test]
    fn replacing_the_filter_leaves_the_sort_where_it_was() {
        let mut refine = Refine {
            sort: Some(by_added()),
            filter: Some(action()),
            ..movies()
        };
        refine.filter = Some(Narrowing {
            param: "genre".into(),
            value: "9".into(),
            label: "Horror".into(),
        });
        assert_eq!(
            refine.path(),
            "/library/sections/1/all?genre=9&sort=addedAt:desc"
        );

        refine.filter = None;
        assert_eq!(refine.path(), "/library/sections/1/all?sort=addedAt:desc");
    }

    fn letter_a() -> Letter {
        Letter {
            key: "A".into(),
            label: "A".into(),
        }
    }

    /// A letter is a different list, not a narrowing of `/all`. Appending it as a query
    /// parameter returns the whole section, which counts as working until it is counted.
    #[test]
    fn a_letter_moves_the_list_rather_than_adding_to_the_query() {
        let refine = Refine {
            letter: Some(letter_a()),
            ..movies()
        };
        assert_eq!(refine.path(), "/library/sections/1/firstCharacter/A");
        assert_eq!(refine.title(), "Movies \u{b7} A");
    }

    #[test]
    fn the_numerals_bucket_keeps_the_escape_the_server_gave_it() {
        let refine = Refine {
            letter: Some(Letter {
                key: "%23".into(),
                label: "#".into(),
            }),
            ..movies()
        };
        assert_eq!(refine.path(), "/library/sections/1/firstCharacter/%23");
    }

    #[test]
    fn a_letter_still_takes_a_filter_and_a_sort_after_it() {
        let refine = Refine {
            letter: Some(letter_a()),
            filter: Some(action()),
            sort: Some(by_added()),
            ..movies()
        };
        assert_eq!(
            refine.path(),
            "/library/sections/1/firstCharacter/A?genre=13201&sort=addedAt:desc"
        );
        assert_eq!(
            refine.title(),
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
            key: "/library/sections/1/genre".into(),
        }
        .is_refinement());

        assert!(!Source::Section("1".into()).is_refinement());
        assert!(!Source::Home.is_refinement());
        assert!(!Source::Hub("/hubs/x".into()).is_refinement());
    }
}
