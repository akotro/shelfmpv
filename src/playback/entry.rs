use anyhow::Result;

use crate::event::Playback;
use crate::media::progress::{Playing, Settled};
pub use crate::media::Kind;
use crate::media::{Follow, Item, Method, Playable, Queue, Wanted};

use super::markers::{Segment, Skipper};
use super::tracks::Tracks;
use crate::mpv::Open;
use crate::plex::timeline::Slot;
use crate::quality::Quality;
use crate::server::Server;

#[derive(Debug, Clone)]
pub struct Entry {
    pub file: Option<String>,
    pub title: String,
    pub item: Playing,
    pub start_ms: i64,
    pub duration_ms: i64,
    pub tracks: Option<Tracks>,
    pub kind: Kind,
    pub part_id: Option<String>,
    pub media_index: usize,
    pub chosen: bool,
    pub part_index: usize,
    pub segments: Vec<Segment>,
    pub queue_item_id: Option<String>,
    pub playable: Option<Playable>,
    pub mpv_id: Option<i64>,
}

impl Entry {
    pub fn from_metadata(server: &Server, item: &Item) -> Result<Self, String> {
        let title = item.display_title();
        let rating_key = item
            .id
            .clone()
            .ok_or_else(|| "item has no ratingKey".to_string())?;
        let part_key = item.best_part().and_then(|part| part.path.clone());
        if part_key.is_none() && !(item.files_unknown && plays(item)) {
            return Err(format!("no playable file for {title}"));
        }

        let tracks = item
            .best_part()
            .and_then(|part| Tracks::from_part(server, part));
        let media_index = item.best_media_index().unwrap_or(0);
        let kind = Kind::of(item);

        Ok(Self {
            item: Playing::new(
                rating_key.clone(),
                item.path
                    .clone()
                    .or_else(|| part_key.clone())
                    .unwrap_or(rating_key),
            ),
            file: part_key,
            title,
            start_ms: item.offset_ms.unwrap_or(0),
            duration_ms: item.duration_ms.unwrap_or(0),
            tracks,
            kind,
            part_id: item.best_part().and_then(|part| part.id.clone()),
            media_index,
            chosen: item.version.is_some(),
            part_index: 0,
            segments: Skipper::segments_of(item),
            queue_item_id: item.queue_id.clone(),
            playable: None,
            mpv_id: None,
        })
    }

    pub fn wanted(&self, quality: Quality) -> Wanted<'_> {
        let tracks = self.tracks.as_ref();
        Wanted {
            kind: self.kind,
            id: &self.item.id,
            media_index: self.media_index,
            part_index: self.part_index,
            source: self.part_id.as_deref(),
            chosen: self.chosen,
            quality: asked_of(self.kind, quality),
            file: self.file.as_deref(),
            start_ms: self.start_ms,
            tracks_known: tracks.is_some(),
            audio: tracks.and_then(Tracks::audio_id).map(str::to_string),
            subtitle: tracks.and_then(Tracks::burned).map(str::to_string),
            sidecar: tracks.and_then(Tracks::sub_file),
        }
    }

    pub fn opened(&self) -> Option<Open<'_>> {
        let playable = self.playable.as_ref()?;
        Some(Open {
            url: &playable.url,
            title: &self.title,
            start_secs: self.start_secs(),
            tracks: self.tracks.as_ref(),
            kind: self.kind,
            headers: &playable.headers,
            sidecar: playable.sidecar.as_ref().and_then(|sub| sub.location()),
            converted: playable.method != Method::Direct,
        })
    }

    /// The server may have settled a different version than the one the tracks were
    /// counted in, and their positions would then name tracks of another file.
    pub fn settle(&mut self, playable: Playable) {
        let elsewhere = match (&playable.source, &self.part_id) {
            (Some(chosen), Some(counted)) => chosen != counted,
            _ => false,
        };
        if elsewhere && self.tracks.is_some() {
            tracing::debug!(title = %self.title, "the server chose another version");
            self.tracks = None;
        }
        self.item.settled = Settled {
            play_session: playable.session.as_ref().map(|s| s.id().to_string()),
            source: playable.source.clone().or_else(|| self.part_id.clone()),
            method: Some(playable.method),
        };
        self.playable = Some(playable);
    }

    pub fn log_how(&self) {
        let Some(playable) = &self.playable else {
            return;
        };
        let how = match playable.method {
            Method::Direct => return tracing::info!("playing {} as it stands", self.title),
            Method::Remux => "repackaged",
            Method::DirectStream => "with its sound re-encoded",
            Method::Transcode => "re-encoded",
        };
        if playable.reasons.is_empty() {
            tracing::info!("playing {} {how}", self.title);
        } else {
            let reasons = playable.reasons.join(", ");
            tracing::info!("playing {} {how}, because {reasons}", self.title);
        }
    }

    pub fn started(&self, queued: Option<Slot>) -> Playback {
        Playback::Started {
            title: self.title.clone(),
            id: self.item.id.clone(),
            key: self.item.key.clone(),
            kind: self.kind,
            position_ms: self.start_ms,
            duration_ms: self.duration_ms,
            version: self.item.settled.source.clone(),
            queued,
        }
    }

    pub(super) fn start_secs(&self) -> f64 {
        self.start_ms as f64 / 1000.0
    }
}

pub(super) async fn with_markers(server: &Server, entry: &mut Entry) {
    if !entry.segments.is_empty() || entry.kind != Kind::Video {
        return;
    }
    match server.markers(&entry.item.id).await {
        Ok(markers) => entry.segments = Skipper::segments(&markers),
        Err(e) => tracing::debug!("could not load the markers for {}: {e:#}", entry.title),
    }
}

fn plays(item: &Item) -> bool {
    matches!(
        item.kind.as_deref(),
        Some("movie" | "episode" | "track" | "clip")
    )
}

fn asked_of(kind: Kind, quality: Quality) -> Quality {
    match kind {
        Kind::Video => quality,
        Kind::Music => Quality::Original,
    }
}

/// Named by the show or the album, not the episode or the track: a server asked to queue
/// one file answers with a queue of that one file.
fn queue_of(item: &Item) -> Option<Follow> {
    let (id, queue) = match item.kind.as_deref()? {
        "episode" => (item.grandparent_id.clone()?, Queue::Video),
        "track" => (item.parent_id.clone()?, Queue::Audio),
        _ => return None,
    };
    Some(Follow::Siblings { id, queue })
}

fn queue_on(item: &Item) -> Queue {
    match Kind::of(item) {
        Kind::Music => Queue::Audio,
        Kind::Video => Queue::Video,
    }
}

pub struct Request {
    pub entry: Entry,
    pub follow: Option<Follow>,
}

impl Request {
    pub fn new(server: &Server, item: &Item) -> Result<Self, String> {
        Ok(Request {
            entry: Entry::from_metadata(server, item)?,
            follow: queue_of(item),
        })
    }

    pub fn starting_at(server: &Server, item: &Item, offset_ms: i64) -> Result<Self, String> {
        let mut request = Request::new(server, item)?;
        request.entry.start_ms = offset_ms;
        Ok(request)
    }

    pub fn from_playlist(server: &Server, item: &Item, id: String) -> Result<Self, String> {
        Ok(Request {
            entry: Entry::from_metadata(server, item)?,
            follow: Some(Follow::Playlist {
                id,
                queue: queue_on(item),
            }),
        })
    }
}

pub(super) async fn with_tracks(server: &Server, entry: &mut Entry) {
    if entry.tracks.is_some() && entry.file.is_some() && entry.part_id.is_some() {
        return;
    }
    match server.metadata(&entry.item.id).await {
        Ok(container) => {
            let Some(mut item) = container.items.into_iter().next() else {
                return;
            };
            if entry.file.is_some() {
                let named = entry.part_id.as_deref();
                let found = named.and_then(|part| item.version_with(part));
                item.version = found.or(Some(entry.media_index));
            }
            let part = item.best_part();
            entry.media_index = item.best_media_index().unwrap_or(0);
            entry.tracks = part.and_then(|part| Tracks::from_part(server, part));
            entry.segments = Skipper::segments_of(&item);
            if entry.part_id.is_none() {
                entry.part_id = part.and_then(|part| part.id.clone());
            }
            if entry.file.is_none() {
                entry.file = part.and_then(|part| part.path.clone());
                if entry.duration_ms == 0 {
                    entry.duration_ms = item.duration_ms.unwrap_or(0);
                }
            }
        }
        Err(e) => tracing::warn!("could not load the tracks for {}: {e:#}", entry.title),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn markers_that_mean_nothing_are_asked_for_again() {
        use wiremock::{matchers::path, Mock, MockServer, ResponseTemplate};

        let plex = MockServer::start().await;
        Mock::given(path("/library/metadata/1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": { "Metadata": [{
                    "ratingKey": "1",
                    "Marker": [{ "type": "intro", "startTimeOffset": 0, "endTimeOffset": 9 }],
                }] },
            })))
            .expect(1)
            .mount(&plex)
            .await;
        let mut item = playable();
        item.id = Some("1".into());
        item.markers = vec![crate::media::Marker {
            kind: Some("intro".into()),
            start_ms: Some(9),
            end_ms: Some(0),
        }];
        let server = stub_server(&plex);
        let mut entry = Entry::from_metadata(&server, &item).expect("playable");
        with_markers(&server, &mut entry).await;
        assert_eq!(entry.segments.len(), 1);
    }

    use crate::playback::fixtures::*;

    #[test]
    fn a_track_is_music_and_an_episode_is_not() {
        assert_eq!(Kind::of(&track("201", 1)), Kind::Music);
        assert_eq!(Kind::of(&episode("101", 1)), Kind::Video);
    }

    #[test]
    fn everything_under_an_artist_counts_as_music() {
        for kind in ["track", "album", "artist"] {
            let mut item = track("201", 1);
            item.kind = Some(kind.into());
            assert_eq!(Kind::of(&item), Kind::Music, "{kind}");
        }
    }

    #[test]
    fn plex_is_told_music_is_music_so_it_scrobbles_to_the_right_place() {
        assert_eq!(Kind::Music.as_plex(), "music");
        assert_eq!(Kind::Video.as_plex(), "video");
    }

    #[test]
    fn an_episode_queues_its_show_and_a_track_queues_its_album() {
        assert_eq!(
            queue_of(&of_kind("episode")),
            Some(Follow::Siblings {
                id: "10135".into(),
                queue: Queue::Video,
            })
        );
        assert_eq!(
            queue_of(&of_kind("track")),
            Some(Follow::Siblings {
                id: "500".into(),
                queue: Queue::Audio,
            })
        );
    }

    #[test]
    fn a_film_has_nothing_to_step_on_to() {
        assert_eq!(queue_of(&of_kind("movie")), None);
    }

    #[test]
    fn an_item_that_never_said_what_it_belongs_to_is_played_on_its_own() {
        let mut orphan = of_kind("track");
        orphan.parent_id = None;
        assert_eq!(queue_of(&orphan), None);
    }

    #[test]
    fn picking_a_track_asks_for_music_playback_of_the_whole_album() {
        let request = Request::new(&test_server(), &of_kind("track")).expect("playable");
        assert_eq!(request.entry.kind, Kind::Music);
        assert_eq!(
            request.follow,
            Some(Follow::Siblings {
                id: "500".into(),
                queue: Queue::Audio,
            })
        );
    }

    #[test]
    fn a_play_request_names_the_best_file_and_carries_the_saved_offset() {
        let entry = Request::new(&test_server(), &playable())
            .expect("playable")
            .entry;

        assert_eq!(
            entry.file.as_deref(),
            Some("/library/parts/2/file.mkv"),
            "the highest-resolution media should be chosen"
        );
        assert_eq!(entry.title, "Stalker (1979)");
        assert_eq!(
            entry.start_ms, 120_000,
            "playback should resume, not restart"
        );
        assert_eq!(entry.duration_ms, 9_660_000);
        assert_eq!(entry.item.id, "901");
        assert_eq!(entry.item.key, "/library/metadata/901");
    }

    #[test]
    fn music_is_always_the_file_itself_whatever_the_ladder_says() {
        let mut song = playable();
        song.kind = Some("track".into());

        let entry = Entry::from_metadata(&test_server(), &song).expect("playable");

        assert_eq!(entry.kind, Kind::Music);
        assert_eq!(
            entry.wanted("4 Mbps".parse().unwrap()).quality,
            Quality::Original,
            "so the server is asked the direct-play question, not a conversion one"
        );
    }

    #[test]
    fn what_is_asked_about_is_what_is_then_fetched() {
        let four: Quality = "4 Mbps".parse().unwrap();
        let entry = Entry::from_metadata(&test_server(), &playable()).expect("playable");
        let wanted = entry.wanted(four);

        assert_eq!(wanted.kind, Kind::Video);
        assert_eq!(wanted.id, "901");
        assert_eq!(wanted.media_index, entry.media_index);
        assert_eq!(wanted.quality, four);
        assert_eq!(wanted.file, Some("/library/parts/2/file.mkv"));
    }

    #[test]
    fn everything_but_the_file_itself_is_opened_as_a_conversion() {
        let mut entry = Entry::from_metadata(&test_server(), &playable()).expect("playable");
        for (method, converted) in [
            (Method::Direct, false),
            (Method::Remux, true),
            (Method::DirectStream, true),
            (Method::Transcode, true),
        ] {
            entry.settle(Playable {
                method,
                ..conversion("abc")
            });
            let opened = entry.opened().expect("settled");
            assert_eq!(opened.converted, converted, "{method:?}");
        }
    }

    #[test]
    fn the_version_that_plays_is_the_one_the_server_settled() {
        let mut entry = playing(None);
        entry.settle(conversion("abc"));
        assert!(
            matches!(entry.started(None), Playback::Started { version, .. } if version == entry.part_id)
        );
        entry.settle(Playable {
            source: Some("other".into()),
            ..conversion("abc")
        });
        assert!(
            matches!(entry.started(None), Playback::Started { version: Some(it), .. } if it == "other")
        );
    }

    #[test]
    fn an_unwatched_item_starts_from_the_beginning() {
        let mut item = playable();
        item.offset_ms = None;

        let request = Request::new(&test_server(), &item).expect("playable");
        assert_eq!(request.entry.start_ms, 0);
    }

    #[test]
    fn only_an_episode_brings_the_rest_of_the_show_along() {
        let film = Request::new(&test_server(), &playable()).expect("playable");
        assert_eq!(film.follow, None, "a film has nothing to step to");

        let mut episode = playable();
        episode.kind = Some("episode".into());
        episode.grandparent_id = Some("300".into());

        let request = Request::new(&test_server(), &episode).expect("playable");
        assert_eq!(
            request.follow,
            Some(Follow::Siblings {
                id: "300".into(),
                queue: Queue::Video,
            })
        );
    }

    #[test]
    fn anything_out_of_a_playlist_is_followed_by_the_playlist() {
        let film =
            Request::from_playlist(&test_server(), &playable(), "10681".into()).expect("playable");
        assert_eq!(
            film.follow,
            Some(Follow::Playlist {
                id: "10681".into(),
                queue: Queue::Video,
            }),
        );

        let mut song = playable();
        song.kind = Some("track".into());
        let track = Request::from_playlist(&test_server(), &song, "1937".into()).expect("playable");
        assert_eq!(
            track.follow,
            Some(Follow::Playlist {
                id: "1937".into(),
                queue: Queue::Audio,
            }),
            "a music playlist builds a music queue",
        );
    }

    #[test]
    fn an_item_a_remote_chose_starts_where_the_remote_said_not_where_plex_left_off() {
        let request = Request::starting_at(&test_server(), &playable(), 61_000).expect("playable");
        assert_eq!(request.entry.start_ms, 61_000);
    }

    #[test]
    fn a_remote_asking_for_the_beginning_gets_the_beginning() {
        let request = Request::starting_at(&test_server(), &playable(), 0).expect("playable");
        assert_eq!(request.entry.start_ms, 0);
    }

    #[tokio::test]
    async fn an_item_listed_with_its_streams_but_not_its_markers_still_finds_them() {
        let plex = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::path("/library/metadata/1"))
            .and(wiremock::matchers::query_param("includeMarkers", "1"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"MediaContainer": {"Metadata": [{"ratingKey": "1",
                    "Marker": [{"type": "intro", "startTimeOffset": 71927, "endTimeOffset": 105196}]}]}}),
            ))
            .expect(1)
            .mount(&plex)
            .await;
        let server = stub_server(&plex);
        let mut entry = playing(Some(tracks(Some(1), crate::playback::Subtitle::Off)));

        with_tracks(&server, &mut entry).await;
        with_markers(&server, &mut entry).await;

        assert_eq!(
            entry.segments,
            vec![Segment {
                stretch: crate::playback::markers::Stretch::Intro,
                start_ms: 71927,
                end_ms: 105196,
            }]
        );
    }
}
