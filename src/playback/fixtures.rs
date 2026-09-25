//! Fixtures shared by the playback modules' tests.

use std::time::{Duration, Instant};

use crate::mpv;
use crate::plex::models::{Media, Metadata, Part, Stream};

use super::{Entry, Kind, Selection, StreamIds, Subtitle, Tracks};
use crate::plex::timeline::Item;
use crate::plex::{Http, Server};
use crate::quality::Quality;

use wiremock::MockServer;

pub(crate) fn stub_server(mock: &MockServer) -> Server {
    Server::new(
        Http::new("plexmpv-test").expect("client"),
        mock.uri(),
        "token".into(),
        Some("test-machine".into()),
    )
}

pub(crate) fn tracks(audio: Option<i64>, subtitle: Subtitle) -> Tracks {
    Tracks {
        audio,
        subtitle,
        ids: StreamIds {
            audio: vec!["101".into(), "102".into()],
            subtitle: vec!["201".into(), "202".into()],
        },
    }
}

pub(crate) fn playing(tracks: Option<Tracks>) -> Entry {
    Entry {
        url: "http://server/part".into(),
        title: "Andor - S01E01".into(),
        item: Item::new("1".into(), "/library/metadata/1".into()),
        start_ms: 0,
        duration_ms: 1000,
        tracks,
        kind: Kind::Video,
        part_id: Some("77".into()),
        media_index: 0,
        part_index: 0,
        segments: Vec::new(),
        queue_item_id: None,
        session: None,
    }
}

/// The first report is mpv confirming what it was handed, not the viewer choosing.
pub(crate) fn settled(selection: &mut Selection) {
    assert_eq!(
        selection.on_event(mpv::Event::Aid(mpv::Track::Number(1))),
        None
    );
    assert_eq!(
        selection.on_event(mpv::Event::Sid(mpv::Track::Number(2))),
        None
    );
}

pub(crate) fn identified(kind: i64, id: Option<&str>, key: Option<&str>) -> Stream {
    Stream {
        id: id.map(Into::into),
        ..stream(kind, false, key)
    }
}

pub(crate) fn at(base: Instant, secs: u64) -> Instant {
    base + Duration::from_secs(secs)
}

pub(crate) fn test_server() -> Server {
    Server::new(
        Http::new("plexmpv-test").expect("client"),
        "http://server:32400".into(),
        "token".into(),
        Some("test-machine".into()),
    )
}

pub(crate) fn episode(rating_key: &str, index: i64) -> Metadata {
    Metadata {
        rating_key: Some(rating_key.into()),
        key: Some(format!("/library/metadata/{rating_key}")),
        kind: Some("episode".into()),
        title: Some(format!("Episode {index}")),
        index: Some(index),
        media: vec![Media {
            part: vec![Part {
                key: Some(format!("/library/parts/{rating_key}/file.mkv")),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    }
}

pub(crate) fn entry(rating_key: &str) -> Entry {
    Entry::from_metadata(&test_server(), &episode(rating_key, 1), Quality::Original)
        .expect("playable")
}

pub(crate) fn keys(entries: &[Entry]) -> Vec<&str> {
    entries.iter().map(|e| e.item.rating_key.as_str()).collect()
}

pub(crate) fn stream(kind: i64, selected: bool, key: Option<&str>) -> Stream {
    Stream {
        stream_type: Some(kind),
        selected: selected.then_some(true),
        key: key.map(Into::into),
        ..Default::default()
    }
}

pub(crate) fn part(streams: Vec<Stream>) -> Part {
    Part {
        key: Some("/library/parts/1/file.mkv".into()),
        stream: streams,
        ..Default::default()
    }
}

pub(crate) fn track(rating_key: &str, index: i64) -> Metadata {
    Metadata {
        rating_key: Some(rating_key.into()),
        key: Some(format!("/library/metadata/{rating_key}")),
        kind: Some("track".into()),
        title: Some(format!("Track {index}")),
        index: Some(index),
        parent_rating_key: Some("500".into()),
        media: vec![Media {
            part: vec![Part {
                key: Some(format!("/library/parts/{rating_key}/file.flac")),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    }
}

/// A film with two Media at different resolutions, already part-watched.
pub(crate) fn playable() -> Metadata {
    Metadata {
        rating_key: Some("901".into()),
        key: Some("/library/metadata/901".into()),
        kind: Some("movie".into()),
        title: Some("Stalker".into()),
        year: Some(1979),
        duration: Some(9_660_000),
        view_offset: Some(120_000),
        media: vec![
            Media {
                height: Some(480),
                part: vec![Part {
                    key: Some("/library/parts/1/file.mkv".into()),
                    ..Default::default()
                }],
                ..Default::default()
            },
            Media {
                height: Some(1080),
                part: vec![Part {
                    key: Some("/library/parts/2/file.mkv".into()),
                    ..Default::default()
                }],
                ..Default::default()
            },
        ],
        ..Default::default()
    }
}

/// The same film relabelled, so one fixture covers every media type.
pub(crate) fn of_kind(kind: &str) -> Metadata {
    Metadata {
        kind: Some(kind.into()),
        parent_rating_key: Some("500".into()),
        grandparent_rating_key: Some("10135".into()),
        parent_index: Some(2),
        ..playable()
    }
}
