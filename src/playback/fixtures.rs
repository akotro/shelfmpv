//! Fixtures shared by the playback modules' tests.

use std::time::{Duration, Instant};

use crate::media::{Item, Media, Method, Part, Playable, Session, Stream, Track};
use crate::mpv;

use super::{Entry, Kind, Selection, StreamIds, Subtitle, Tracks};
use crate::media::progress::Playing;
use crate::plex::{self, Http};
use crate::server::Server;

use wiremock::MockServer;

pub(crate) fn stub_server(mock: &MockServer) -> Server {
    Server::Plex(plex::Server::new(
        Http::new("shelfmpv-test").expect("client"),
        mock.uri(),
        "token".into(),
        Some("test-machine".into()),
    ))
}

pub(crate) fn jellyfin_at(stub: &MockServer) -> Server {
    crate::jellyfin::Server::new(
        crate::jellyfin::Http::new("shelfmpv-test").expect("client"),
        stub.uri(),
        "s".into(),
        "u".into(),
        "token".into(),
    )
    .into()
}

pub(crate) fn tracks(audio: Option<i64>, subtitle: Subtitle) -> Tracks {
    let sidecar_url = match &subtitle {
        Subtitle::External(url) => Some(url.clone()),
        _ => None,
    };
    Tracks {
        audio,
        subtitle,
        ids: StreamIds {
            audio: vec!["101".into(), "102".into()],
            subtitle: vec!["201".into(), "202".into()],
            sidecar: sidecar_url.as_ref().map(|_| "900".into()),
            sidecar_url,
        },
    }
}

pub(crate) fn playing(tracks: Option<Tracks>) -> Entry {
    Entry {
        file: Some("/library/parts/1/file.mkv".into()),
        title: "Andor - S01E01".into(),
        item: Playing::new("1".into(), "/library/metadata/1".into()),
        start_ms: 0,
        duration_ms: 1000,
        tracks,
        kind: Kind::Video,
        part_id: Some("77".into()),
        media_index: 0,
        part_index: 0,
        segments: Vec::new(),
        queue_item_id: None,
        playable: None,
    }
}

/// An entry mpv was handed a conversion of, and so one there is something to tidy up
/// after.
pub(crate) fn conversion(session: &str) -> Playable {
    Playable {
        url: format!("http://server/video/:/transcode/universal/start.m3u8?session={session}"),
        headers: Vec::new(),
        session: Some(Session::new(session, "video")),
        method: Method::Transcode,
        source: None,
        sidecar: None,
        reasons: Vec::new(),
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

pub(crate) fn identified(kind: Track, id: Option<&str>, key: Option<&str>) -> Stream {
    Stream {
        id: id.map(Into::into),
        ..stream(kind, false, key)
    }
}

pub(crate) fn at(base: Instant, secs: u64) -> Instant {
    base + Duration::from_secs(secs)
}

pub(crate) fn test_server() -> Server {
    Server::Plex(plex::Server::new(
        Http::new("shelfmpv-test").expect("client"),
        "http://server:32400".into(),
        "token".into(),
        Some("test-machine".into()),
    ))
}

pub(crate) fn episode(id: &str, index: i64) -> Item {
    Item {
        id: Some(id.into()),
        path: Some(format!("/library/metadata/{id}")),
        kind: Some("episode".into()),
        title: Some(format!("Episode {index}")),
        index: Some(index),
        media: vec![Media {
            parts: vec![Part {
                path: Some(format!("/library/parts/{id}/file.mkv")),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    }
}

pub(crate) fn entry(id: &str) -> Entry {
    Entry::from_metadata(&test_server(), &episode(id, 1)).expect("playable")
}

pub(crate) fn keys(entries: &[Entry]) -> Vec<&str> {
    entries.iter().map(|e| e.item.id.as_str()).collect()
}

pub(crate) fn stream(kind: Track, selected: bool, external: Option<&str>) -> Stream {
    Stream {
        kind: Some(kind),
        selected: selected.then_some(true),
        external: external.map(Into::into),
        ..Default::default()
    }
}

pub(crate) fn part(streams: Vec<Stream>) -> Part {
    Part {
        path: Some("/library/parts/1/file.mkv".into()),
        streams,
        ..Default::default()
    }
}

pub(crate) fn track(id: &str, index: i64) -> Item {
    Item {
        id: Some(id.into()),
        path: Some(format!("/library/metadata/{id}")),
        kind: Some("track".into()),
        title: Some(format!("Track {index}")),
        index: Some(index),
        parent_id: Some("500".into()),
        media: vec![Media {
            parts: vec![Part {
                path: Some(format!("/library/parts/{id}/file.flac")),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    }
}

/// A film with two Media at different resolutions, already part-watched.
pub(crate) fn playable() -> Item {
    Item {
        id: Some("901".into()),
        path: Some("/library/metadata/901".into()),
        kind: Some("movie".into()),
        title: Some("Stalker".into()),
        year: Some(1979),
        duration_ms: Some(9_660_000),
        offset_ms: Some(120_000),
        media: vec![
            Media {
                height: Some(480),
                parts: vec![Part {
                    path: Some("/library/parts/1/file.mkv".into()),
                    ..Default::default()
                }],
                ..Default::default()
            },
            Media {
                height: Some(1080),
                parts: vec![Part {
                    path: Some("/library/parts/2/file.mkv".into()),
                    ..Default::default()
                }],
                ..Default::default()
            },
        ],
        ..Default::default()
    }
}

/// The same film relabelled, so one fixture covers every media type.
pub(crate) fn of_kind(kind: &str) -> Item {
    Item {
        kind: Some(kind.into()),
        parent_id: Some("500".into()),
        grandparent_id: Some("10135".into()),
        parent_index: Some(2),
        ..playable()
    }
}
