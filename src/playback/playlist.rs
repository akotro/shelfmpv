//! What comes next: the play queue the server built, mirrored into mpv's own.

use crate::event::Playback;
use std::sync::Arc;

use crate::media::progress::Placed;
use crate::media::{Built, Change, Follow, Item, Pick};
use crate::mpv::Ipc;
use crate::plex::timeline::Slot;
use crate::quality::Quality;

use super::entry::with_markers;
use super::{gone, Entry, Tracks};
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
    /// How many slots have been named here rather than by the server, so each new one
    /// has a name no other slot has.
    named: usize,
}

impl Playlist {
    pub(super) fn new(entry: Entry, follow: Option<Follow>, quality: Quality) -> Self {
        Self {
            entries: vec![entry],
            pos: 0,
            follow,
            built: None,
            quality,
            named: 0,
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

    /// Go on with what is playing on other tracks, from `at_ms`, by asking the server for
    /// it afresh and swapping that in for the file mpv has. For a conversion, whose tracks
    /// are the server's to put in it: mpv has only the ones it was sent.
    ///
    /// The old conversion is ended only once the new one is in mpv's hands, so a server
    /// that will not make the new one leaves the play going as it was. `false` when
    /// nothing changed.
    pub(super) async fn retrack(
        &mut self,
        server: &Server,
        ipc: &mut Ipc,
        tracks: Tracks,
        at_ms: i64,
    ) -> bool {
        let mut entry = self.entries[self.pos].clone();
        // Plex converts whichever sound track the file has been told to remember, so the
        // choice has to be made there before the conversion is asked for.
        if let Some(part_id) = entry.part_id.clone() {
            let picked = tracks.asked();
            let change = Change {
                part_id,
                audio_stream_id: picked.audio,
                subtitle_stream_id: picked.subtitle.map(|pick| match pick {
                    // Plex's spelling of no subtitle.
                    Pick::Off => "0".into(),
                    Pick::Stream(id) => id,
                }),
            };
            if let Err(e) = server.select_streams(&change).await {
                tracing::warn!("could not remember the tracks for {}: {e:#}", entry.title);
            }
        }
        entry.tracks = Some(tracks);
        entry.start_ms = at_ms;
        let playable = match server.resolve(&entry.wanted(self.quality)).await {
            Ok(playable) => playable,
            Err(e) => {
                tracing::warn!("could not change the tracks of {}: {e:#}", entry.title);
                return false;
            }
        };
        entry.settle(playable);
        let Some(open) = entry.opened() else {
            return false;
        };
        if let Err(e) = ipc.swap(open, self.pos).await {
            tracing::warn!("could not change the tracks of {}: {e:#}", entry.title);
            return false;
        }
        entry.log_how();

        let old = std::mem::replace(&mut self.entries[self.pos], entry);
        if let Some(session) = old.playable.and_then(|playable| playable.session) {
            if let Err(e) = server.abandon(&session).await {
                tracing::warn!("could not stop converting {}: {e:#}", old.title);
            }
        }
        true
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
        let Some((before, after)) = arrange(server, &queue.items, &playing, chosen) else {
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

        // Only what mpv was handed is kept, so the two playlists stay the same length and
        // a position in mpv's still names the entry it is in ours. Each one before the
        // playing entry goes in at the count handed over so far, which is its place now
        // that anything skipped is not there to count.
        let mut loaded = Vec::new();
        let mut open = true;
        for mut entry in before {
            match self.send(server, ipc, &mut entry, Some(loaded.len())).await {
                Sent::Loaded => loaded.push(entry),
                Sent::Skipped => {}
                Sent::Gone => {
                    open = false;
                    break;
                }
            }
        }
        self.pos = loaded.len();
        loaded.append(&mut self.entries);
        if open {
            for mut entry in after {
                match self.send(server, ipc, &mut entry, None).await {
                    Sent::Loaded => loaded.push(entry),
                    Sent::Skipped => {}
                    Sent::Gone => break,
                }
            }
        }
        self.entries = loaded;
        self.place();
    }

    /// Add to the playlist while it plays: straight after what is playing, in the order
    /// given, or at the end. Only what mpv was handed goes in, as with filling it.
    ///
    /// Each addition gets a slot of its own, as does anything playing that was never in a
    /// queue, so a controller is shown the whole of what is to come, including what is
    /// on now.
    pub(super) async fn add(
        &mut self,
        server: &Server,
        ipc: &mut Ipc,
        ids: Vec<String>,
        next: bool,
    ) {
        let Some(first) = ids.first().cloned() else {
            return;
        };
        let queue = match server.queue(&Follow::Given { ids, at: 0 }, &first).await {
            Ok(queue) => queue,
            Err(e) => {
                tracing::warn!("could not add to the playlist: {e:#}");
                return;
            }
        };
        for index in 0..self.entries.len() {
            if self.entries[index].queue_item_id.is_none() {
                self.entries[index].queue_item_id = Some(self.name());
            }
        }

        let mut at = self.pos + 1;
        for item in &queue.items {
            let Ok(mut entry) = Entry::from_metadata(server, item) else {
                continue;
            };
            let index = next.then_some(at);
            match self.send(server, ipc, &mut entry, index).await {
                Sent::Loaded => {}
                Sent::Skipped => continue,
                Sent::Gone => break,
            }
            // The server's names for these are for the list it was handed, which is not
            // this one, so they would clash with the names already here.
            entry.queue_item_id = Some(self.name());
            match index {
                Some(index) => self.entries.insert(index, entry),
                None => self.entries.push(entry),
            }
            at += 1;
        }
        self.place();
    }

    /// A slot name nothing in the playlist has. The server only ever hands it back.
    fn name(&mut self) -> String {
        self.named += 1;
        format!("added{}", self.named)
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

    /// Hand mpv an entry, at `index` or at the end.
    async fn send(
        &self,
        server: &Server,
        ipc: &mut Ipc,
        entry: &mut Entry,
        index: Option<usize>,
    ) -> Sent {
        match server.follower(&entry.wanted(self.quality)).await {
            Ok(playable) => entry.settle(playable),
            Err(e) => {
                tracing::warn!("could not work out how to play {}: {e:#}", entry.title);
                // The rest of the season may still be fine, and one episode that cannot
                // be settled is not a reason to stop offering the ones after it.
                return Sent::Skipped;
            }
        }
        let Some(open) = entry.opened() else {
            return Sent::Skipped;
        };

        let Err(e) = ipc.load(open, index).await else {
            return Sent::Loaded;
        };

        // Quitting mpv part way through a season is an ordinary thing to do, and is not
        // worth a warning per episode that consequently never got queued.
        if gone(&e) {
            tracing::debug!("mpv closed before the playlist was filled");
        } else {
            tracing::warn!("could not add {} to the playlist: {e:#}", entry.title);
        }
        Sent::Gone
    }
}

/// What became of an entry offered to mpv.
enum Sent {
    Loaded,
    /// Not handed over, and the rest may still be.
    Skipped,
    /// The player has stopped listening, so there is no point offering it the rest.
    Gone,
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

    /// An episode the server cannot say how to play never reaches mpv, so it is not in
    /// the playlist either: kept, it would put every position after it one out, and the
    /// ones before the playing episode would go in behind it.
    #[tokio::test]
    async fn an_episode_that_could_not_be_handed_to_mpv_is_not_kept() {
        use wiremock::matchers::path_regex;

        let jellyfin = MockServer::start().await;
        let items = ["a", "b", "c", "d", "e"].map(|id| json!({ "Id": id, "Type": "Episode" }));
        Mock::given(method("GET"))
            .and(path("/Items"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "Items": items })))
            .mount(&jellyfin)
            .await;
        Mock::given(method("POST"))
            .and(path_regex("^/Items/[ae]/PlaybackInfo$"))
            .respond_with(ResponseTemplate::new(500))
            .with_priority(1)
            .mount(&jellyfin)
            .await;
        Mock::given(method("POST"))
            .and(path_regex("^/Items/[^/]+/PlaybackInfo$"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "PlaySessionId": "ps",
                "MediaSources": [{ "Id": "src", "SupportsDirectPlay": true }],
            })))
            .mount(&jellyfin)
            .await;
        let server = jellyfin_at(&jellyfin);

        let (ours, theirs) = tokio::net::UnixStream::pair().expect("a socket pair");
        let mut ipc = Ipc::new(ours);
        let mut playlist = Playlist::new(
            Entry::from_metadata(&server, &episode("c", 3)).expect("playable"),
            Some(Follow::Given {
                ids: ["a", "b", "c", "d", "e"].map(String::from).to_vec(),
                at: 2,
            }),
            Quality::Capped(crate::quality::LADDER[0]),
        );
        playlist.fill(&server, &mut ipc).await;
        drop(ipc);

        assert_eq!(keys(&playlist.entries), ["b", "c", "d"]);
        assert_eq!(playlist.current().item.id, "c");
        let loaded = loaded(theirs).await;
        assert_eq!(loaded.len(), 2, "{loaded:?}");
        assert!(loaded[0].0.contains("/Videos/b/"), "{loaded:?}");
        assert_eq!(loaded[0].1, 0, "b is first, where a would have been");
        assert!(loaded[1].0.contains("/Videos/d/"), "{loaded:?}");
    }

    fn jellyfin_at(stub: &MockServer) -> Server {
        crate::jellyfin::Server::new(
            crate::jellyfin::Http::new("plexmpv-test").expect("client"),
            stub.uri(),
            "s".into(),
            "u".into(),
            "token".into(),
        )
        .into()
    }

    /// Every file mpv was handed, as the url and where it was to go.
    async fn loaded(mpv: tokio::net::UnixStream) -> Vec<(String, serde_json::Value)> {
        let mut sent = String::new();
        tokio::io::AsyncReadExt::read_to_string(&mut tokio::io::BufReader::new(mpv), &mut sent)
            .await
            .expect("readable");
        sent.lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["command"].clone())
            .map(|command| (command[1].as_str().unwrap().to_string(), command[3].clone()))
            .collect()
    }

    async fn episodes(stub: &MockServer, ids: &[&str]) {
        let items: Vec<_> = ids
            .iter()
            .map(|id| json!({ "Id": id, "Type": "Episode" }))
            .collect();
        Mock::given(method("GET"))
            .and(path("/Items"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "Items": items })))
            .mount(stub)
            .await;
    }

    fn slots(playlist: &Playlist) -> Vec<&str> {
        playlist
            .entries
            .iter()
            .filter_map(|entry| entry.queue_item_id.as_deref())
            .collect()
    }

    /// Played next goes straight after what is playing, in the order given; played last
    /// goes at the end. mpv's playlist is changed in step with ours.
    #[tokio::test]
    async fn what_a_controller_adds_goes_next_or_last_in_both_playlists() {
        let jellyfin = MockServer::start().await;
        episodes(&jellyfin, &["p", "q"]).await;
        let server = jellyfin_at(&jellyfin);
        let slotted = |id: &str, n: usize| Entry {
            queue_item_id: Some(format!("playlistItem{n}")),
            ..Entry::from_metadata(&server, &episode(id, n as i64)).expect("playable")
        };
        let mut playlist = Playlist::new(slotted("x", 0), None, Quality::Original);
        playlist.push_for_test(slotted("y", 1));

        let (ours, theirs) = tokio::net::UnixStream::pair().expect("a socket pair");
        let mut ipc = Ipc::new(ours);
        playlist
            .add(&server, &mut ipc, vec!["p".into(), "q".into()], true)
            .await;
        playlist
            .add(&server, &mut ipc, vec!["p".into(), "q".into()], false)
            .await;
        drop(ipc);

        assert_eq!(keys(&playlist.entries), ["x", "p", "q", "y", "p", "q"]);
        assert_eq!(playlist.current().item.id, "x");
        let places: Vec<_> = loaded(theirs)
            .await
            .into_iter()
            .map(|(_, place)| place)
            .collect();
        assert_eq!(places, [json!(1), json!(2), json!(-1), json!(-1)]);
        // Each a slot of its own, however many times the item is in the list.
        assert_eq!(
            slots(&playlist),
            [
                "playlistItem0",
                "added1",
                "added2",
                "playlistItem1",
                "added3",
                "added4"
            ]
        );
        assert_eq!(playlist.current().item.queue.len(), 6, "the queue is told");
    }

    /// Every command mpv was sent, in order.
    async fn commands(mpv: tokio::net::UnixStream) -> Vec<serde_json::Value> {
        let mut sent = String::new();
        tokio::io::AsyncReadExt::read_to_string(&mut tokio::io::BufReader::new(mpv), &mut sent)
            .await
            .expect("readable");
        sent.lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["command"].clone())
            .collect()
    }

    /// The second of two entries, playing as a Jellyfin conversion under `ps1` on the
    /// first of its two sound tracks.
    fn converting(server: &Server) -> Playlist {
        let converted = |id: &str, n: i64| {
            let mut entry = Entry::from_metadata(server, &episode(id, n)).expect("playable");
            entry.part_id = Some("src".into());
            entry.tracks = Some(Tracks {
                ids: crate::playback::StreamIds {
                    audio: vec!["1".into(), "2".into()],
                    subtitle: vec!["3".into()],
                    ..Default::default()
                },
                ..tracks(Some(1), crate::playback::Subtitle::Off)
            });
            entry.settle(conversion("ps1"));
            entry
        };
        let mut playlist = Playlist::new(converted("w", 1), None, Quality::Original);
        playlist.push_for_test(converted("x", 2));
        playlist.move_to(1);
        playlist
    }

    /// Other tracks in a conversion are another conversion: asked for from where the
    /// viewer is, put in place of the file mpv has, and the old one ended - after, so
    /// that the play does not stop while the new one is set up.
    #[tokio::test]
    async fn other_tracks_in_a_conversion_are_a_new_conversion_in_its_place() {
        use wiremock::matchers::{body_partial_json, query_param};

        let jellyfin = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/Items/x/PlaybackInfo"))
            .and(body_partial_json(json!({
                "MediaSourceId": "src",
                "AudioStreamIndex": 2,
                "SubtitleStreamIndex": 3,
                "StartTimeTicks": 900_000_000,
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "PlaySessionId": "ps2",
                "MediaSources": [{
                    "Id": "src",
                    "SupportsDirectPlay": false,
                    "SupportsDirectStream": false,
                    "TranscodingUrl": "/videos/x/master.m3u8?PlaySessionId=ps2",
                    "MediaStreams": [{
                        "Type": "Subtitle",
                        "Index": 3,
                        "DeliveryMethod": "External",
                        "DeliveryUrl": "/Videos/x/src/Subtitles/3/0/Stream.subrip",
                    }],
                }],
            })))
            .expect(1)
            .mount(&jellyfin)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/Videos/ActiveEncodings"))
            .and(query_param("deviceId", "plexmpv-test"))
            .and(query_param("playSessionId", "ps1"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&jellyfin)
            .await;
        let server = jellyfin_at(&jellyfin);
        let mut playlist = converting(&server);
        let wanted = playlist.current().tracks.as_ref().unwrap();
        let wanted = wanted.picking(Some("2"), Some(&Pick::Stream("3".into())));

        let (ours, theirs) = tokio::net::UnixStream::pair().expect("a socket pair");
        let mut ipc = Ipc::new(ours);
        let changed = playlist.retrack(&server, &mut ipc, wanted, 90_000).await;
        drop(ipc);

        assert!(changed);
        let sent = commands(theirs).await;
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert_eq!(sent[0][0], "loadfile");
        assert!(
            sent[0][1].as_str().unwrap().contains("PlaySessionId=ps2"),
            "{sent:?}"
        );
        assert_eq!(sent[0][3], 2, "straight after the one playing");
        assert_eq!(sent[0][4]["aid"], "auto", "{sent:?}");
        let subtitle = format!(
            "{}/Videos/x/src/Subtitles/3/0/Stream.subrip",
            jellyfin.uri()
        );
        assert_eq!(
            sent[0][4]["sub-files-append"], subtitle,
            "lifted out of the file"
        );
        assert_eq!(sent[0][4]["sid"], "auto", "and shown");
        assert_eq!(sent[1], json!(["playlist-remove", 1]));

        let current = playlist.current();
        assert_eq!(current.item.id, "x");
        assert_eq!(current.tracks.as_ref().unwrap().audio, Some(2));
        assert_eq!(current.start_ms, 90_000);
        assert_eq!(
            current.item.settled.play_session.as_deref(),
            Some("ps2"),
            "reported on"
        );
        assert_eq!(keys(&playlist.entries), ["w", "x"]);
    }

    /// Plex converts whichever sound track the file remembers, so the choice is made on
    /// the file before the new conversion is asked for, and the old one is stopped by the
    /// name it was started under.
    #[tokio::test]
    async fn plex_is_told_the_tracks_before_it_is_asked_to_convert_again() {
        use wiremock::matchers::query_param;

        let plex = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path("/library/parts/77"))
            .and(query_param("audioStreamID", "102"))
            .and(query_param("subtitleStreamID", "0"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&plex)
            .await;
        Mock::given(method("GET"))
            .and(path("/video/:/transcode/universal/stop"))
            .and(query_param("session", "abc"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&plex)
            .await;
        let server = against(&plex);
        let mut entry = playing(Some(tracks(Some(1), crate::playback::Subtitle::Off)));
        entry.settle(conversion("abc"));
        let mut playlist = Playlist::new(entry, None, Quality::Capped(crate::quality::LADDER[3]));
        let wanted = playlist.current().tracks.as_ref().unwrap();
        let wanted = wanted.picking(Some("102"), None);

        let (ours, theirs) = tokio::net::UnixStream::pair().expect("a socket pair");
        let mut ipc = Ipc::new(ours);
        assert!(playlist.retrack(&server, &mut ipc, wanted, 5_000).await);
        drop(ipc);

        let sent = commands(theirs).await;
        let url = sent[0][1].as_str().unwrap();
        assert!(url.contains("/transcode/universal/start.m3u8"), "{url}");
        assert!(
            !url.contains("session=abc"),
            "a conversion of its own: {url}"
        );
        assert_eq!(sent[1], json!(["playlist-remove", 0]));
    }

    /// A server that will not make the new conversion leaves the old one playing, on
    /// the tracks it was on.
    #[tokio::test]
    async fn a_conversion_the_server_will_not_make_leaves_the_old_one_going() {
        let jellyfin = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/Items/x/PlaybackInfo"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&jellyfin)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/Videos/ActiveEncodings"))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
            .mount(&jellyfin)
            .await;
        let server = jellyfin_at(&jellyfin);
        let mut playlist = converting(&server);
        let wanted = playlist
            .current()
            .tracks
            .as_ref()
            .unwrap()
            .picking(Some("2"), None);

        let (ours, theirs) = tokio::net::UnixStream::pair().expect("a socket pair");
        let mut ipc = Ipc::new(ours);
        let changed = playlist.retrack(&server, &mut ipc, wanted, 90_000).await;
        drop(ipc);

        assert!(!changed);
        assert_eq!(commands(theirs).await, Vec::<serde_json::Value>::new());
        let current = playlist.current();
        assert_eq!(current.tracks.as_ref().unwrap().audio, Some(1));
        assert_eq!(current.item.settled.play_session.as_deref(), Some("ps1"));
    }

    /// Something that was never in a queue is given a place in the one it now heads, or
    /// a controller would list what comes after it but not what is on.
    #[tokio::test]
    async fn adding_to_a_lone_item_puts_it_in_the_queue_too() {
        let jellyfin = MockServer::start().await;
        episodes(&jellyfin, &["p"]).await;
        let server = jellyfin_at(&jellyfin);
        let lone = Entry::from_metadata(&server, &episode("x", 1)).expect("playable");
        let mut playlist = Playlist::new(lone, None, Quality::Original);

        let (ours, _theirs) = tokio::net::UnixStream::pair().expect("a socket pair");
        let mut ipc = Ipc::new(ours);
        playlist
            .add(&server, &mut ipc, vec!["p".into()], false)
            .await;

        assert_eq!(slots(&playlist), ["added1", "added2"]);
        assert_eq!(playlist.current().item.slot.as_deref(), Some("added1"));
    }
}
