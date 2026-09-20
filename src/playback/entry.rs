//! What to play: one playable thing, what it belongs to, and how to ask for it.

use anyhow::Result;

use crate::event::Playback;
use crate::plex::models::Metadata;

use super::markers::{Segment, Skipper};
use super::tracks::Tracks;
use crate::plex::timeline::Item;
use crate::plex::Server;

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
    /// Only ever filled from a full metadata fetch; listings carry no markers.
    pub segments: Vec<Segment>,
}

impl Entry {
    pub fn from_metadata(server: &Server, item: &Metadata) -> Result<Self, String> {
        let title = item.display_title();
        let rating_key = item
            .rating_key
            .clone()
            .ok_or_else(|| "item has no ratingKey".to_string())?;
        let part_key = item
            .best_part()
            .and_then(|part| part.key.clone())
            .ok_or_else(|| format!("no playable file for {title}"))?;

        Ok(Self {
            url: server.part_url(&part_key),
            item: Item::new(
                rating_key,
                item.key.clone().unwrap_or_else(|| part_key.clone()),
            ),
            title,
            start_ms: item.view_offset.unwrap_or(0),
            duration_ms: item.duration.unwrap_or(0),
            tracks: item
                .best_part()
                .and_then(|part| Tracks::from_part(server, part)),
            kind: Kind::of(item),
            part_id: item.best_part().and_then(|part| part.id.clone()),
            segments: Skipper::segments_of(item),
        })
    }

    /// How this entry announces itself to the rest of the program.
    pub fn started(&self) -> Playback {
        Playback::Started {
            title: self.title.clone(),
            rating_key: self.item.rating_key.clone(),
            key: self.item.key.clone(),
            kind: self.kind,
            duration_ms: self.duration_ms,
        }
    }

    pub(super) fn start_secs(&self) -> f64 {
        self.start_ms as f64 / 1000.0
    }
}

/// The container to build a playlist from: the season around an episode, or the album
/// around a track. It goes into mpv's playlist whole, so `<` / `>` step within it
/// without restarting the player, and so music can be decoded across the boundaries.
///
/// `show` and `index` only apply to a season, and only so a finale can roll into the
/// next one; an album has nothing to roll into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Siblings {
    pub rating_key: String,
    pub show: Option<String>,
    pub index: Option<i64>,
}

impl Siblings {
    /// An episode queues its season and a track queues its album; a film has nothing to
    /// step to.
    fn of(item: &Metadata) -> Option<Self> {
        match item.kind.as_deref() {
            Some("episode") => Some(Siblings {
                rating_key: item.parent_rating_key.clone()?,
                show: item.grandparent_rating_key.clone(),
                index: item.parent_index,
            }),
            Some("track") => Some(Siblings {
                rating_key: item.parent_rating_key.clone()?,
                show: None,
                index: None,
            }),
            _ => None,
        }
    }
}

pub struct Request {
    pub entry: Entry,
    pub siblings: Option<Siblings>,
}

impl Request {
    /// Play an item from wherever Plex says it was left.
    pub fn new(server: &Server, item: &Metadata) -> Result<Self, String> {
        Ok(Request {
            entry: Entry::from_metadata(server, item)?,
            siblings: Siblings::of(item),
        })
    }

    /// The same, for an item a controller chose. Its offset wins over Plex's stored
    /// resume point, because it is what the person just picked.
    pub fn starting_at(server: &Server, item: &Metadata, offset_ms: i64) -> Result<Self, String> {
        let mut request = Request::new(server, item)?;
        request.entry.start_ms = offset_ms;
        Ok(request)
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
    fn an_episode_queues_its_season_and_remembers_which_show_it_came_from() {
        let siblings = Siblings::of(&of_kind("episode")).expect("an episode has siblings");
        assert_eq!(siblings.rating_key, "500");
        assert_eq!(siblings.show.as_deref(), Some("10135"));
        assert_eq!(siblings.index, Some(2));
    }

    /// An album is the end of the line: there is no next album to roll into.
    #[test]
    fn a_track_queues_its_album_and_nothing_beyond_it() {
        let siblings = Siblings::of(&of_kind("track")).expect("a track has siblings");
        assert_eq!(siblings.rating_key, "500");
        assert_eq!(siblings.show, None);
        assert_eq!(siblings.index, None);
    }

    #[test]
    fn a_film_has_nothing_to_step_on_to() {
        assert!(Siblings::of(&of_kind("movie")).is_none());
    }

    #[test]
    fn something_with_no_parent_is_played_on_its_own() {
        let mut orphan = of_kind("track");
        orphan.parent_rating_key = None;
        assert!(Siblings::of(&orphan).is_none());
    }

    #[test]
    fn picking_a_track_asks_for_music_playback_of_the_whole_album() {
        let request = Request::new(&test_server(), &of_kind("track")).expect("playable");
        assert_eq!(request.entry.kind, Kind::Music);
        assert_eq!(request.siblings.expect("the album").rating_key, "500");
    }

    #[test]
    fn a_play_request_carries_the_direct_play_url_and_the_saved_offset() {
        let entry = Request::new(&test_server(), &playable())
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

    #[test]
    fn an_unwatched_item_starts_from_the_beginning() {
        let mut item = playable();
        item.view_offset = None;

        let request = Request::new(&test_server(), &item).expect("playable");
        assert_eq!(request.entry.start_ms, 0);
    }

    #[test]
    fn only_an_episode_brings_its_season_along_as_a_playlist() {
        let film = Request::new(&test_server(), &playable()).expect("playable");
        assert_eq!(film.siblings, None, "a film has nothing to step to");

        let mut episode = playable();
        episode.kind = Some("episode".into());
        episode.parent_rating_key = Some("300".into());
        episode.grandparent_rating_key = Some("10135".into());
        episode.parent_index = Some(2);

        let request = Request::new(&test_server(), &episode).expect("playable");
        assert_eq!(
            request.siblings,
            Some(Siblings {
                rating_key: "300".into(),
                show: Some("10135".into()),
                index: Some(2),
            })
        );
    }

    #[test]
    fn an_episode_with_no_season_still_plays_on_its_own() {
        let mut episode = playable();
        episode.kind = Some("episode".into());
        episode.parent_rating_key = None;

        let request = Request::new(&test_server(), &episode).expect("playable");
        assert_eq!(request.siblings, None);
    }

    #[test]
    fn an_item_a_remote_chose_starts_where_the_remote_said_not_where_plex_left_off() {
        // The stored resume point on this item is two minutes in.
        let request = Request::starting_at(&test_server(), &playable(), 61_000).expect("playable");
        assert_eq!(request.entry.start_ms, 61_000);
    }

    #[test]
    fn a_remote_asking_for_the_beginning_gets_the_beginning() {
        let request = Request::starting_at(&test_server(), &playable(), 0).expect("playable");
        assert_eq!(request.entry.start_ms, 0);
    }
}
