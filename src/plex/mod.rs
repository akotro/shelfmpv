pub mod auth;
pub mod client;
mod de;
pub mod discover;
pub mod events;
pub mod timeline;
mod wire;

pub use client::{Http, Page, Server, Wanted};

/// One Plex answer, read by the same parser everything fetched goes through. For
/// whoever starts from Plex's own JSON - the integration tests, chiefly - since the shape
/// it arrives in is private to this module. One door per thing an answer can be read as.
pub fn page(json: &str) -> serde_json::Result<crate::media::PageItems> {
    wire::Container::parse(json).map(wire::Container::page)
}

pub fn shelves(json: &str) -> serde_json::Result<Vec<crate::media::Shelf>> {
    wire::Container::parse(json).map(wire::Container::shelves)
}

pub fn sections(json: &str) -> serde_json::Result<Vec<crate::media::Section>> {
    wire::Container::parse(json).map(wire::Container::sections)
}

/// A whole Plex answer, for tests outside this module that want to start from a response
/// Plex really sends rather than from a model built by hand. Nothing but tests may hold
/// one: the rest of the program only ever sees what it becomes.
#[cfg(test)]
pub(crate) use wire::Container;
