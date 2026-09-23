//! Everything settable that is not about casting, and the reading and layering that
//! every setting shares.
//!
//! A setting can be given in three places and the later one wins: the config file, then
//! the environment, then the command line. Layering happens field by field, so naming a
//! player in the config file and picking a port on the command line combine rather than
//! one replacing the other.

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};

/// Shelves left off home unless the shelves are named explicitly.
///
/// On Deck is the next unwatched episode of a show being watched; Continue Watching is
/// anything started and not finished. For anyone who watches a show an episode at a time
/// the two shelves say much the same thing, so only one of them is on to begin with.
const HIDDEN_BY_DEFAULT: [&str; 1] = ["home.ondeck"];

/// What can be asked for, at each of the places it can be asked. Nothing is decided
/// here, so a layer with no opinion leaves the layer beneath it alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    /// Player to run instead of whatever `mpv` the path turns up.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mpv: Option<String>,
    /// Handed to mpv after plexmpv's own arguments, so where the two disagree these
    /// win. The way to pass `--vo` or a `--profile` without wrapping the binary.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mpv_args: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub posters: Option<bool>,
    /// Say on mpv's OSD when an intro can be skipped, so seeking forward steps over it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skip_intro: Option<bool>,
    /// Step over intros without being asked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skip_intro_always: Option<bool>,
    /// Say on mpv's OSD that seeking forward will step over the credits.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skip_credits: Option<bool>,
    /// Shelves to leave off the home screen, named as the server names them. The home
    /// screen is the server's to arrange; this is the one say we keep over it.
    ///
    /// Absent is not the same as empty: absent takes `HIDDEN_BY_DEFAULT`, while an empty
    /// list is someone asking for every shelf the server offers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hide_shelves: Option<Vec<String>>,
    /// Tracing filter, e.g. `plexmpv=debug`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
}

impl Options {
    pub fn from_env() -> Result<Self> {
        Ok(Self {
            mpv: text("PLEXMPV_MPV"),
            // Split on whitespace, which leaves no way to pass an argument containing a
            // space. `--mpv-arg` takes one argument at a time and has no such problem.
            mpv_args: text("PLEXMPV_MPV_ARGS")
                .map(|args| args.split_whitespace().map(str::to_string).collect()),
            posters: flag("PLEXMPV_POSTERS")?,
            skip_intro: flag("PLEXMPV_SKIP_INTRO")?,
            skip_intro_always: flag("PLEXMPV_SKIP_INTRO_ALWAYS")?,
            skip_credits: flag("PLEXMPV_SKIP_CREDITS")?,
            // Comma separated rather than whitespace separated: a shelf is named by one
            // unbroken word, so commas read as the list they are.
            hide_shelves: text("PLEXMPV_HIDE_SHELVES").map(|names| split(&names)),
            log: text("PLEXMPV_LOG"),
        })
    }

    /// Anything `top` has an opinion about wins; the rest is left as it was.
    #[must_use]
    pub fn overridden_by(self, top: Self) -> Self {
        Self {
            mpv: top.mpv.or(self.mpv),
            mpv_args: top.mpv_args.or(self.mpv_args),
            posters: top.posters.or(self.posters),
            skip_intro: top.skip_intro.or(self.skip_intro),
            skip_intro_always: top.skip_intro_always.or(self.skip_intro_always),
            skip_credits: top.skip_credits.or(self.skip_credits),
            hide_shelves: top.hide_shelves.or(self.hide_shelves),
            log: top.log.or(self.log),
        }
    }

    pub fn settle(self) -> Settings {
        Settings {
            mpv: crate::mpv::Settings {
                binary: self.mpv.unwrap_or_else(|| "mpv".into()),
                args: self.mpv_args.unwrap_or_default(),
            },
            posters: self.posters.unwrap_or(true),
            skip_intro: self.skip_intro.unwrap_or(true),
            skip_intro_always: self.skip_intro_always.unwrap_or(false),
            skip_credits: self.skip_credits.unwrap_or(true),
            // Naming any shelf at all replaces this rather than adding to it, so an
            // explicit list is also how On Deck is asked back and `[]` shows everything.
            hide_shelves: self
                .hide_shelves
                .unwrap_or_else(|| HIDDEN_BY_DEFAULT.iter().map(|s| (*s).to_string()).collect()),
            log: self.log.unwrap_or_else(|| "warn".into()),
        }
    }
}

/// Settings as settled, with every layer consulted and the defaults filled in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub mpv: crate::mpv::Settings,
    pub posters: bool,
    pub skip_intro: bool,
    pub skip_intro_always: bool,
    pub skip_credits: bool,
    pub hide_shelves: Vec<String>,
    pub log: String,
}

impl Default for Settings {
    fn default() -> Self {
        Options::default().settle()
    }
}

/// A comma separated list, with the blanks that trailing commas and stray spaces leave
/// thrown away rather than kept as shelves named "".
pub(crate) fn split(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect()
}

/// An empty value is a shell saying nothing, not a shell saying "".
pub(crate) fn text(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// A value nobody can act on is worth complaining about, because ignoring it quietly
/// means ending up somewhere other than where we were asked to be with nobody knowing.
pub(crate) fn parsed<T: std::str::FromStr>(name: &str) -> Result<Option<T>>
where
    T::Err: std::fmt::Display,
{
    match text(name) {
        Some(value) => value
            .parse()
            .map(Some)
            .map_err(|e| anyhow!("{name} is not usable: {e}")),
        None => Ok(None),
    }
}

pub(crate) fn flag(name: &str) -> Result<Option<bool>> {
    match text(name)
        .as_deref()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("1" | "on" | "yes" | "true") => Ok(Some(true)),
        Some("0" | "off" | "no" | "false") => Ok(Some(false)),
        Some(other) => bail!("{name} should be on or off, not {other:?}"),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asking_for(mpv: &str) -> Options {
        Options {
            mpv: Some(mpv.into()),
            ..Default::default()
        }
    }

    #[test]
    fn everything_works_with_nothing_configured_anywhere() {
        let settings = Options::default().settle();

        assert_eq!(settings.mpv.binary, "mpv");
        assert!(settings.mpv.args.is_empty());
        assert!(settings.posters, "artwork is on unless turned off");
        assert_eq!(settings.log, "warn");
    }

    #[test]
    fn the_layer_on_top_wins() {
        let settled = asking_for("a")
            .overridden_by(asking_for("b"))
            .overridden_by(asking_for("c"));

        assert_eq!(settled.mpv.as_deref(), Some("c"));
    }

    #[test]
    fn a_layer_with_nothing_to_say_leaves_the_one_below_it_alone() {
        let settled = asking_for("celluloid").overridden_by(Options::default());

        assert_eq!(settled.mpv.as_deref(), Some("celluloid"));
    }

    #[test]
    fn layers_are_combined_field_by_field_rather_than_replacing_each_other() {
        let config = Options {
            mpv: Some("/opt/mpv".into()),
            posters: Some(false),
            skip_intro: None,
            skip_intro_always: None,
            skip_credits: None,
            ..Default::default()
        };
        let command_line = Options {
            log: Some("plexmpv=debug".into()),
            ..Default::default()
        };

        let settings = config.overridden_by(command_line).settle();

        assert_eq!(settings.mpv.binary, "/opt/mpv");
        assert!(!settings.posters);
        assert_eq!(settings.log, "plexmpv=debug");
    }

    #[test]
    fn turning_artwork_off_is_not_undone_by_a_layer_that_says_nothing() {
        let off = Options {
            posters: Some(false),
            skip_intro: None,
            skip_intro_always: None,
            skip_credits: None,
            ..Default::default()
        };

        assert!(!off.overridden_by(Options::default()).settle().posters);
    }

    #[test]
    fn a_config_file_with_nothing_to_say_is_written_back_empty() {
        let written = serde_json::to_string(&Options::default()).unwrap();

        assert_eq!(
            written, "{}",
            "absent settings should not be written as nulls"
        );
    }

    #[test]
    fn settings_are_configured_in_the_config_file_by_name() {
        let options: Options = serde_json::from_str(
            r#"{"mpv":"/opt/mpv","mpv_args":["--vo=gpu","--profile=fast"],"posters":false,"hide_shelves":["home.ondeck"],"log":"plexmpv=debug"}"#,
        )
        .expect("a settings section parses");

        assert_eq!(
            options,
            Options {
                mpv: Some("/opt/mpv".into()),
                mpv_args: Some(vec!["--vo=gpu".into(), "--profile=fast".into()]),
                posters: Some(false),
                skip_intro: None,
                skip_intro_always: None,
                skip_credits: None,
                hide_shelves: Some(vec!["home.ondeck".into()]),
                log: Some("plexmpv=debug".into()),
            }
        );
    }

    /// On Deck and Continue Watching show much the same things, so home starts with only
    /// one of them. Naming shelves replaces that rather than adding to it, which is both
    /// how another shelf is hidden and how On Deck is asked back.
    #[test]
    fn on_deck_is_left_off_home_until_the_shelves_are_named() {
        assert_eq!(Options::default().settle().hide_shelves, ["home.ondeck"]);

        let named = Options {
            hide_shelves: Some(vec!["home.playlists".into()]),
            ..Options::default()
        };
        assert_eq!(
            named.settle().hide_shelves,
            ["home.playlists"],
            "naming a shelf replaces the default rather than adding to it"
        );

        let everything = Options {
            hide_shelves: Some(Vec::new()),
            ..Options::default()
        };
        assert!(
            everything.settle().hide_shelves.is_empty(),
            "an empty list is how every shelf the server offers is asked for"
        );
    }

    /// One test for all of the environment, because the environment is shared by every
    /// test in this process and cannot be set in two places at once.
    #[test]
    fn settings_are_configured_in_the_environment() {
        for (name, value) in [
            ("PLEXMPV_MPV", "/opt/mpv"),
            ("PLEXMPV_MPV_ARGS", "  --vo=gpu   --profile=fast "),
            ("PLEXMPV_POSTERS", "off"),
            // Spaces around the commas, and a trailing one, because a list typed by hand
            // has both and neither should become a shelf named "".
            ("PLEXMPV_HIDE_SHELVES", " home.ondeck , home.playlists ,"),
            ("PLEXMPV_LOG", "plexmpv=debug"),
        ] {
            std::env::set_var(name, value);
        }
        assert_eq!(
            Options::from_env().expect("all of it is usable"),
            Options {
                mpv: Some("/opt/mpv".into()),
                mpv_args: Some(vec!["--vo=gpu".into(), "--profile=fast".into()]),
                posters: Some(false),
                skip_intro: None,
                skip_intro_always: None,
                skip_credits: None,
                hide_shelves: Some(vec!["home.ondeck".into(), "home.playlists".into()]),
                log: Some("plexmpv=debug".into()),
            }
        );

        std::env::set_var("PLEXMPV_POSTERS", "maybe");
        assert!(Options::from_env()
            .unwrap_err()
            .to_string()
            .contains("on or off"));

        let names = [
            "PLEXMPV_MPV",
            "PLEXMPV_MPV_ARGS",
            "PLEXMPV_POSTERS",
            "PLEXMPV_HIDE_SHELVES",
            "PLEXMPV_LOG",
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
