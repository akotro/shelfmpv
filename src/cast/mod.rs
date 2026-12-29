pub mod jellyfin;
pub mod plex;

use std::net::{IpAddr, Ipv4Addr};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::media::{Item, Track};
use crate::playback::{self, Pick};
use crate::settings::{flag, parsed, text};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bind: Option<IpAddr>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interface: Option<Ipv4Addr>,
}

impl Options {
    pub fn from_env() -> Result<Self> {
        Ok(Self {
            enabled: flag("SHELFMPV_CAST")?,
            name: text("SHELFMPV_CAST_NAME"),
            bind: parsed("SHELFMPV_CAST_BIND")?,
            port: parsed("SHELFMPV_CAST_PORT")?,
            interface: parsed("SHELFMPV_CAST_INTERFACE")?,
        })
    }

    #[must_use]
    pub fn overridden_by(self, top: Self) -> Self {
        Self {
            enabled: top.enabled.or(self.enabled),
            name: top.name.or(self.name),
            bind: top.bind.or(self.bind),
            port: top.port.or(self.port),
            interface: top.interface.or(self.interface),
        }
    }

    pub fn defaults() -> Self {
        Self {
            enabled: Some(true),
            name: Some(hostname()),
            bind: Some(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
            port: Some(plex::DEFAULT_PORT),
            interface: Some(Ipv4Addr::UNSPECIFIED),
        }
    }

    pub fn settle(self) -> Settings {
        let all = Self::defaults().overridden_by(self);
        Settings {
            enabled: all.enabled.expect("enabled has no default"),
            name: all.name.expect("name has no default"),
            bind: all.bind.expect("bind has no default"),
            port: all.port.expect("port has no default"),
            interface: all.interface.expect("interface has no default"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub enabled: bool,
    pub name: String,
    pub bind: IpAddr,
    pub port: u16,
    pub interface: Ipv4Addr,
}

pub(crate) fn hostname() -> String {
    gethostname::gethostname().to_string_lossy().into_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nav {
    Up,
    Down,
    Left,
    Right,
    Select,
    Back,
    Home,
}

pub(crate) const STEP_MS: i64 = 30_000;

#[derive(Debug, Clone, PartialEq)]
pub enum Remote {
    Play(Chosen),
    Add { ids: Vec<String>, next: bool },
    Stop,
    Player(playback::Command),
    Navigate(Nav),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Chosen {
    /// The identifier of the server `key` is on, if the controller named one.
    pub server: Option<String>,
    pub key: String,
    /// The controller's word wins over the server's resume point; 0 means the beginning.
    pub offset_ms: i64,
    pub queue: Option<(Vec<String>, usize)>,
    pub source: Option<String>,
    pub audio: Option<String>,
    pub subtitle: Option<Pick>,
}

impl Chosen {
    pub fn new(key: impl Into<String>, offset_ms: i64) -> Self {
        Self {
            server: None,
            key: key.into(),
            offset_ms,
            queue: None,
            source: None,
            audio: None,
            subtitle: None,
        }
    }

    pub fn apply(&self, item: &mut Item) {
        if let Some(source) = self.source.as_deref() {
            if item
                .media
                .iter()
                .any(|media| media.id.as_deref() == Some(source))
            {
                item.media
                    .retain(|media| media.id.as_deref() == Some(source));
            }
        }
        let streams = item
            .media
            .iter_mut()
            .flat_map(|media| media.parts.iter_mut())
            .flat_map(|part| part.streams.iter_mut());
        let streams: Vec<_> = streams.collect();
        let has = |kind: Track, id: &str| {
            streams
                .iter()
                .any(|stream| stream.kind == Some(kind) && stream.id.as_deref() == Some(id))
        };
        let audio = self.audio.as_deref().filter(|id| has(Track::Audio, id));
        let subtitle = match &self.subtitle {
            Some(Pick::Stream(id)) if !has(Track::Subtitle, id) => None,
            other => other.as_ref(),
        };
        for stream in streams {
            match (stream.kind, audio, subtitle) {
                (Some(Track::Audio), Some(id), _) => {
                    stream.selected = Some(stream.id.as_deref() == Some(id));
                }
                (Some(Track::Subtitle), _, Some(pick)) => {
                    stream.selected = Some(match pick {
                        Pick::Off => false,
                        Pick::Stream(id) => stream.id.as_deref() == Some(id.as_str()),
                    });
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{Media, Part, Stream};

    fn stream(kind: Track, id: &str, selected: bool) -> Stream {
        Stream {
            id: Some(id.into()),
            kind: Some(kind),
            selected: Some(selected),
            ..Default::default()
        }
    }

    fn version(id: &str) -> Media {
        Media {
            id: Some(id.into()),
            parts: vec![Part {
                streams: vec![
                    stream(Track::Audio, "1", true),
                    stream(Track::Audio, "2", false),
                    stream(Track::Subtitle, "3", true),
                    stream(Track::Subtitle, "4", false),
                ],
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn selected(item: &Item) -> Vec<&str> {
        item.media[0].parts[0]
            .streams
            .iter()
            .filter(|stream| stream.selected == Some(true))
            .filter_map(|stream| stream.id.as_deref())
            .collect()
    }

    #[test]
    fn a_controllers_choice_becomes_what_the_item_has_selected() {
        let mut item = Item {
            media: vec![version("big"), version("small")],
            ..Default::default()
        };
        Chosen {
            source: Some("small".into()),
            audio: Some("2".into()),
            subtitle: Some(Pick::Stream("4".into())),
            ..Chosen::new("x", 0)
        }
        .apply(&mut item);
        assert_eq!(item.media.len(), 1);
        assert_eq!(item.media[0].id.as_deref(), Some("small"));
        assert_eq!(selected(&item), ["2", "4"]);

        Chosen {
            subtitle: Some(Pick::Off),
            ..Chosen::new("x", 0)
        }
        .apply(&mut item);
        assert_eq!(selected(&item), ["2"], "the sound is left as it was");
    }

    #[test]
    fn a_choice_the_item_does_not_have_changes_nothing() {
        let mut item = Item {
            media: vec![version("only")],
            ..Default::default()
        };
        let before = item.clone();
        Chosen {
            source: Some("gone".into()),
            audio: Some("9".into()),
            subtitle: Some(Pick::Stream("9".into())),
            ..Chosen::new("x", 0)
        }
        .apply(&mut item);
        assert_eq!(item, before);
    }

    fn options(port: u16) -> Options {
        Options {
            port: Some(port),
            ..Default::default()
        }
    }

    #[test]
    fn every_cast_setting_has_a_default_to_fall_back_on() {
        let all = serde_json::to_value(Options::defaults()).expect("defaults serialise");
        let named = serde_json::to_value(Options {
            enabled: Some(true),
            name: Some("x".into()),
            bind: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            port: Some(1),
            interface: Some(Ipv4Addr::LOCALHOST),
        })
        .expect("a full layer serialises");

        let keys = |value: &serde_json::Value| {
            let mut keys: Vec<String> = value
                .as_object()
                .expect("an object")
                .keys()
                .cloned()
                .collect();
            keys.sort();
            keys
        };
        assert_eq!(
            keys(&all),
            keys(&named),
            "a setting with no default would panic on the first settle"
        );
    }

    #[test]
    fn casting_works_with_nothing_configured_anywhere() {
        let settings = Options::default().settle();

        assert!(settings.enabled, "casting is on unless turned off");
        assert_eq!(settings.port, plex::DEFAULT_PORT);
        assert_eq!(settings.bind, IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        assert_eq!(settings.interface, Ipv4Addr::UNSPECIFIED);
        assert!(
            !settings.name.is_empty(),
            "a player has to be called something"
        );
    }

    #[test]
    fn the_layer_on_top_wins() {
        let settled = options(1)
            .overridden_by(options(2))
            .overridden_by(options(3));

        assert_eq!(settled.port, Some(3));
    }

    #[test]
    fn a_layer_with_nothing_to_say_leaves_the_one_below_it_alone() {
        let settled = options(32501).overridden_by(Options::default());

        assert_eq!(settled.port, Some(32501));
    }

    #[test]
    fn layers_are_combined_field_by_field_rather_than_replacing_each_other() {
        let config = Options {
            name: Some("workshop".into()),
            port: Some(32501),
            ..Default::default()
        };
        let command_line = Options {
            bind: Some(Ipv4Addr::LOCALHOST.into()),
            ..Default::default()
        };

        let settings = config.overridden_by(command_line).settle();

        assert_eq!(settings.name, "workshop");
        assert_eq!(settings.port, 32501);
        assert_eq!(settings.bind, IpAddr::V4(Ipv4Addr::LOCALHOST));
    }

    #[test]
    fn turning_casting_off_is_not_undone_by_a_layer_that_says_nothing() {
        let off = Options {
            enabled: Some(false),
            ..Default::default()
        };

        assert!(!off.overridden_by(Options::default()).settle().enabled);
    }

    #[test]
    fn a_port_of_zero_is_a_request_not_a_refusal() {
        let settings = options(0).settle();

        assert!(settings.enabled);
        assert_eq!(settings.port, 0);
    }

    #[test]
    fn a_layer_with_nothing_to_say_about_casting_mentions_no_setting() {
        let written = serde_json::to_string(&Options::default()).unwrap();

        assert_eq!(
            written, "{}",
            "a null would count as mentioning the setting"
        );
    }

    #[test]
    fn casting_is_configured_in_the_config_file_by_name() {
        let options: Options = serde_json::from_str(
            r#"{"enabled":false,"name":"workshop","bind":"127.0.0.1","port":32501,"interface":"192.168.68.81"}"#,
        )
        .expect("a cast section parses");

        assert_eq!(
            options,
            Options {
                enabled: Some(false),
                name: Some("workshop".into()),
                bind: Some(Ipv4Addr::LOCALHOST.into()),
                port: Some(32501),
                interface: Some(Ipv4Addr::new(192, 168, 68, 81)),
            }
        );
    }

    // The environment is process-wide and shared, so one test sets all of it.
    #[test]
    fn casting_is_configured_in_the_environment() {
        for (name, value) in [
            ("SHELFMPV_CAST", "off"),
            ("SHELFMPV_CAST_NAME", "workshop"),
            ("SHELFMPV_CAST_BIND", "127.0.0.1"),
            ("SHELFMPV_CAST_PORT", "32501"),
            ("SHELFMPV_CAST_INTERFACE", "192.168.68.81"),
        ] {
            std::env::set_var(name, value);
        }
        assert_eq!(
            Options::from_env().expect("all of it is usable"),
            Options {
                enabled: Some(false),
                name: Some("workshop".into()),
                bind: Some(Ipv4Addr::LOCALHOST.into()),
                port: Some(32501),
                interface: Some(Ipv4Addr::new(192, 168, 68, 81)),
            }
        );

        for on in ["1", "on", "yes", "true"] {
            std::env::set_var("SHELFMPV_CAST", on);
            assert_eq!(Options::from_env().unwrap().enabled, Some(true), "{on}");
        }
        for off in ["0", "off", "no", "false", "OFF"] {
            std::env::set_var("SHELFMPV_CAST", off);
            assert_eq!(Options::from_env().unwrap().enabled, Some(false), "{off}");
        }

        std::env::set_var("SHELFMPV_CAST", "maybe");
        assert!(Options::from_env()
            .unwrap_err()
            .to_string()
            .contains("on or off"));
        std::env::set_var("SHELFMPV_CAST", "");
        std::env::set_var("SHELFMPV_CAST_PORT", "no");
        assert!(Options::from_env()
            .unwrap_err()
            .to_string()
            .contains("SHELFMPV_CAST_PORT"));
        std::env::set_var("SHELFMPV_CAST_PORT", "70000");
        assert!(Options::from_env().is_err(), "a port has to fit in a port");
        std::env::set_var("SHELFMPV_CAST_BIND", "over there");
        assert!(Options::from_env().is_err());

        let names = [
            "SHELFMPV_CAST",
            "SHELFMPV_CAST_NAME",
            "SHELFMPV_CAST_BIND",
            "SHELFMPV_CAST_PORT",
            "SHELFMPV_CAST_INTERFACE",
        ];
        for name in names {
            std::env::set_var(name, "");
        }
        assert_eq!(Options::from_env().unwrap(), Options::default());

        for name in names {
            std::env::remove_var(name);
        }
        assert_eq!(Options::from_env().unwrap(), Options::default());
    }
}
