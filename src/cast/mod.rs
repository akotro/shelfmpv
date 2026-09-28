//! Being something other devices can cast to.
//!
//! What a remote asks for is the same whichever server it came through: play this, pause,
//! go down the list. How it arrives is not. Plex controllers find a player over GDM and
//! talk to it over HTTP, which is [`plex`]; a Jellyfin controller never talks to the
//! player at all, and relays its commands through the server over the player's own event
//! socket.
//!
//! Commands arrive from outside but are never carried out here. They are posted to the
//! app as [`Msg::Cast`] and reach mpv by the same route a keypress does, so the task
//! that owns the mpv socket stays the only writer on it.
//!
//! [`Msg::Cast`]: crate::event::Msg::Cast

pub mod plex;

use std::net::{IpAddr, Ipv4Addr};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::playback;
use crate::settings::{flag, parsed, text};

/// What can be asked for about casting, at each of the places it can be asked: the
/// config file, the environment, the command line. Nothing is decided here, so a layer
/// with no opinion leaves the layer beneath it alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// What to call this player in cast menus. Defaults to the machine's hostname.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// What the control server listens on. Narrowing this to a loopback or a single
    /// interface is how a player is kept off the rest of the network.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bind: Option<IpAddr>,
    /// `0` asks the operating system for any free port, which is then the port
    /// announced, so two instances on one machine do not fight over it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Address of the interface to be discovered on, for a machine on more than one
    /// network. Defaults to letting the routing table choose.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interface: Option<Ipv4Addr>,
}

impl Options {
    pub fn from_env() -> Result<Self> {
        Ok(Self {
            enabled: flag("PLEXMPV_CAST")?,
            name: text("PLEXMPV_CAST_NAME"),
            bind: parsed("PLEXMPV_CAST_BIND")?,
            port: parsed("PLEXMPV_CAST_PORT")?,
            interface: parsed("PLEXMPV_CAST_INTERFACE")?,
        })
    }

    /// Anything `top` has an opinion about wins; the rest is left as it was.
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

    /// Every setting at its default, as a layer like any other. Kept this way for the
    /// same reason `settings::Options::defaults` is: so a default is a value that can be
    /// compared against and reported, not an `unwrap_or` buried in `settle`.
    pub fn defaults() -> Self {
        Self {
            enabled: Some(true),
            name: Some(hostname()),
            bind: Some(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
            port: Some(plex::DEFAULT_PORT),
            // Unspecified is not "nothing": it is what asks the routing table to choose.
            interface: Some(Ipv4Addr::UNSPECIFIED),
        }
    }

    pub fn settle(self) -> Settings {
        // Every field is filled by the layer underneath, so nothing here can be absent.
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

/// Casting as settled, with every layer consulted and the defaults filled in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub enabled: bool,
    pub name: String,
    pub bind: IpAddr,
    pub port: u16,
    pub interface: Ipv4Addr,
}

fn hostname() -> String {
    gethostname::gethostname().to_string_lossy().into_owned()
}

/// A press on a remote's direction pad. Advertising `navigation` and then ignoring it
/// is worse than not advertising it, so these drive the list the same way the keyboard
/// does.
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

/// What a remote controller has asked for.
#[derive(Debug, Clone, PartialEq)]
pub enum Remote {
    /// Play the item at this Plex key, from this offset. The queue it came from is not
    /// kept: the item's own siblings are a better playlist than a snapshot of one.
    Play {
        key: String,
        offset_ms: i64,
    },
    Stop,
    Player(playback::Command),
    Navigate(Nav),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(port: u16) -> Options {
        Options {
            port: Some(port),
            ..Default::default()
        }
    }

    /// `settle` unwraps rather than defaulting a second time, which is only sound while
    /// `defaults` fills every field. Building the struct exhaustively makes an added field
    /// a compile error - but not if someone reaches for `..Default::default()`, which
    /// would leave it absent and panic the first time anyone started plexmpv.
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

    /// Every field is layered on its own, so naming a player in the config file and
    /// picking a port on the command line do not have to be repeated together.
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

    /// Zero is how you ask for any free port, which is not the same as refusing to cast.
    #[test]
    fn a_port_of_zero_is_a_request_not_a_refusal() {
        let settings = options(0).settle();

        assert!(settings.enabled);
        assert_eq!(settings.port, 0);
    }

    #[test]
    fn a_config_file_with_nothing_to_say_about_casting_is_written_back_empty() {
        let written = serde_json::to_string(&Options::default()).unwrap();

        assert_eq!(
            written, "{}",
            "absent settings should not be written as nulls"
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

    /// One test for all of the environment, because the environment is shared by every
    /// test in this process and cannot be set in two places at once.
    #[test]
    fn casting_is_configured_in_the_environment() {
        for (name, value) in [
            ("PLEXMPV_CAST", "off"),
            ("PLEXMPV_CAST_NAME", "workshop"),
            ("PLEXMPV_CAST_BIND", "127.0.0.1"),
            ("PLEXMPV_CAST_PORT", "32501"),
            ("PLEXMPV_CAST_INTERFACE", "192.168.68.81"),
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
            std::env::set_var("PLEXMPV_CAST", on);
            assert_eq!(Options::from_env().unwrap().enabled, Some(true), "{on}");
        }
        for off in ["0", "off", "no", "false", "OFF"] {
            std::env::set_var("PLEXMPV_CAST", off);
            assert_eq!(Options::from_env().unwrap().enabled, Some(false), "{off}");
        }

        // A value nobody can act on is worth complaining about, because ignoring it
        // quietly means casting not being where it was asked to be and nobody knowing.
        std::env::set_var("PLEXMPV_CAST", "maybe");
        assert!(Options::from_env()
            .unwrap_err()
            .to_string()
            .contains("on or off"));
        std::env::set_var("PLEXMPV_CAST", "");
        std::env::set_var("PLEXMPV_CAST_PORT", "no");
        assert!(Options::from_env()
            .unwrap_err()
            .to_string()
            .contains("PLEXMPV_CAST_PORT"));
        std::env::set_var("PLEXMPV_CAST_PORT", "70000");
        assert!(Options::from_env().is_err(), "a port has to fit in a port");
        std::env::set_var("PLEXMPV_CAST_BIND", "over there");
        assert!(Options::from_env().is_err());

        // An empty value is a shell saying nothing, not a shell saying "".
        let names = [
            "PLEXMPV_CAST",
            "PLEXMPV_CAST_NAME",
            "PLEXMPV_CAST_BIND",
            "PLEXMPV_CAST_PORT",
            "PLEXMPV_CAST_INTERFACE",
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
