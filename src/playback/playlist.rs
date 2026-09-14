//! What comes next: the queue mpv is given and how it is kept topped up.

use std::collections::HashMap;

use crate::mpv::Ipc;
use crate::plex::models::Metadata;

use super::{gone, Entry, Siblings};
use crate::plex::Server;

/// The files handed to mpv, and which one is playing. Kept in step with mpv's own
/// playlist so a position from `playlist-pos` names an item we can report progress for.
pub(super) struct Playlist {
    entries: Vec<Entry>,
    pos: usize,
    siblings: Option<Siblings>,
    /// The next season is fetched at most once, when the finale is reached.
    extended: bool,
}

impl Playlist {
    pub(super) fn new(entry: Entry, siblings: Option<Siblings>) -> Self {
        Self {
            entries: vec![entry],
            pos: 0,
            siblings,
            extended: false,
        }
    }

    pub(super) fn current(&self) -> &Entry {
        &self.entries[self.pos]
    }

    /// Move to `pos`, returning the entry left behind when that is a real change.
    /// mpv reports -1 once nothing is playing, which is an exit rather than a switch.
    pub(super) fn move_to(&mut self, pos: i64) -> Option<Entry> {
        let pos = usize::try_from(pos)
            .ok()
            .filter(|&p| p < self.entries.len())?;
        if pos == self.pos {
            return None;
        }
        let previous = self.entries[self.pos].clone();
        self.pos = pos;
        Some(previous)
    }

    /// Load the rest of the season around the chosen episode. Anything that cannot be
    /// played is skipped, and a failure here costs the playlist, not the playback.
    pub(super) async fn fill(&mut self, server: &Server, ipc: &mut Ipc) {
        let Some(container) = self.siblings.clone() else {
            return;
        };
        let siblings = match server.children(&container.rating_key).await {
            Ok(siblings) => siblings,
            Err(e) => {
                tracing::warn!("could not load the season for the playlist: {e:#}");
                return;
            }
        };

        let detailed = detailed(server, &siblings.metadata).await;
        let season = detailed.as_deref().unwrap_or(&siblings.metadata);

        let playing = self.entries[0].item.rating_key.clone();
        let Some((before, after)) = arrange(server, season, &playing) else {
            return;
        };

        for (index, entry) in before.iter().enumerate() {
            if !self.send(ipc, entry, Some(index)).await {
                return;
            }
        }
        for entry in &after {
            if !self.send(ipc, entry, None).await {
                return;
            }
        }

        self.pos = before.len();
        let playing = std::mem::take(&mut self.entries);
        self.entries = before.into_iter().chain(playing).chain(after).collect();
    }

    /// Once the finale is reached, pull in the first episode of the next season so `>`
    /// carries on instead of stopping.
    pub(super) async fn extend(&mut self, server: &Server, ipc: &mut Ipc) {
        if self.extended || self.pos + 1 < self.entries.len() {
            return;
        }
        self.extended = true;

        let Some(container) = self.siblings.clone() else {
            return;
        };
        let (Some(show), Some(index)) = (container.show, container.index) else {
            return;
        };
        let Some(entry) = next_season_opener(server, &show, index).await else {
            return;
        };

        if !self.send(ipc, &entry, None).await {
            return;
        }
        self.entries.push(entry);
    }

    /// `false` once the player has stopped listening, which means there is no point
    /// offering it the rest of the season.
    pub(super) async fn send(&self, ipc: &mut Ipc, entry: &Entry, index: Option<usize>) -> bool {
        let Err(e) = ipc
            .load(
                &entry.url,
                &entry.title,
                entry.start_secs(),
                entry.tracks.as_ref(),
                index,
            )
            .await
        else {
            return true;
        };

        // Quitting mpv part way through a season is an ordinary thing to do, and is not
        // worth a warning per episode that consequently never got queued.
        if gone(&e) {
            tracing::debug!("mpv closed before the playlist was filled");
        } else {
            tracing::warn!("could not add {} to the playlist: {e:#}", entry.title);
        }
        false
    }
}

/// Split a season into the episodes before and after the one already playing.
/// `None` when that episode is not in this season, in which case the single entry that
/// is definitely playing beats a playlist built around the wrong show.
fn arrange(
    server: &Server,
    siblings: &[Metadata],
    playing: &str,
) -> Option<(Vec<Entry>, Vec<Entry>)> {
    let mut before = Vec::new();
    let mut after = Vec::new();
    let mut found = false;

    for item in siblings {
        if item.rating_key.as_deref() == Some(playing) {
            found = true;
            continue;
        }
        let Ok(entry) = Entry::from_metadata(server, item) else {
            continue;
        };
        if found {
            after.push(entry);
        } else {
            before.push(entry);
        }
    }

    found.then_some((before, after))
}

/// Listings carry no `Stream` elements, so the tracks Plex remembers only arrive with a
/// full metadata fetch. `None` leaves the caller with the listing it already had.
async fn detailed(server: &Server, items: &[Metadata]) -> Option<Vec<Metadata>> {
    let keys: Vec<&str> = items
        .iter()
        .filter_map(|i| i.rating_key.as_deref())
        .collect();
    if keys.len() != items.len() {
        return None;
    }
    let container = match server.metadata_many(&keys).await {
        Ok(container) => container,
        Err(e) => {
            tracing::warn!("could not load the stream details for the playlist: {e:#}");
            return None;
        }
    };

    let mut by_key: HashMap<String, Metadata> = container
        .metadata
        .into_iter()
        .filter_map(|item| Some((item.rating_key.clone()?, item)))
        .collect();
    keys.iter().map(|key| by_key.remove(*key)).collect()
}

async fn next_season_opener(server: &Server, show: &str, index: i64) -> Option<Entry> {
    let seasons = match server.children(show).await {
        Ok(seasons) => seasons,
        Err(e) => {
            tracing::warn!("could not look up the next season: {e:#}");
            return None;
        }
    };
    let next = seasons
        .metadata
        .iter()
        .find(|season| season.index == Some(index + 1))?;
    let episodes = server.children(next.rating_key.as_deref()?).await.ok()?;
    Entry::from_metadata(server, episodes.metadata.first()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::playback::{fixtures::*, Kind};

    use crate::plex::Http;

    #[test]
    fn an_album_is_split_around_the_track_already_playing_just_as_a_season_is() {
        let album: Vec<_> = (1..=4).map(|i| track(&(200 + i).to_string(), i)).collect();

        let (before, after) = arrange(&test_server(), &album, "202").expect("on this album");

        assert_eq!(keys(&before), ["201"]);
        assert_eq!(keys(&after), ["203", "204"]);
    }

    #[test]
    fn a_queued_track_carries_music_with_it_so_mpv_is_launched_for_music() {
        let entry = Entry::from_metadata(&test_server(), &track("201", 1)).expect("playable");
        assert_eq!(entry.kind, Kind::Music);
    }

    #[test]
    fn a_season_is_split_around_the_episode_already_playing() {
        let season: Vec<_> = (1..=4)
            .map(|i| episode(&(100 + i).to_string(), i))
            .collect();

        let (before, after) = arrange(&test_server(), &season, "103").expect("in this season");

        assert_eq!(keys(&before), ["101", "102"]);
        assert_eq!(keys(&after), ["104"]);
    }

    #[test]
    fn an_episode_from_another_season_does_not_get_a_playlist() {
        let season = vec![episode("101", 1), episode("102", 2)];

        assert_eq!(
            arrange(&test_server(), &season, "999"),
            None,
            "better to play the one file we know about than to build the wrong playlist"
        );
    }

    #[test]
    fn episodes_with_no_file_are_left_out_of_the_playlist() {
        let mut missing = episode("101", 1);
        missing.media.clear();
        let season = vec![missing, episode("102", 2), episode("103", 3)];

        let (before, after) = arrange(&test_server(), &season, "102").expect("in this season");

        assert!(before.is_empty(), "the unplayable episode is skipped");
        assert_eq!(keys(&after), ["103"]);
    }

    #[test]
    fn only_a_real_move_closes_off_the_previous_episode() {
        let mut playlist = Playlist::new(entry("101"), None);
        playlist.entries.push(entry("102"));

        assert_eq!(
            playlist.move_to(0),
            None,
            "mpv repeats the current position when the property is first observed"
        );

        let previous = playlist.move_to(1).expect("a real change");
        assert_eq!(previous.item.rating_key, "101");
        assert_eq!(playlist.current().item.rating_key, "102");
    }

    #[test]
    fn the_end_of_the_playlist_is_an_exit_rather_than_an_episode_change() {
        let mut playlist = Playlist::new(entry("101"), None);

        // mpv reports -1 once nothing is playing, and never an index past the end.
        assert_eq!(playlist.move_to(-1), None);
        assert_eq!(playlist.move_to(7), None);
        assert_eq!(playlist.current().item.rating_key, "101");
    }

    #[tokio::test]
    async fn the_finale_rolls_into_the_first_episode_of_the_next_season() {
        let plex = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/metadata/10135/children"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": { "Metadata": [
                    { "ratingKey": "300", "type": "season", "index": 1 },
                    { "ratingKey": "301", "type": "season", "index": 2 },
                ]}
            })))
            .mount(&plex)
            .await;
        Mock::given(method("GET"))
            .and(path("/library/metadata/301/children"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": { "Metadata": [{
                    "ratingKey": "401",
                    "type": "episode",
                    "title": "Episode 1",
                    "index": 1,
                    "Media": [{ "Part": [{ "key": "/library/parts/401/file.mkv" }] }],
                }]}
            })))
            .mount(&plex)
            .await;

        let server = Server::new(
            Http::new("plexmpv-test").expect("client"),
            plex.uri(),
            "token".into(),
        );

        let opener = next_season_opener(&server, "10135", 1)
            .await
            .expect("season two exists");
        assert_eq!(opener.item.rating_key, "401");

        assert!(
            next_season_opener(&server, "10135", 2).await.is_none(),
            "the last season has nothing to roll into"
        );
    }
}
