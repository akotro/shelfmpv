//! Being cast to from Jellyfin.
//!
//! Nothing listens for a controller here. A Jellyfin controller asks the server, and the
//! server passes the command on over the event socket the player already holds open, so
//! all there is to being castable is saying so and reading what arrives. Where the
//! controller shows the play at comes from the progress reports every playback sends
//! anyway, so there is no separate timeline to keep either.

use serde_json::{json, Value};

use super::{Chosen, Nav, Remote, STEP_MS};
use crate::playback::{Command, Pick};

/// What the server is told this player does. It is the whole contract: a controller
/// draws only the controls for what is declared here, and everything declared has to do
/// what it says.
///
/// Left out: repeat modes, which a controller then expects to see reported back; a new
/// bitrate mid-play, which is a reload; showing an item's page; and the handful of
/// television-remote keys nothing here has a use for.
const COMMANDS: &[&str] = &[
    "MoveUp",
    "MoveDown",
    "MoveLeft",
    "MoveRight",
    "Select",
    "Back",
    "GoHome",
    "ToggleFullscreen",
    "VolumeUp",
    "VolumeDown",
    "SetVolume",
    "Mute",
    "Unmute",
    "ToggleMute",
    "SetAudioStreamIndex",
    "SetSubtitleStreamIndex",
    "DisplayMessage",
    "TakeScreenshot",
    "Play",
    "PlayState",
    "PlayMediaSource",
    // Play next and play last both: the one command stands for the pair.
    "PlayNext",
];

/// How far a controller's volume buttons move it, as Jellyfin's own players do.
const VOLUME_STEP: i64 = 2;

/// How long a controller's message stays up when it does not say.
const MESSAGE_MS: i64 = 5_000;

/// The body of `POST /Sessions/Capabilities/Full`.
pub fn capabilities() -> Value {
    json!({
        "PlayableMediaTypes": ["Video", "Audio"],
        "SupportedCommands": COMMANDS,
        "SupportsMediaControl": true,
        // The device id is the installation's own and survives a restart, so a
        // controller that had us picked can find us again.
        "SupportsPersistentIdentifier": true,
    })
}

/// What a message relayed from a controller asks for, where it asks for anything this
/// player does.
pub fn remote(kind: &str, data: &Value) -> Option<Remote> {
    match kind {
        "Play" => play(data),
        "Playstate" => playstate(data),
        "GeneralCommand" => general(data),
        _ => None,
    }
}

fn play(data: &Value) -> Option<Remote> {
    let ids: Vec<String> = data["ItemIds"]
        .as_array()?
        .iter()
        .filter_map(|id| id.as_str().map(str::to_string))
        .collect();
    let at = number(&data["StartIndex"])
        .and_then(|at| usize::try_from(at).ok())
        .filter(|&at| at < ids.len())
        .unwrap_or(0);
    match data["PlayCommand"].as_str().unwrap_or("PlayNow") {
        "PlayNow" => {}
        // Everything in the list, not only from where it points: a list added to what
        // is playing has nowhere to start from.
        added @ ("PlayNext" | "PlayLast") => {
            return (!ids.is_empty()).then(|| Remote::Add {
                ids,
                next: added == "PlayNext",
            })
        }
        other => {
            tracing::info!("a controller asked for {other}, which this player does not do");
            return None;
        }
    }
    let subtitle = number(&data["SubtitleStreamIndex"]).map(subtitle);
    Some(Remote::Play(Chosen {
        key: ids.get(at)?.clone(),
        // Ticks are a ten-millionth of a second.
        offset_ms: number(&data["StartPositionTicks"]).map_or(0, |ticks| ticks / 10_000),
        queue: Some((ids, at)),
        source: data["MediaSourceId"].as_str().map(str::to_string),
        audio: number(&data["AudioStreamIndex"]).map(|index| index.to_string()),
        subtitle,
    }))
}

fn playstate(data: &Value) -> Option<Remote> {
    let command = match data["Command"].as_str()? {
        "Stop" => return Some(Remote::Stop),
        "Pause" => Command::Pause,
        "Unpause" => Command::Play,
        "PlayPause" => Command::TogglePause,
        "NextTrack" => Command::Next,
        "PreviousTrack" => Command::Previous,
        "Seek" => Command::SeekTo(number(&data["SeekPositionTicks"])?.max(0) / 10_000),
        "Rewind" => Command::SeekBy(-STEP_MS),
        "FastForward" => Command::SeekBy(STEP_MS),
        _ => return None,
    };
    Some(Remote::Player(command))
}

fn general(data: &Value) -> Option<Remote> {
    let argument = |name: &str| &data["Arguments"][name];
    let nav = |nav| Some(Remote::Navigate(nav));
    let command = match data["Name"].as_str()? {
        "MoveUp" => return nav(Nav::Up),
        "MoveDown" => return nav(Nav::Down),
        "MoveLeft" => return nav(Nav::Left),
        "MoveRight" => return nav(Nav::Right),
        "Select" => return nav(Nav::Select),
        "Back" => return nav(Nav::Back),
        "GoHome" => return nav(Nav::Home),
        "ToggleFullscreen" => Command::ToggleFullscreen,
        "VolumeUp" => Command::VolumeBy(VOLUME_STEP),
        "VolumeDown" => Command::VolumeBy(-VOLUME_STEP),
        "SetVolume" => Command::Volume(number(argument("Volume"))?),
        "Mute" => Command::Mute(true),
        "Unmute" => Command::Mute(false),
        "ToggleMute" => Command::ToggleMute,
        "SetAudioStreamIndex" => Command::SetStreams {
            audio: Some(number(argument("Index"))?.to_string()),
            subtitle: None,
        },
        "SetSubtitleStreamIndex" => Command::SetStreams {
            audio: None,
            subtitle: Some(subtitle(number(argument("Index"))?)),
        },
        "DisplayMessage" => {
            let text = argument("Text").as_str().unwrap_or_default();
            let text = match argument("Header")
                .as_str()
                .filter(|header| !header.is_empty())
            {
                Some(header) if !text.is_empty() => format!("{header}\n{text}"),
                Some(header) => header.to_string(),
                None => text.to_string(),
            };
            Command::Say {
                text,
                ms: number(argument("TimeoutMs")).unwrap_or(MESSAGE_MS),
            }
        }
        "TakeScreenshot" => Command::Screenshot,
        _ => return None,
    };
    Some(Remote::Player(command))
}

/// Jellyfin's way of saying no subtitles: there is no stream -1.
fn subtitle(index: i64) -> Pick {
    match index {
        -1 => Pick::Off,
        index => Pick::Stream(index.to_string()),
    }
}

/// A number, however it came. A command's arguments are a map of strings, and the rest
/// of a message is numbers.
fn number(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heard(kind: &str, data: Value) -> Option<Remote> {
        remote(kind, &data)
    }

    #[test]
    fn a_list_is_played_from_where_the_controller_pointed_with_its_choices() {
        let remote = heard(
            "Play",
            json!({
                "ItemIds": ["a", "b", "a"],
                "StartIndex": 2,
                "StartPositionTicks": 610_000_000,
                "PlayCommand": "PlayNow",
                "MediaSourceId": "src",
                "AudioStreamIndex": 2,
                "SubtitleStreamIndex": -1,
            }),
        );
        assert_eq!(
            remote,
            Some(Remote::Play(Chosen {
                key: "a".into(),
                offset_ms: 61_000,
                queue: Some((vec!["a".into(), "b".into(), "a".into()], 2)),
                source: Some("src".into()),
                audio: Some("2".into()),
                subtitle: Some(Pick::Off),
            }))
        );
    }

    #[test]
    fn a_play_that_says_nothing_else_starts_the_first_item_at_the_beginning() {
        let Some(Remote::Play(chosen)) = heard("Play", json!({ "ItemIds": ["a", "b"] })) else {
            panic!("a play");
        };
        assert_eq!((chosen.key.as_str(), chosen.offset_ms), ("a", 0));
        assert_eq!((chosen.audio, chosen.subtitle), (None, None));
        // Pointing past the end is pointing nowhere in particular.
        let Some(Remote::Play(chosen)) =
            heard("Play", json!({ "ItemIds": ["a", "b"], "StartIndex": 5 }))
        else {
            panic!("a play");
        };
        assert_eq!(chosen.key, "a");
    }

    /// Added to what is playing, the whole list goes in, wherever it pointed.
    #[test]
    fn a_list_played_next_or_last_is_added_whole() {
        let added = |command: &str| {
            heard(
                "Play",
                json!({ "ItemIds": ["a", "b"], "StartIndex": 1, "PlayCommand": command }),
            )
        };
        let ids = vec!["a".to_string(), "b".into()];
        assert_eq!(
            added("PlayNext"),
            Some(Remote::Add {
                ids: ids.clone(),
                next: true
            })
        );
        assert_eq!(added("PlayLast"), Some(Remote::Add { ids, next: false }));
        assert_eq!(added("PlayShuffle"), None);
    }

    #[test]
    fn the_transport_buttons_are_the_players_own() {
        let state = |command: &str| heard("Playstate", json!({ "Command": command }));
        assert_eq!(state("Stop"), Some(Remote::Stop));
        assert_eq!(state("Pause"), Some(Remote::Player(Command::Pause)));
        assert_eq!(state("Unpause"), Some(Remote::Player(Command::Play)));
        assert_eq!(
            state("PlayPause"),
            Some(Remote::Player(Command::TogglePause))
        );
        assert_eq!(state("NextTrack"), Some(Remote::Player(Command::Next)));
        assert_eq!(
            state("PreviousTrack"),
            Some(Remote::Player(Command::Previous))
        );
        assert_eq!(
            state("Rewind"),
            Some(Remote::Player(Command::SeekBy(-STEP_MS)))
        );
        assert_eq!(
            heard(
                "Playstate",
                json!({ "Command": "Seek", "SeekPositionTicks": 900_000_000 })
            ),
            Some(Remote::Player(Command::SeekTo(90_000)))
        );
    }

    /// A command's arguments arrive as strings, whatever they hold.
    #[test]
    fn a_command_is_read_with_its_arguments() {
        let command = |name: &str, arguments: Value| {
            heard(
                "GeneralCommand",
                json!({ "Name": name, "Arguments": arguments }),
            )
        };
        assert_eq!(
            command("SetVolume", json!({ "Volume": "40" })),
            Some(Remote::Player(Command::Volume(40)))
        );
        assert_eq!(
            command("SetSubtitleStreamIndex", json!({ "Index": "-1" })),
            Some(Remote::Player(Command::SetStreams {
                audio: None,
                subtitle: Some(Pick::Off)
            }))
        );
        assert_eq!(
            command("SetAudioStreamIndex", json!({ "Index": "3" })),
            Some(Remote::Player(Command::SetStreams {
                audio: Some("3".into()),
                subtitle: None
            }))
        );
        assert_eq!(
            command(
                "DisplayMessage",
                json!({ "Header": "Dinner", "Text": "is ready", "TimeoutMs": "3000" })
            ),
            Some(Remote::Player(Command::Say {
                text: "Dinner\nis ready".into(),
                ms: 3_000
            }))
        );
        assert_eq!(
            command("MoveDown", json!({})),
            Some(Remote::Navigate(Nav::Down))
        );
        assert_eq!(
            command("GoHome", json!({})),
            Some(Remote::Navigate(Nav::Home))
        );
        // Declared nowhere, so never sent, and ignored if it is.
        assert_eq!(
            command("SetRepeatMode", json!({ "RepeatMode": "RepeatAll" })),
            None
        );
    }

    /// Everything declared is something `remote` reads, or a controller would draw a
    /// button that does nothing.
    #[test]
    fn every_command_declared_is_one_that_is_carried_out() {
        for &name in COMMANDS {
            let understood = match name {
                // Whole messages of their own, rather than a named command.
                "Play" | "PlayState" | "PlayMediaSource" | "PlayNext" => true,
                _ => heard(
                    "GeneralCommand",
                    json!({ "Name": name, "Arguments": { "Volume": "1", "Index": "1" } }),
                )
                .is_some(),
            };
            assert!(understood, "{name} is declared but not carried out");
        }
    }
}
