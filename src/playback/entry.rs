//! What to play: one playable thing, what it belongs to, and how to ask for it.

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

/// One file in mpv's playlist, with everything needed to play it and to report it.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// Where the file is, as the server names it. Not a url: what to fetch is the
    /// server's to settle, and it settles it per entry at the moment mpv is handed one.
    /// `None` until known, for a row out of a listing that does not say what files an
    /// item has - which is all of them, on Jellyfin.
    pub file: Option<String>,
    pub title: String,
    pub item: Playing,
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
    /// same item twice, so this and not the rating key is what names a position. A string
    /// because not every server numbers its slots.
    pub queue_item_id: Option<String>,
    /// How the server settled on sending this, once it has been asked. `None` for an
    /// entry mpv was never handed - a season is queued in full and quitting part way
    /// through leaves the rest of it unsettled, which is also what makes it nothing to
    /// tidy up after.
    pub playable: Option<Playable>,
}

impl Entry {
    pub fn from_metadata(server: &Server, item: &Item) -> Result<Self, String> {
        let title = item.display_title();
        let rating_key = item
            .id
            .clone()
            .ok_or_else(|| "item has no ratingKey".to_string())?;
        let part_key = item.best_part().and_then(|part| part.path.clone());
        // Only something that plays, from a listing that did not say what files it has, is
        // let through without one, to have it looked up before it is opened. Anything else
        // is refused here, where saying so is cheap.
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
            part_index: 0,
            segments: Skipper::segments_of(item),
            queue_item_id: item.queue_id.clone(),
            playable: None,
        })
    }

    /// What to ask the server about this entry: which file, and how much of it.
    ///
    /// The same description the url was built from, so that what is asked about and what
    /// is then fetched are the same thing rather than two guesses that happen to agree.
    pub fn wanted(&self, quality: Quality) -> Wanted<'_> {
        let tracks = self.tracks.as_ref();
        Wanted {
            kind: self.kind,
            id: &self.item.id,
            media_index: self.media_index,
            part_index: self.part_index,
            source: self.part_id.as_deref(),
            quality: asked_of(self.kind, quality),
            file: self.file.as_deref(),
            start_ms: self.start_ms,
            tracks_known: tracks.is_some(),
            audio: tracks.and_then(Tracks::audio_id).map(str::to_string),
            subtitle: tracks.and_then(Tracks::burned).map(str::to_string),
            sidecar: tracks.and_then(Tracks::sub_file),
        }
    }

    /// What mpv is handed for this entry, once the server has settled how.
    pub fn opened(&self) -> Option<Open<'_>> {
        let playable = self.playable.as_ref()?;
        Some(Open {
            url: &playable.url,
            title: &self.title,
            start_secs: self.start_secs(),
            tracks: self.tracks.as_ref(),
            kind: self.kind,
            headers: &playable.headers,
            sidecar: playable.sidecar.as_deref(),
            converted: playable.method != Method::Direct,
        })
    }

    /// Take on how the server settled this entry.
    ///
    /// A server that chose its own version may have chosen a different one from the one
    /// the tracks were counted in. Their positions would then name tracks of another file,
    /// so mpv is left to pick its own rather than be pointed at the wrong ones.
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

    /// Put in the log how the server is having this played, and why it converts where it
    /// said. Once as the entry starts rather than as it is settled: a season is settled all
    /// at once, and most of it is never reached.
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

    /// How this entry announces itself to the rest of the program.
    pub fn started(&self, queued: Option<Slot>) -> Playback {
        Playback::Started {
            title: self.title.clone(),
            id: self.item.id.clone(),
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

/// Learn where the skippable stretches are, where a server keeps them apart from the item.
///
/// Asked only of what is about to play: a queue of a whole season would otherwise cost a
/// request per episode before the first had begun.
pub(super) async fn with_markers(server: &Server, entry: &mut Entry) {
    if !entry.segments.is_empty() || entry.kind != Kind::Video {
        return;
    }
    match server.markers(&entry.item.id).await {
        Ok(Some(markers)) => entry.segments = Skipper::segments(&markers),
        Ok(None) => {}
        Err(e) => tracing::debug!("could not load the markers for {}: {e:#}", entry.title),
    }
}

/// Whether an item is a file that plays, as against something holding files.
fn plays(item: &Item) -> bool {
    matches!(
        item.kind.as_deref(),
        Some("movie" | "episode" | "track" | "clip")
    )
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
/// nothing to step on to.
///
/// The list is named by the show or the album, not by the episode or the track. A server
/// asked to queue one file answers with a queue of that one file, having no way to know
/// the point of the question was everything around it. Which one to start on is asked
/// separately, and an item that never said what it belongs to is played on its own rather
/// than queued around a guess.
fn queue_of(item: &Item) -> Option<Follow> {
    let (id, queue) = match item.kind.as_deref()? {
        "episode" => (item.grandparent_id.clone()?, Queue::Video),
        "track" => (item.parent_id.clone()?, Queue::Audio),
        _ => return None,
    };
    Some(Follow::Siblings { id, queue })
}

/// A playlist is followed by the rest of itself whatever is on it, so anything picked out
/// of one has something after it - including a film, which on its own would not.
fn queue_on(item: &Item) -> Queue {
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
    /// Play an item from wherever the server says it was left.
    pub fn new(server: &Server, item: &Item) -> Result<Self, String> {
        Ok(Request {
            entry: Entry::from_metadata(server, item)?,
            follow: queue_of(item),
        })
    }

    /// The same, for an item a controller chose. Its offset wins over the server's stored
    /// resume point, because it is what the person just picked.
    pub fn starting_at(server: &Server, item: &Item, offset_ms: i64) -> Result<Self, String> {
        let mut request = Request::new(server, item)?;
        request.entry.start_ms = offset_ms;
        Ok(request)
    }

    /// The same, for an item picked out of a playlist, which is what it will be followed
    /// by rather than its own surroundings.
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

/// The row we were handed came from a listing, so mpv would otherwise start on whichever
/// tracks it picks for itself rather than the ones the server would start it on.
///
/// A row that did not even say which files the item has learns that here too, from the
/// same answer.
pub(super) async fn with_tracks(server: &Server, entry: &mut Entry) {
    if entry.tracks.is_some() && entry.file.is_some() {
        return;
    }
    match server.metadata(&entry.item.id).await {
        Ok(container) => {
            let item = container.items.first();
            if entry.file.is_none() {
                if let Some(item) = item {
                    entry.file = item.best_part().and_then(|part| part.path.clone());
                    entry.part_id = item.best_part().and_then(|part| part.id.clone());
                    entry.media_index = item.best_media_index().unwrap_or(0);
                    if entry.duration_ms == 0 {
                        entry.duration_ms = item.duration_ms.unwrap_or(0);
                    }
                }
            }
            entry.tracks = item
                .and_then(Item::best_part)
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

    /// The show and not the season: a season names only itself, and the queue is meant to
    /// run on into the next one. The album and not the artist, for the same reason in
    /// reverse - an album is where a listen ends.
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

    /// Naming the item itself and letting the server work out the rest was tried, and is
    /// answered literally: a track asked for that way comes back as a queue holding that
    /// one track. So the list has to be named, and an item whose listing carried no parent
    /// is played on its own rather than queued around a guess at what it belongs to.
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

    /// A rung names a video bitrate and a resolution. An album has neither, and asking
    /// the server to fit a flac under a picture-quality ceiling would re-encode a library
    /// nobody asked to have re-encoded.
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

    /// The question asked about a file and the url then fetched have to describe the same
    /// thing, or the server approves one stream and is sent for another.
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

    /// Whatever the server did not send as it stands arrives in segments, a repackaged
    /// file as much as a converted one, and only those are read from ahead of the start.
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

    /// A film has nothing to step on to, so on its own it queues nothing. Picked out of
    /// a playlist it does have something after it, and that has to be the playlist rather
    /// than the film's own surroundings.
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
