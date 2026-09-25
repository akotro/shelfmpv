//! What to play: one playable thing, what it belongs to, and how to ask for it.

use anyhow::Result;

use crate::event::Playback;
use crate::plex::models::Metadata;

use super::markers::{Segment, Skipper};
use super::tracks::Tracks;
use crate::plex::timeline::{Item, Queued};
use crate::plex::{Queue, Server, Wanted};
use crate::quality::Quality;
use uuid::Uuid;

/// What is being played. Music is not video with a different icon: an album is meant to
/// be heard end to end, so it is handed to mpv whole and decoded across track boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Video,
    Music,
}

impl Kind {
    pub fn of(item: &Metadata) -> Self {
        match item.kind.as_deref() {
            Some("track" | "album" | "artist") => Self::Music,
            _ => Self::Video,
        }
    }

    /// What Plex calls this in a timeline. Its vocabulary is narrower than ours.
    pub fn as_plex(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Music => "music",
        }
    }
}

/// One file in mpv's playlist, with everything needed to play it and to report it.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub url: String,
    pub title: String,
    pub item: Item,
    pub start_ms: i64,
    pub duration_ms: i64,
    pub tracks: Option<Tracks>,
    pub kind: Kind,
    /// The file a track choice would be remembered against.
    pub part_id: Option<String>,
    /// Which version of the item this is, by position. Plex names versions by index, and
    /// asking it about the file we are about to open means naming the same one we chose.
    pub media_index: usize,
    pub part_index: usize,
    /// Only ever filled from a full metadata fetch; listings carry no markers.
    pub segments: Vec<Segment>,
    /// Which slot of the play queue this is, when it came from one. A queue can hold the
    /// same item twice, so this and not the rating key is what names a position.
    pub queue_item_id: Option<i64>,
    /// The conversion this entry will be fetched as, named by us so that it is ours to
    /// end. `None` where the file is being played as it is, which is the usual case.
    pub session: Option<String>,
}

impl Entry {
    pub fn from_metadata(
        server: &Server,
        item: &Metadata,
        quality: Quality,
    ) -> Result<Self, String> {
        let title = item.display_title();
        let rating_key = item
            .rating_key
            .clone()
            .ok_or_else(|| "item has no ratingKey".to_string())?;
        let part_key = item
            .best_part()
            .and_then(|part| part.key.clone())
            .ok_or_else(|| format!("no playable file for {title}"))?;

        let tracks = item
            .best_part()
            .and_then(|part| Tracks::from_part(server, part));
        let media_index = item.best_media_index().unwrap_or(0);
        let kind = Kind::of(item);
        let quality = asked_of(kind, quality);
        // A conversion is named before it is asked for, so that the name is ours to stop
        // by. Building the url starts nothing: the server only hears about the session
        // when mpv fetches it, which is what makes a whole queue of these cheap.
        let session = quality.converts().then(|| Uuid::new_v4().to_string());
        let wanted = Wanted {
            kind: kind.as_plex(),
            rating_key: &rating_key,
            media_index,
            // `best_part` takes the first part of that version, so this is its position.
            part_index: 0,
            quality,
            subtitle: tracks.as_ref().and_then(Tracks::burned).map(str::to_string),
        };

        Ok(Self {
            url: match &session {
                None => server.part_url(&part_key),
                Some(session) => server.transcode_url(&wanted, session),
            },
            item: Item::new(
                rating_key,
                item.key.clone().unwrap_or_else(|| part_key.clone()),
            ),
            title,
            start_ms: item.view_offset.unwrap_or(0),
            duration_ms: item.duration.unwrap_or(0),
            tracks,
            kind,
            part_id: item.best_part().and_then(|part| part.id.clone()),
            media_index,
            part_index: 0,
            segments: Skipper::segments_of(item),
            queue_item_id: item.play_queue_item_id,
            session,
        })
    }

    /// What to ask the server about this entry: which file, and how much of it.
    ///
    /// The same description the url was built from, so that what is asked about and what
    /// is then fetched are the same thing rather than two guesses that happen to agree.
    pub fn wanted(&self, quality: Quality) -> Wanted<'_> {
        Wanted {
            kind: self.kind.as_plex(),
            rating_key: &self.item.rating_key,
            media_index: self.media_index,
            part_index: self.part_index,
            quality: asked_of(self.kind, quality),
            subtitle: self
                .tracks
                .as_ref()
                .and_then(Tracks::burned)
                .map(str::to_string),
        }
    }

    /// The profile claim this entry has to be fetched under.
    ///
    /// Only a conversion has one. Claiming a profile for a file being played as it is
    /// would be claiming limits mpv does not have, to a server that was never asked to
    /// convert anything - and the profiles that can convert all claim plenty.
    pub fn profile<'a>(&self, converting: &'a str) -> Option<&'a str> {
        self.session.as_ref().map(|_| converting)
    }

    /// How this entry announces itself to the rest of the program.
    pub fn started(&self, queued: Option<Queued>) -> Playback {
        Playback::Started {
            title: self.title.clone(),
            rating_key: self.item.rating_key.clone(),
            key: self.item.key.clone(),
            kind: self.kind,
            duration_ms: self.duration_ms,
            queued,
        }
    }

    pub(super) fn start_secs(&self) -> f64 {
        self.start_ms as f64 / 1000.0
    }
}

/// What to queue up behind the chosen item. The kind of queue is never known without
/// knowing which list it is a queue of, so the two travel as one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Follow {
    /// Whatever the server says follows the item itself: the rest of the show and then
    /// the next season, or the rest of the album.
    Item(Queue),
    /// The rest of the playlist it was picked out of, which is a different list. A track
    /// in a mix is followed by the mix, not by its album.
    Playlist { id: String, queue: Queue },
}

/// What is actually asked for, given what is being played.
///
/// The ladder is a picture-quality ladder: its rungs are video bitrates and resolutions,
/// which mean nothing to an album. Music is always the file itself. Decided here rather
/// than at the menu so that a queue holding both converts its video and leaves its music
/// alone, and so that turning the quality down does not quietly re-encode a library of
/// flac against a video bitrate.
fn asked_of(kind: Kind, quality: Quality) -> Quality {
    match kind {
        Kind::Video => quality,
        Kind::Music => Quality::Original,
    }
}

/// An episode queues the rest of its show and a track the rest of its album; a film has
/// nothing to step on to. The server works out what actually follows, so the only thing
/// it needs told is which kind of queue to build.
fn queue_of(item: &Metadata) -> Option<Queue> {
    match item.kind.as_deref() {
        Some("episode") => Some(Queue::Video),
        Some("track") => Some(Queue::Audio),
        _ => None,
    }
}

/// A playlist is followed by the rest of itself whatever is on it, so anything picked out
/// of one has something after it - including a film, which on its own would not.
fn queue_on(item: &Metadata) -> Queue {
    match Kind::of(item) {
        Kind::Music => Queue::Audio,
        Kind::Video => Queue::Video,
    }
}

pub struct Request {
    pub entry: Entry,
    /// What to queue up behind this item, if anything follows it at all.
    pub follow: Option<Follow>,
}

impl Request {
    /// Play an item from wherever Plex says it was left.
    pub fn new(server: &Server, item: &Metadata, quality: Quality) -> Result<Self, String> {
        Ok(Request {
            entry: Entry::from_metadata(server, item, quality)?,
            follow: queue_of(item).map(Follow::Item),
        })
    }

    /// The same, for an item a controller chose. Its offset wins over Plex's stored
    /// resume point, because it is what the person just picked.
    pub fn starting_at(
        server: &Server,
        item: &Metadata,
        quality: Quality,
        offset_ms: i64,
    ) -> Result<Self, String> {
        let mut request = Request::new(server, item, quality)?;
        request.entry.start_ms = offset_ms;
        Ok(request)
    }

    /// The same, for an item picked out of a playlist, which is what it will be followed
    /// by rather than its own surroundings.
    pub fn from_playlist(
        server: &Server,
        item: &Metadata,
        quality: Quality,
        id: String,
    ) -> Result<Self, String> {
        Ok(Request {
            entry: Entry::from_metadata(server, item, quality)?,
            follow: Some(Follow::Playlist {
                id,
                queue: queue_on(item),
            }),
        })
    }
}

/// The row we were handed came from a listing, so mpv would otherwise start on whichever
/// tracks it picks for itself rather than the ones Plex remembers.
pub(super) async fn with_tracks(server: &Server, entry: &mut Entry) {
    if entry.tracks.is_some() {
        return;
    }
    match server.metadata(&entry.item.rating_key).await {
        Ok(container) => {
            let item = container.metadata.first();
            entry.tracks = item
                .and_then(Metadata::best_part)
                .and_then(|part| Tracks::from_part(server, part));
            // The listing this entry was built from had no markers either.
            entry.segments = item.map(Skipper::segments_of).unwrap_or_default();
        }
        Err(e) => tracing::warn!("could not load the tracks for {}: {e:#}", entry.title),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::playback::fixtures::*;

    #[test]
    fn a_track_is_music_and_an_episode_is_not() {
        assert_eq!(Kind::of(&track("201", 1)), Kind::Music);
        assert_eq!(Kind::of(&episode("101", 1)), Kind::Video);
    }

    /// The whole container counts as music, so picking an album plays it as one.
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
    fn an_episode_queues_video_and_a_track_queues_audio() {
        assert_eq!(queue_of(&of_kind("episode")), Some(Queue::Video));
        assert_eq!(queue_of(&of_kind("track")), Some(Queue::Audio));
    }

    #[test]
    fn a_film_has_nothing_to_step_on_to() {
        assert_eq!(queue_of(&of_kind("movie")), None);
    }

    /// Finding the season was once our job, so an item whose listing happened to carry no
    /// parent key was played on its own. The server is asked directly now and works out
    /// what follows from the item itself, so a gap in our copy of the listing costs
    /// nothing.
    #[test]
    fn a_missing_parent_no_longer_costs_an_item_its_queue() {
        let mut orphan = of_kind("track");
        orphan.parent_rating_key = None;
        assert_eq!(queue_of(&orphan), Some(Queue::Audio));
    }

    #[test]
    fn picking_a_track_asks_for_music_playback_of_the_whole_album() {
        let request =
            Request::new(&test_server(), &of_kind("track"), Quality::Original).expect("playable");
        assert_eq!(request.entry.kind, Kind::Music);
        assert_eq!(request.follow, Some(Follow::Item(Queue::Audio)));
    }

    #[test]
    fn a_play_request_carries_the_direct_play_url_and_the_saved_offset() {
        let entry = Request::new(&test_server(), &playable(), Quality::Original)
            .expect("playable")
            .entry;

        assert_eq!(
            entry.url, "http://server:32400/library/parts/2/file.mkv",
            "the highest-resolution media should be chosen"
        );
        assert_eq!(entry.title, "Stalker (1979)");
        assert_eq!(
            entry.start_ms, 120_000,
            "playback should resume, not restart"
        );
        assert_eq!(entry.duration_ms, 9_660_000);
        assert_eq!(entry.item.rating_key, "901");
        assert_eq!(entry.item.key, "/library/metadata/901");
    }

    /// Unless a ceiling was asked for, nothing about this changed: the file itself, by
    /// its own url, with no session to clean up afterwards.
    #[test]
    fn the_file_itself_is_fetched_directly_and_leaves_nothing_behind() {
        let entry =
            Entry::from_metadata(&test_server(), &playable(), Quality::Original).expect("playable");

        assert_eq!(entry.url, "http://server:32400/library/parts/2/file.mkv");
        assert_eq!(
            entry.session, None,
            "nothing was started, so nothing to stop"
        );
    }

    /// A ceiling makes the entry a conversion, named up front so that it is ours to end.
    #[test]
    fn a_ceiling_turns_the_entry_into_a_conversion_it_can_name() {
        let entry = Entry::from_metadata(&test_server(), &playable(), "4 Mbps".parse().unwrap())
            .expect("playable");

        let session = entry.session.clone().expect("a conversion is named");
        assert!(
            entry
                .url
                .contains("/video/:/transcode/universal/start.m3u8"),
            "{}",
            entry.url
        );
        assert!(
            entry.url.contains(&format!("session={session}")),
            "{}",
            entry.url
        );
        assert!(entry.url.contains("maxVideoBitrate=4000"), "{}", entry.url);
    }

    /// mpv is handed the whole queue at once and each item is its own conversion, so two
    /// entries sharing a name would have one of them stopping the other's stream.
    #[test]
    fn every_entry_names_its_own_conversion() {
        let four = "4 Mbps".parse().unwrap();
        let one = Entry::from_metadata(&test_server(), &playable(), four).expect("playable");
        let two = Entry::from_metadata(&test_server(), &playable(), four).expect("playable");

        assert_ne!(one.session, two.session);
        assert_ne!(one.url, two.url);
    }

    /// A rung names a video bitrate and a resolution. An album has neither, and asking
    /// the server to fit a flac under a picture-quality ceiling would re-encode a library
    /// nobody asked to have re-encoded.
    #[test]
    fn music_is_always_the_file_itself_whatever_the_ladder_says() {
        let mut song = playable();
        song.kind = Some("track".into());

        let entry = Entry::from_metadata(&test_server(), &song, "4 Mbps".parse().unwrap())
            .expect("playable");

        assert_eq!(entry.kind, Kind::Music);
        assert_eq!(entry.session, None, "nothing was converted");
        assert_eq!(entry.url, "http://server:32400/library/parts/2/file.mkv");
        assert_eq!(
            entry.wanted("4 Mbps".parse().unwrap()).quality,
            Quality::Original,
            "and the server is asked the direct-play question, not a conversion one"
        );
    }

    /// mpv fetches a converted stream itself and the server answers as whatever profile
    /// the request claims, so the claim has to travel with mpv. A file played as it is was
    /// never agreed as a profile at all.
    #[test]
    fn only_a_conversion_is_fetched_under_a_profile() {
        let direct =
            Entry::from_metadata(&test_server(), &playable(), Quality::Original).expect("playable");
        assert_eq!(direct.profile("X-Plex-Client-Profile-Name: PHT"), None);

        let converted =
            Entry::from_metadata(&test_server(), &playable(), "4 Mbps".parse().unwrap())
                .expect("playable");
        assert_eq!(
            converted.profile("X-Plex-Client-Profile-Name: PHT"),
            Some("X-Plex-Client-Profile-Name: PHT")
        );
    }

    /// The question asked about a file and the url then fetched have to describe the same
    /// thing, or the server approves one stream and is sent for another.
    #[test]
    fn what_is_asked_about_is_what_is_then_fetched() {
        let four: Quality = "4 Mbps".parse().unwrap();
        let entry = Entry::from_metadata(&test_server(), &playable(), four).expect("playable");
        let wanted = entry.wanted(four);

        assert_eq!(wanted.kind, "video");
        assert_eq!(wanted.rating_key, "901");
        assert_eq!(wanted.media_index, entry.media_index);
        assert_eq!(wanted.quality, four);
    }

    #[test]
    fn an_unwatched_item_starts_from_the_beginning() {
        let mut item = playable();
        item.view_offset = None;

        let request = Request::new(&test_server(), &item, Quality::Original).expect("playable");
        assert_eq!(request.entry.start_ms, 0);
    }

    #[test]
    fn only_an_episode_brings_the_rest_of_the_show_along() {
        let film = Request::new(&test_server(), &playable(), Quality::Original).expect("playable");
        assert_eq!(film.follow, None, "a film has nothing to step to");

        let mut episode = playable();
        episode.kind = Some("episode".into());
        episode.parent_rating_key = Some("300".into());

        let request = Request::new(&test_server(), &episode, Quality::Original).expect("playable");
        assert_eq!(request.follow, Some(Follow::Item(Queue::Video)));
    }

    /// A film has nothing to step on to, so on its own it queues nothing. Picked out of
    /// a playlist it does have something after it, and that has to be the playlist rather
    /// than the film's own surroundings.
    #[test]
    fn anything_out_of_a_playlist_is_followed_by_the_playlist() {
        let film = Request::from_playlist(
            &test_server(),
            &playable(),
            Quality::Original,
            "10681".into(),
        )
        .expect("playable");
        assert_eq!(
            film.follow,
            Some(Follow::Playlist {
                id: "10681".into(),
                queue: Queue::Video,
            }),
        );

        let mut song = playable();
        song.kind = Some("track".into());
        let track = Request::from_playlist(&test_server(), &song, Quality::Original, "1937".into())
            .expect("playable");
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
        // The stored resume point on this item is two minutes in.
        let request = Request::starting_at(&test_server(), &playable(), Quality::Original, 61_000)
            .expect("playable");
        assert_eq!(request.entry.start_ms, 61_000);
    }

    #[test]
    fn a_remote_asking_for_the_beginning_gets_the_beginning() {
        let request = Request::starting_at(&test_server(), &playable(), Quality::Original, 0)
            .expect("playable");
        assert_eq!(request.entry.start_ms, 0);
    }
}
