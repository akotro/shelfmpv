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

/// The address without its user name and password, for messages and logs.
pub fn shown(address: &str) -> String {
    if !address.contains('@') {
        return address.to_string();
    }
    let stripped = url::Url::parse(address).ok().and_then(|mut url| {
        url.set_username("").ok()?;
        url.set_password(None).ok()?;
        Some(url.as_str().trim_end_matches('/').to_string())
    });
    stripped.unwrap_or_else(|| "<unreadable address>".into())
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

    #[test]
    fn an_address_is_shown_without_its_credentials() {
        for (address, expected) in [
            ("https://Jf.example:443", "https://Jf.example:443"),
            (
                "http://user:secret@10.0.0.2:8096/jf",
                "http://10.0.0.2:8096/jf",
            ),
            ("https://user@jf.example", "https://jf.example"),
            ("https://user:p%40ss@jf.example", "https://jf.example"),
            ("http://user:sec/ret@jf.example", "<unreadable address>"),
            ("user:sec://ret@jf.example", "<unreadable address>"),
        ] {
            assert_eq!(shown(address), expected);
        }
    }
}
