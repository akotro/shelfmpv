//! Jellyfin: a server the viewer names by address and signs in to directly.
//!
//! Nothing from here but `Server`, `Http` and the sign-in steps is meant to be seen from
//! outside. What the server sends is read in `wire` and leaves as `media`'s vocabulary.

pub mod auth;
pub mod client;
pub mod events;
pub mod lan;
mod menus;
mod play;
mod profile;
mod wire;

pub use client::{Http, Server};
pub use wire::PublicInfo;

/// The address as the viewer gave it, made into one a request can be built on: a scheme
/// if none was typed, and no trailing slash for paths to be doubled against.
pub fn base(typed: &str) -> String {
    let typed = typed.trim().trim_end_matches('/');
    match typed.contains("://") {
        true => typed.to_string(),
        false => format!("https://{typed}"),
    }
}

/// One Jellyfin answer, read by the same parser everything fetched goes through. For the
/// integration tests, which start from the server's own JSON.
pub fn page(json: &str) -> serde_json::Result<crate::media::PageItems> {
    serde_json::from_str::<wire::QueryResult>(json).map(wire::QueryResult::page)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_address_gets_a_scheme_and_loses_its_slash() {
        assert_eq!(base("jellyfin.example/"), "https://jellyfin.example");
        assert_eq!(base(" http://10.0.0.2:8096 "), "http://10.0.0.2:8096");
        assert_eq!(
            base("https://example.org/jellyfin/"),
            "https://example.org/jellyfin"
        );
    }
}
