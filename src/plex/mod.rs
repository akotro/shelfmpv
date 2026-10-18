pub mod auth;
pub mod client;
mod de;
pub mod discover;
pub mod events;
pub mod timeline;
mod wire;

pub use client::{Http, Page, Server};

pub fn page(json: &str) -> serde_json::Result<crate::media::PageItems> {
    wire::Container::parse(json).map(wire::Container::page)
}

pub fn shelves(json: &str) -> serde_json::Result<Vec<crate::media::Shelf>> {
    wire::Container::parse(json).map(wire::Container::shelves)
}

pub fn sections(json: &str) -> serde_json::Result<Vec<crate::media::Section>> {
    wire::Container::parse(json).map(wire::Container::sections)
}
#[cfg(test)]
pub(crate) use wire::Container;
