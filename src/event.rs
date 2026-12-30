use std::time::Duration;

use ratatui::crossterm::event::{self, Event};
use tokio::sync::mpsc;

use crate::cast;
use crate::connect::Reaching;
use crate::details::Detail;
use crate::media::events::News;
use crate::media::{
    Choice, Facet, Item, Key, Letter, Listing, PageItems, Section, ServerId, Shelf, Sort,
};
use crate::playback::Kind;
use crate::plex::timeline::Slot;
use crate::screen::Row;
use crate::server::Server;
use crate::state::{PlexAccount, PlexServer};

const TICK: Duration = Duration::from_millis(250);

/// Something from each of several servers, or from each of their libraries.
pub(crate) type PerServer<T> = Vec<(ServerId, T)>;

pub enum Msg {
    Input(Event),
    /// A load or its failure, from this one of the servers in use this many switches in.
    From(u64, ServerId, Box<Msg>),
    Loaded(Box<Load>),
    /// One of all the Plex servers answered, asked for this many switches in.
    Joined {
        switches: u64,
        known: PlexServer,
        server: crate::plex::Server,
    },
    Failed {
        /// What was asked for, if it was a screen.
        source: Option<Source>,
        error: anyhow::Error,
    },
    Marked {
        task: tokio::task::Id,
        /// Every copy that was written to, and what went wrong with it.
        copies: Vec<(Key, Option<anyhow::Error>)>,
    },
    Playback(Epoch, Playback),
    Cast(cast::Remote),
    Poster {
        round: u64,
        key: Key,
        image: Option<Box<image::DynamicImage>>,
    },
    Details {
        round: u64,
        key: Key,
        detail: Option<Box<Detail>>,
    },
    Named {
        base: String,
        name: String,
    },
    /// Something this server showed has changed.
    Refresh(ServerId),
    /// What is playing on this server has moved on.
    Sessions(ServerId),
    Tick,
}

impl Msg {
    pub(crate) fn news(server: ServerId, news: News) -> Self {
        match news {
            News::Settled => Msg::Refresh(server),
            News::Playing => Msg::Sessions(server),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Playback {
    Started {
        title: String,
        id: String,
        key: String,
        kind: Kind,
        position_ms: i64,
        duration_ms: i64,
        /// The id of the part that plays.
        version: Option<String>,
        queued: Option<Slot>,
    },
    Queued(Option<Slot>),
    Progress {
        position_ms: i64,
        duration_ms: i64,
        paused: bool,
    },
    Advanced {
        id: String,
        position_ms: i64,
        duration_ms: i64,
    },
    Ended {
        id: String,
        position_ms: i64,
        duration_ms: i64,
    },
    Failed(String),
}

/// Which playback, and the server it plays from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Epoch {
    pub count: u64,
    pub server: ServerId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Narrowing {
    pub param: String,
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Refine {
    /// For a list over all servers, the kind of its libraries.
    pub section: String,
    pub library: String,
    pub sort: Option<Sort>,
    pub filter: Option<Narrowing>,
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
    pub(crate) fn is_paged(&self) -> bool {
        matches!(
            self,
            Self::Section(_) | Self::Listing(_) | Self::Playlist(_) | Self::Refined(_)
        )
    }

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

#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    Home,
    Section(String),
    Children(String),
    Listing(Listing),
    Playlist(String),
    Search(String),
    /// Every library of this kind on every server, as one list.
    Everywhere(String),
    /// What is behind every server's shelf of this name, as one list.
    ShelfEverywhere(String),
    /// The libraries that are not pinned to home.
    MoreLibraries,
    Quality,
    Servers,
    Sessions,
    Refined(Refine),
    Sorts(Refine),
    Filters(Refine),
    Letters(Refine),
    Values {
        refine: Refine,
        param: String,
        key: Listing,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum HomePart {
    ContinueWatching,
    Shelves,
    Libraries,
    /// The shelves of the library with this id.
    Library(String),
}

#[allow(clippy::large_enum_variant)]
pub enum Load {
    ContinueWatching(PageItems),
    Promoted(Vec<Shelf>),
    /// The shelves of the library with this id.
    PromotedIn(String, Vec<Shelf>),
    Libraries(Vec<Section>),
    /// Why this part of home did not arrive.
    Missing(HomePart, anyhow::Error),
    Screen {
        title: String,
        source: Source,
        page: PageItems,
    },
    Results {
        title: String,
        source: Source,
        shelves: Vec<Shelf>,
    },
    /// What each server in use found, or why it did not say.
    Found {
        query: String,
        answers: PerServer<anyhow::Result<Vec<Shelf>>>,
    },
    /// Every item of each library or shelf that was asked, or why it did not say.
    Listed {
        title: String,
        source: Source,
        answers: PerServer<anyhow::Result<Vec<Item>>>,
    },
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
    /// What refreshing this screen brought back.
    Again {
        screen: u64,
        load: Box<Load>,
    },
    Page {
        screen: u64,
        start: i64,
        page: anyhow::Result<PageItems>,
    },
    StartAt {
        asked: u64,
        page: PageItems,
        version: Option<String>,
        offset_ms: i64,
    },
    Chosen {
        asked: u64,
        page: PageItems,
        chosen: Box<crate::cast::Chosen>,
    },
    Servers(Vec<Row>),
    Switched {
        server: Box<Server>,
        id: String,
        name: String,
        /// The Plex account as it was saved with this choice.
        account: Box<PlexAccount>,
        cast: Option<cast::plex::Cast>,
    },
    SwitchedToAll {
        reaching: Box<Reaching>,
        cast: Option<cast::plex::Cast>,
    },
    /// Every Plex server was tried. Holds the ones on the account, if plex.tv said.
    Reached(Option<Vec<PlexServer>>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Menu {
    Sorts(Vec<Sort>),
    Facets(Vec<Facet>),
    Letters(Vec<Letter>),
    Values(Vec<Choice>),
}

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
