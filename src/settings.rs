use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};

use crate::quality::Quality;

const HIDDEN_BY_DEFAULT: [&str; 1] = ["home.ondeck"];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mpv: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mpv_args: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub posters: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skip_intro: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skip_intro_always: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skip_credits: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hide_shelves: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<Quality>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mouse: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub splash: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_file: Option<String>,
}

impl Options {
    pub fn from_env() -> Result<Self> {
        Ok(Self {
            mpv: text("SHELFMPV_MPV"),
            mpv_args: text("SHELFMPV_MPV_ARGS")
                .map(|args| args.split_whitespace().map(str::to_string).collect()),
            posters: flag("SHELFMPV_POSTERS")?,
            skip_intro: flag("SHELFMPV_SKIP_INTRO")?,
            skip_intro_always: flag("SHELFMPV_SKIP_INTRO_ALWAYS")?,
            skip_credits: flag("SHELFMPV_SKIP_CREDITS")?,
            hide_shelves: text("SHELFMPV_HIDE_SHELVES").map(|names| split(&names)),
            quality: parsed("SHELFMPV_QUALITY")?,
            mouse: flag("SHELFMPV_MOUSE")?,
            splash: flag("SHELFMPV_SPLASH")?,
            log: text("SHELFMPV_LOG"),
            log_file: text("SHELFMPV_LOG_FILE"),
        })
    }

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

    pub fn defaults() -> Self {
        Self {
            mpv: Some("mpv".into()),
            mpv_args: Some(Vec::new()),
            posters: Some(true),
            skip_intro: Some(true),
            skip_intro_always: Some(false),
            skip_credits: Some(true),
            hide_shelves: Some(HIDDEN_BY_DEFAULT.iter().map(|s| (*s).to_string()).collect()),
            quality: Some(Quality::Original),
            mouse: Some(true),
            splash: Some(true),
            log: Some("warn".into()),
            log_file: Some(crate::logging::default_file().display().to_string()),
        }
    }

    pub fn settle(self) -> Settings {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
    pub name: String,
    pub value: String,
    pub source: &'static str,
}

pub fn effective<T: Serialize>(layers: &[(&'static str, T)], merged: &T) -> Vec<Setting> {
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

pub(crate) fn split(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect()
}

pub(crate) fn text(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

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

    #[test]
    fn every_setting_has_a_default_to_fall_back_on() {
        let all = serde_json::to_value(Options::defaults()).expect("defaults serialise");
        let named = serde_json::to_value(Options {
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

        Options::default().settle();
    }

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

    #[test]
    fn settings_are_configured_in_the_environment() {
        for (name, value) in [
            ("SHELFMPV_MPV", "/opt/mpv"),
            ("SHELFMPV_MPV_ARGS", "  --vo=gpu   --profile=fast "),
            ("SHELFMPV_POSTERS", "off"),
            ("SHELFMPV_SKIP_INTRO", "off"),
            ("SHELFMPV_SKIP_INTRO_ALWAYS", "on"),
            ("SHELFMPV_SKIP_CREDITS", "0"),
            ("SHELFMPV_HIDE_SHELVES", " home.ondeck , home.playlists ,"),
            ("SHELFMPV_QUALITY", "4 Mbps"),
            ("SHELFMPV_MOUSE", "no"),
            ("SHELFMPV_SPLASH", "off"),
            ("SHELFMPV_LOG", "shelfmpv=debug"),
            ("SHELFMPV_LOG_FILE", "/tmp/shelfmpv.log"),
        ] {
            std::env::set_var(name, value);
        }
        assert_eq!(
            Options::from_env().expect("all of it is usable"),
            Options {
                mpv: Some("/opt/mpv".into()),
                mpv_args: Some(vec!["--vo=gpu".into(), "--profile=fast".into()]),
                posters: Some(false),
                skip_intro: Some(false),
                skip_intro_always: Some(true),
                skip_credits: Some(false),
                hide_shelves: Some(vec!["home.ondeck".into(), "home.playlists".into()]),
                quality: Some("4 Mbps".parse().expect("a rung")),
                mouse: Some(false),
                splash: Some(false),
                log: Some("shelfmpv=debug".into()),
                log_file: Some("/tmp/shelfmpv.log".into()),
            }
        );

        std::env::set_var("SHELFMPV_POSTERS", "maybe");
        assert!(Options::from_env()
            .unwrap_err()
            .to_string()
            .contains("on or off"));

        let names = [
            "SHELFMPV_MPV",
            "SHELFMPV_MPV_ARGS",
            "SHELFMPV_POSTERS",
            "SHELFMPV_SKIP_INTRO",
            "SHELFMPV_SKIP_INTRO_ALWAYS",
            "SHELFMPV_SKIP_CREDITS",
            "SHELFMPV_HIDE_SHELVES",
            "SHELFMPV_QUALITY",
            "SHELFMPV_MOUSE",
            "SHELFMPV_SPLASH",
            "SHELFMPV_LOG",
            "SHELFMPV_LOG_FILE",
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
