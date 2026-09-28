//! What comes next: the play queue the server built, mirrored into mpv's own.

use crate::event::Playback;
use std::sync::Arc;

use crate::media::progress::Placed;
use crate::media::{Built, Follow, Item};
use crate::mpv::Ipc;
use crate::plex::timeline::Slot;
use crate::quality::Quality;

use super::entry::with_markers;
use super::{gone, Entry};
use crate::server::Server;

/// The files handed to mpv, and which one is playing. Kept in step with mpv's own
/// playlist so a position from `playlist-pos` names an item we can report progress for.
pub(super) struct Playlist {
    entries: Vec<Entry>,
    pos: usize,
    /// What to ask the server to queue behind this, or `None` for something nothing
    /// follows.
    follow: Option<Follow>,
    /// Which queue the server built, once it has built one.
    built: Option<Built>,
    /// How much of each file to ask for. Everything queued behind the chosen item is
    /// fetched the same way it was, or stepping on would change quality by itself.
    quality: Quality,
}

impl Playlist {
    pub(super) fn new(entry: Entry, follow: Option<Follow>, quality: Quality) -> Self {
        Self {
            entries: vec![entry],
            pos: 0,
            follow,
            built: None,
            quality,
        }
    }

    /// How the entry now playing announces itself, including where it sits in the
    /// server's queue once that is known.
    pub(super) fn started(&self) -> Playback {
        self.entries[self.pos].started(self.queued())
    }

    /// The playing entry's place in the queue. `None` until the queue has been built,
    /// and for anything that was never played out of one.
    pub(super) fn queued(&self) -> Option<Slot> {
        let built = self.built?;
        Some(Slot {
            queue_id: built.id,
            version: built.version,
            // Plex's own timeline wants this back as the number it sent, so the one
            // server that numbers its slots is the one place they are read as numbers.
            item_id: self.entries[self.pos]
                .queue_item_id
                .as_deref()?
                .parse()
                .ok()?,
        })
    }

    pub(super) fn current(&self) -> &Entry {
        &self.entries[self.pos]
    }

    /// Learn where the skippable stretches of what is now playing are, for a server that
    /// does not say so in the listing it was queued from.
    pub(super) async fn find_markers(&mut self, server: &Server) {
        with_markers(server, &mut self.entries[self.pos]).await;
    }

    /// Everything mpv was handed, played or not. Only the tidying up needs all of them.
    pub(super) fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Add an entry without going near the server, for tests about what happens to a
    /// playlist once it has been filled.
    #[cfg(test)]
    pub(super) fn push_for_test(&mut self, entry: Entry) {
        self.entries.push(entry);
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

    /// Ask the server what follows the chosen item and hand mpv the lot. Working out
    /// where a season ends and the next one begins is the server's job rather than ours,
    /// so this is one question instead of a walk up the show. Anything that cannot be
    /// played is skipped, and a failure here costs the playlist, not the playback.
    pub(super) async fn fill(&mut self, server: &Server, ipc: &mut Ipc) {
        let Some(follow) = self.follow.clone() else {
            return;
        };
        let playing = self.entries[0].item.id.clone();

        let queue = match server.queue(&follow, &playing).await {
            Ok(queue) => queue,
            Err(e) => {
                tracing::warn!("could not build a play queue: {e:#}");
                return;
            }
        };
        let chosen = queue.chosen.as_deref();
        let Some((mut before, mut after)) = arrange(server, &queue.items, &playing, chosen) else {
            return;
        };

        // Claimed only once the queue is known to describe what is playing, so a queue
        // built around the wrong item is never reported as this one's.
        self.built = queue.named;
        self.entries[0].queue_item_id = chosen.map(str::to_string).or_else(|| {
            queue
                .items
                .iter()
                .find(|item| item.id.as_deref() == Some(playing.as_str()))
                .and_then(|item| item.queue_id.clone())
        });

        for (index, entry) in before.iter_mut().enumerate() {
            if !self.send(server, ipc, entry, Some(index)).await {
                return;
            }
        }
        for entry in &mut after {
            if !self.send(server, ipc, entry, None).await {
                return;
            }
        }

        self.pos = before.len();
        let playing = std::mem::take(&mut self.entries);
        self.entries = before.into_iter().chain(playing).chain(after).collect();
        self.place();
    }

    /// Tell every entry the queue it is in, as it now stands: only what reached mpv, so
    /// a controller is never shown something that will not play.
    fn place(&mut self) {
        let queue: Arc<[Placed]> = self
            .entries
            .iter()
            .filter_map(|entry| {
                Some(Placed {
                    id: entry.item.id.clone(),
                    slot: entry.queue_item_id.clone()?,
                })
            })
            .collect();
        for entry in &mut self.entries {
            entry.item.slot = entry.queue_item_id.clone();
            entry.item.queue = queue.clone();
        }
    }

    /// `false` once the player has stopped listening, which means there is no point
    /// offering it the rest of the season.
    pub(super) async fn send(
        &self,
        server: &Server,
        ipc: &mut Ipc,
        entry: &mut Entry,
        index: Option<usize>,
    ) -> bool {
        match server.follower(&entry.wanted(self.quality)).await {
            Ok(playable) => entry.settle(playable),
            Err(e) => {
                tracing::warn!("could not work out how to play {}: {e:#}", entry.title);
                // The rest of the season may still be fine, and one episode that cannot
                // be settled is not a reason to stop offering the ones after it.
                return true;
            }
        }
        let Some(open) = entry.opened() else {
            return true;
        };

        let Err(e) = ipc.load(open, index).await else {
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
///
/// Where the queue says which slot was chosen, that slot and no other is the one
/// playing, and any other slot holding the same item stays in the queue where it was.
fn arrange(
    server: &Server,
    siblings: &[Item],
    playing: &str,
    chosen: Option<&str>,
) -> Option<(Vec<Entry>, Vec<Entry>)> {
    let mut before = Vec::new();
    let mut after = Vec::new();
    let mut found = false;

    for item in siblings {
        let this = match chosen {
            Some(chosen) => !found && item.queue_id.as_deref() == Some(chosen),
            None => item.id.as_deref() == Some(playing),
        };
        if this && item.id.as_deref() == Some(playing) {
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

#[cfg(test)]
mod tests {
    use super::*;

    use crate::media::Queue;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::playback::{fixtures::*, Kind};

    use crate::plex::timeline::Slot;
    use crate::plex::Http;
    use std::time::Duration;

    #[test]
    fn an_album_is_split_around_the_track_already_playing_just_as_a_season_is() {
        let album: Vec<_> = (1..=4).map(|i| track(&(200 + i).to_string(), i)).collect();

        let (before, after) = arrange(&test_server(), &album, "202", None).expect("on this album");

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

        let (before, after) =
            arrange(&test_server(), &season, "103", None).expect("in this season");

        assert_eq!(keys(&before), ["101", "102"]);
        assert_eq!(keys(&after), ["104"]);
    }

    /// A list holding the chosen item twice starts at the copy that was chosen, and keeps
    /// the other where it was.
    #[test]
    fn a_list_with_repeats_is_split_at_the_slot_chosen_not_the_first_copy() {
        let slotted = |id: &str, n: usize| Item {
            queue_id: Some(format!("playlistItem{n}")),
            ..episode(id, n as i64)
        };
        let list = vec![slotted("c", 0), slotted("a", 1), slotted("c", 2)];

        let (before, after) =
            arrange(&test_server(), &list, "c", Some("playlistItem2")).expect("in the list");

        assert_eq!(keys(&before), ["c", "a"]);
        assert!(after.is_empty());
        // A slot that is some other item is a queue about something else.
        assert_eq!(
            arrange(&test_server(), &list, "c", Some("playlistItem1")),
            None
        );
    }

    /// Every entry says the same queue, and its own slot in it.
    #[test]
    fn every_entry_is_told_the_queue_it_is_in() {
        let slotted = |id: &str, slot: Option<&str>| Entry {
            queue_item_id: slot.map(str::to_string),
            ..entry(id)
        };
        let mut playlist = Playlist::new(
            slotted("a", Some("playlistItem0")),
            None,
            crate::quality::Quality::Original,
        );
        playlist.push_for_test(slotted("b", Some("playlistItem1")));
        // Never in the queue, so never shown as in it.
        playlist.push_for_test(slotted("x", None));
        playlist.place();

        let queue: Vec<(&str, &str)> = playlist.entries[1]
            .item
            .queue
            .iter()
            .map(|placed| (placed.id.as_str(), placed.slot.as_str()))
            .collect();
        assert_eq!(queue, [("a", "playlistItem0"), ("b", "playlistItem1")]);
        assert_eq!(
            playlist.entries[1].item.slot.as_deref(),
            Some("playlistItem1")
        );
        assert_eq!(
            playlist.entries[0].item.queue,
            playlist.entries[2].item.queue
        );
    }

    #[test]
    fn an_episode_from_another_season_does_not_get_a_playlist() {
        let season = vec![episode("101", 1), episode("102", 2)];

        assert_eq!(
            arrange(&test_server(), &season, "999", None),
            None,
            "better to play the one file we know about than to build the wrong playlist"
        );
    }

    #[test]
    fn episodes_with_no_file_are_left_out_of_the_playlist() {
        let mut missing = episode("101", 1);
        missing.media.clear();
        let season = vec![missing, episode("102", 2), episode("103", 3)];

        let (before, after) =
            arrange(&test_server(), &season, "102", None).expect("in this season");

        assert!(before.is_empty(), "the unplayable episode is skipped");
        assert_eq!(keys(&after), ["103"]);
    }

    #[test]
    fn only_a_real_move_closes_off_the_previous_episode() {
        let mut playlist = Playlist::new(entry("101"), None, Quality::Original);
        playlist.entries.push(entry("102"));

        assert_eq!(
            playlist.move_to(0),
            None,
            "mpv repeats the current position when the property is first observed"
        );

        let previous = playlist.move_to(1).expect("a real change");
        assert_eq!(previous.item.id, "101");
        assert_eq!(playlist.current().item.id, "102");
    }

    #[test]
    fn the_end_of_the_playlist_is_an_exit_rather_than_an_episode_change() {
        let mut playlist = Playlist::new(entry("101"), None, Quality::Original);

        // mpv reports -1 once nothing is playing, and never an index past the end.
        assert_eq!(playlist.move_to(-1), None);
        assert_eq!(playlist.move_to(7), None);
        assert_eq!(playlist.current().item.id, "101");
    }

    /// A queue arrives already carrying the parts and streams a listing leaves out, so
    /// this is the shape the rest of the playlist is built from.
    fn queued_json(key: &str, index: i64) -> serde_json::Value {
        json!({
            "ratingKey": key,
            "type": "episode",
            "title": format!("Episode {index}"),
            "index": index,
            "playQueueItemID": 22_000 + index,
            "Media": [{ "Part": [{ "key": format!("/library/parts/{key}/file.mkv") }] }],
        })
    }

    fn against(plex: &MockServer) -> Server {
        crate::plex::Server::new(
            Http::new("plexmpv-test").expect("client"),
            plex.uri(),
            "token".into(),
            Some("test-machine".into()),
        )
        .into()
    }

    /// The item the viewer picked became an entry before there was a queue to be part
    /// of, so its own slot has to be filled in afterwards. Without it the player reports
    /// a queue while claiming no position in it, and a controller has nothing to step
    /// through.
    #[tokio::test]
    async fn filling_seats_the_playing_entry_in_the_queue_it_built() {
        let plex = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/playQueues"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": {
                    "playQueueID": 1684,
                    "playQueueVersion": 3,
                    "playQueueTotalCount": 3,
                    "Metadata": [queued_json("101", 1), queued_json("102", 2), queued_json("103", 3)],
                }
            })))
            .mount(&plex)
            .await;

        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("mpv.sock");
        let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
        let mpv = tokio::spawn(async move {
            let held = listener.accept().await.expect("accept");
            // mpv only has to stay on the far end; nothing it says is read here.
            tokio::time::sleep(Duration::from_secs(60)).await;
            drop(held);
        });
        let mut ipc = Ipc::connect(&socket).await.expect("connect");

        let mut playlist = Playlist::new(
            entry("102"),
            Some(Follow::Siblings {
                id: "100".into(),
                queue: Queue::Video,
            }),
            Quality::Original,
        );
        playlist.fill(&against(&plex), &mut ipc).await;

        assert_eq!(
            playlist.queued(),
            Some(Slot {
                queue_id: 1684,
                version: 3,
                item_id: 22_002,
            })
        );
        assert_eq!(keys(&playlist.entries), ["101", "102", "103"]);
        assert_eq!(
            playlist.current().item.id,
            "102",
            "the entry that was already playing stays the one playing"
        );
        mpv.abort();
    }
}
