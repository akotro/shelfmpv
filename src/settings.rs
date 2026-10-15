//! Everything settable that is not about casting, and the reading and layering that
//! every setting shares.
//!
//! A setting can be given in three places and the later one wins: the config file, then
//! the environment, then the command line. Layering happens field by field, so naming a
//! player in the config file and picking a port on the command line combine rather than
//! one replacing the other.

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};

use crate::quality::Quality;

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
    /// Handed to mpv after shelfmpv's own arguments, so where the two disagree these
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
    /// How much of a file to ask the server for: `original`, or a ceiling such as
    /// `4 Mbps`. Anything but `original` has the server convert on the way out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<Quality>,
    /// Report the mouse. Off hands scrolling and selection back to the terminal, which
    /// is what someone who selects text with the mouse wants.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mouse: Option<bool>,
    /// Show the name, large, while the server is being reached. Off leaves the empty
    /// frame with only the spinner.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub splash: Option<bool>,
    /// Tracing filter, e.g. `shelfmpv=debug`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
    /// Where the browsing session writes its logs: a path, `-` for stderr, or `off` to
    /// keep them in memory for the log pane only. The other commands always use stderr,
    /// since they are printing to the terminal anyway.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_file: Option<String>,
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
            quality: parsed("PLEXMPV_QUALITY")?,
            mouse: flag("PLEXMPV_MOUSE")?,
            splash: flag("PLEXMPV_SPLASH")?,
            log: text("PLEXMPV_LOG"),
            log_file: text("PLEXMPV_LOG_FILE"),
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
            quality: top.quality.or(self.quality),
            mouse: top.mouse.or(self.mouse),
            splash: top.splash.or(self.splash),
            log: top.log.or(self.log),
            log_file: top.log_file.or(self.log_file),
        }
    }

    /// Every setting at its default, as a layer like any other.
    ///
    /// Kept as a layer rather than as `unwrap_or` scattered through `settle` so that there
    /// is one place a default is written down, and so that "what would this be if nobody
    /// said anything" is a value that can be compared against and reported.
    pub fn defaults() -> Self {
        Self {
            mpv: Some("mpv".into()),
            mpv_args: Some(Vec::new()),
            posters: Some(true),
            skip_intro: Some(true),
            skip_intro_always: Some(false),
            skip_credits: Some(true),
            // Naming any shelf at all replaces this rather than adding to it, so an
            // explicit list is also how On Deck is asked back and `[]` shows everything.
            hide_shelves: Some(HIDDEN_BY_DEFAULT.iter().map(|s| (*s).to_string()).collect()),
            // The file as it is, which is what this has always played and the only
            // setting that asks nothing of the server's processor.
            quality: Some(Quality::Original),
            mouse: Some(true),
            splash: Some(true),
            log: Some("warn".into()),
            // Worked out rather than written down, since it is a different place on
            // every machine. Reported as it stands by `shelfmpv config`, which is how
            // anyone finds out where the file is.
            log_file: Some(crate::logging::default_file().display().to_string()),
        }
    }

    pub fn settle(self) -> Settings {
        // Every field is filled by the layer underneath, so nothing here can be absent.
        // `defaults` missing a field would panic on the first settle rather than quietly
        // inventing a second default here.
        let all = Self::defaults().overridden_by(self);

        Settings {
            mpv: crate::mpv::Settings {
                binary: all.mpv.expect("mpv has no default"),
                args: all.mpv_args.expect("mpv_args has no default"),
            },
            posters: all.posters.expect("posters has no default"),
            skip_intro: all.skip_intro.expect("skip_intro has no default"),
            skip_intro_always: all
                .skip_intro_always
                .expect("skip_intro_always has no default"),
            skip_credits: all.skip_credits.expect("skip_credits has no default"),
            hide_shelves: all.hide_shelves.expect("hide_shelves has no default"),
            quality: all.quality.expect("quality has no default"),
            mouse: all.mouse.expect("mouse has no default"),
            splash: all.splash.expect("splash has no default"),
            log: all.log.expect("log has no default"),
            log_file: all.log_file.expect("log_file has no default"),
        }
    }
}

/// One setting as it actually stands, and what put it there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
    /// The name it goes by in the config file.
    pub name: String,
    pub value: String,
    /// Which layer supplied it: `default`, `config file`, `environment`, `command line`.
    pub source: &'static str,
}

/// Every setting in a group as it actually stands, and which layer decided it.
///
/// Worked out from the layers themselves rather than tracked as they merge, so a setting
/// added later is reported without anything here being touched. A layer is asked whether
/// it mentioned a setting at all, which is exactly what the absent-versus-set distinction
/// already means everywhere else. That question is the same shape for any group, so this
/// takes the layers already merged rather than knowing how to merge them: the caller has
/// the one `overridden_by` that belongs to its own group.
pub fn effective<T: Serialize>(layers: &[(&'static str, T)], merged: &T) -> Vec<Setting> {
    // Serialising is what makes this survive a new setting: the keys come from the struct
    // rather than from a list here that would have to be remembered.
    let spoken: Vec<(&'static str, serde_json::Value)> = layers
        .iter()
        .map(|(name, layer)| (*name, serde_json::to_value(layer).unwrap_or_default()))
        .collect();
    let Ok(serde_json::Value::Object(values)) = serde_json::to_value(merged) else {
        return Vec::new();
    };

    values
        .into_iter()
        .map(|(name, value)| Setting {
            source: spoken
                .iter()
                .rev()
                .find(|(_, layer)| layer.get(&name).is_some())
                .map_or("default", |(source, _)| *source),
            value: shown(&value),
            name,
        })
        .collect()
}

/// A value as someone would want to read it rather than as JSON writes it.
fn shown(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Bool(true) => "on".into(),
        serde_json::Value::Bool(false) => "off".into(),
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(items) if items.is_empty() => "(none)".into(),
        serde_json::Value::Array(items) => items.iter().map(shown).collect::<Vec<_>>().join(", "),
        other => other.to_string(),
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
    pub quality: Quality,
    pub mouse: bool,
    pub splash: bool,
    pub log: String,
    pub log_file: String,
}

impl Settings {
    /// How a playback is to behave, as these settings ask.
    pub fn how(&self) -> crate::playback::How {
        crate::playback::How {
            mpv: self.mpv.clone(),
            skip: crate::playback::Skip {
                intro: self.skip_intro,
                intro_always: self.skip_intro_always,
                credits: self.skip_credits,
            },
            quality: self.quality,
        }
    }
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
        assert!(
            settings.log_file.ends_with("shelfmpv.log"),
            "a file rather than the screen: {}",
            settings.log_file
        );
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
            log: Some("shelfmpv=debug".into()),
            ..Default::default()
        };

        let settings = config.overridden_by(command_line).settle();

        assert_eq!(settings.mpv.binary, "/opt/mpv");
        assert!(!settings.posters);
        assert_eq!(settings.log, "shelfmpv=debug");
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
            r#"{"mpv":"/opt/mpv","mpv_args":["--vo=gpu","--profile=fast"],"posters":false,"hide_shelves":["home.ondeck"],"quality":"4 Mbps","mouse":false,"log":"shelfmpv=debug","log_file":"/tmp/shelfmpv.log"}"#,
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
                quality: Some("4 Mbps".parse().expect("a rung")),
                mouse: Some(false),
                splash: None,
                log: Some("shelfmpv=debug".into()),
                log_file: Some("/tmp/shelfmpv.log".into()),
            }
        );
    }

    /// `settle` unwraps rather than defaulting a second time, which is only sound while
    /// `defaults` fills every field. Left untested, a field added to `Options` and
    /// forgotten here would panic the first time anyone started shelfmpv.
    #[test]
    fn every_setting_has_a_default_to_fall_back_on() {
        let all = serde_json::to_value(Options::defaults()).expect("defaults serialise");
        let named = serde_json::to_value(Options {
            // Absent is how a layer says nothing, so a field missing from `defaults` is
            // invisible in its own serialisation. Compared against a layer that does set
            // everything, it is not.
            mpv: Some("x".into()),
            mpv_args: Some(vec!["x".into()]),
            posters: Some(true),
            skip_intro: Some(true),
            skip_intro_always: Some(true),
            skip_credits: Some(true),
            hide_shelves: Some(vec!["x".into()]),
            quality: Some(Quality::Original),
            mouse: Some(true),
            splash: Some(true),
            log: Some("x".into()),
            log_file: Some("x".into()),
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

        // And the settle itself, which is where the panic would land.
        Options::default().settle();
    }

    /// An override that is not taking looks exactly like one that was never written, so
    /// the layer that had the last word is as much the answer as the value is.
    #[test]
    fn each_setting_reports_the_layer_that_had_the_last_word() {
        let configured = Options {
            posters: Some(false),
            log: Some("from-config".into()),
            ..Options::default()
        };
        let environment = Options {
            log: Some("from-env".into()),
            hide_shelves: Some(vec!["home.playlists".into()]),
            ..Options::default()
        };
        let command_line = Options {
            log: Some("from-cli".into()),
            ..Options::default()
        };

        let layers = [
            ("default", Options::defaults()),
            ("config file", configured),
            ("environment", environment),
            ("command line", command_line),
        ];
        let merged = layers.iter().fold(Options::default(), |below, (_, layer)| {
            below.overridden_by(layer.clone())
        });
        let settings = effective(&layers, &merged);
        let of = |name: &str| {
            settings
                .iter()
                .find(|s| s.name == name)
                .unwrap_or_else(|| panic!("{name} is reported"))
                .clone()
        };

        let log = of("log");
        assert_eq!(
            (log.value.as_str(), log.source),
            ("from-cli", "command line")
        );

        let shelves = of("hide_shelves");
        assert_eq!(
            (shelves.value.as_str(), shelves.source),
            ("home.playlists", "environment"),
            "the only layer that named it, even though a lower one has a default"
        );

        let posters = of("posters");
        assert_eq!(
            (posters.value.as_str(), posters.source),
            ("off", "config file"),
            "read as words rather than as JSON"
        );

        let mpv = of("mpv");
        assert_eq!(
            (mpv.value.as_str(), mpv.source),
            ("mpv", "default"),
            "nobody said anything about it"
        );

        assert_eq!(
            of("mpv_args").value,
            "(none)",
            "an empty list reads as nothing rather than as blank"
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
            ("PLEXMPV_QUALITY", "4 Mbps"),
            ("PLEXMPV_MOUSE", "no"),
            ("PLEXMPV_SPLASH", "off"),
            ("PLEXMPV_LOG", "shelfmpv=debug"),
            ("PLEXMPV_LOG_FILE", "/tmp/shelfmpv.log"),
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
                quality: Some("4 Mbps".parse().expect("a rung")),
                mouse: Some(false),
                splash: Some(false),
                log: Some("shelfmpv=debug".into()),
                log_file: Some("/tmp/shelfmpv.log".into()),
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
            "PLEXMPV_QUALITY",
            "PLEXMPV_MOUSE",
            "PLEXMPV_SPLASH",
            "PLEXMPV_LOG",
            "PLEXMPV_LOG_FILE",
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
