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

pub fn base(typed: &str) -> String {
    let typed = typed.trim().trim_end_matches('/');
    match typed.contains("://") {
        true => typed.to_string(),
        false => format!("https://{typed}"),
    }
}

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
