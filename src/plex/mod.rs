pub mod auth;
pub mod client;
mod de;
pub mod events;
pub mod timeline;
mod wire;

pub use client::{Decision, Http, Page, Queue, Server, Wanted, PLAYLISTS, SESSIONS};
/// Still handed out whole, because nothing has been built yet to replace them: menus are
/// read straight off a `Directory` and home's shelves straight off a `Hub`. Phase 2 of
/// the Jellyfin work replaces both with typed shapes, and this line is the list of what
/// is left to do.
pub use wire::{Container, Directory, Hub};
