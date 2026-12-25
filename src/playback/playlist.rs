use crate::event::Playback;
use std::sync::Arc;

use crate::media::progress::Placed;
use crate::media::{Built, Change, Follow, Item, Pick};
use crate::mpv::{Ipc, Rejected};
use crate::plex::timeline::Slot;
use crate::quality::Quality;

use super::{gone, Entry, Segment, Tracks};
use crate::server::Server;
use tokio::sync::mpsc;

pub(super) struct Playlist {
    entries: Vec<Entry>,
    pos: usize,
    built: Option<Built>,
    quality: Quality,
    named: usize,
    before: usize,
}

impl Playlist {
    pub(super) fn new(entry: Entry, quality: Quality) -> Self {
        Self {
            entries: vec![entry],
            pos: 0,
            built: None,
            quality,
            named: 0,
            before: 0,
        }
    }

    pub(super) fn started(&self) -> Playback {
        self.entries[self.pos].started(self.queued())
    }

    pub(super) fn queued(&self) -> Option<Slot> {
        let built = self.built?;
        Some(Slot {
            queue_id: built.id,
            version: built.version,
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

    pub(super) fn entries(&self) -> &[Entry] {
        &self.entries
    }

    #[cfg(test)]
    pub(super) fn push_for_test(&mut self, entry: Entry) {
        self.entries.push(entry);
    }

    /// By mpv's id and not its position, which every file put in ahead shifts.
    pub(super) fn move_to(&mut self, id: i64) -> Option<Entry> {
        let pos = self.entries.iter().position(|e| e.mpv_id == Some(id))?;
        if pos == self.pos {
            return None;
        }
        let previous = self.entries[self.pos].clone();
        self.pos = pos;
        Some(previous)
    }

    /// The old conversion is ended only once the new one is in mpv's hands, so a server
    /// that will not make the new one leaves the play going as it was.
    pub(super) async fn retrack(
        &mut self,
        server: &Server,
        ipc: &mut Ipc,
        tracks: Tracks,
        at_ms: i64,
    ) -> bool {
        let mut entry = self.entries[self.pos].clone();
        // Plex converts whichever sound track the file remembers, so the choice is made
        // here, before the conversion is asked for.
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
        entry.mpv_id = match ipc.swap(open, self.pos).await {
            Ok(id) => Some(id),
            Err(e) => {
                tracing::warn!("could not change the tracks of {}: {e:#}", entry.title);
                return false;
            }
        };
        entry.log_how();

        let old = std::mem::replace(&mut self.entries[self.pos], entry);
        if let Some(session) = old.playable.and_then(|playable| playable.session) {
            if let Err(e) = server.abandon(&session).await {
                tracing::warn!("could not stop converting {}: {e:#}", old.title);
            }
        }
        true
    }

    /// Take what `follow_up` worked out, one step at a time, until mpv is gone. Only what mpv
    /// was handed is kept, so that both playlists are in the same order.
    pub(super) async fn take(&mut self, ipc: &mut Ipc, step: Step) -> bool {
        let (mut entry, index) = match step {
            Step::Named { built, slot } => {
                self.built = built;
                self.entries[self.pos].queue_item_id = slot;
                return true;
            }
            Step::Before(entry) => (entry, Some(self.before)),
            Step::After(entry) => (entry, None),
        };
        match load(ipc, &mut entry, index).await {
            Sent::Loaded => {}
            Sent::Skipped => return true,
            Sent::Gone => return false,
        }
        match index {
            Some(index) => {
                self.entries.insert(index, *entry);
                self.before += 1;
                if index <= self.pos {
                    self.pos += 1;
                }
            }
            None => self.entries.push(*entry),
        }
        true
    }

    /// The markers of one entry, looked up while it was already playing. Says whether they
    /// are news about the entry playing now.
    pub(super) fn learn(&mut self, id: &str, segments: &[Segment]) -> bool {
        let current = self.current();
        let news = current.item.id == id && current.segments.is_empty() && !segments.is_empty();
        for entry in &mut self.entries {
            if entry.item.id == id && entry.segments.is_empty() {
                entry.segments = segments.to_vec();
            }
        }
        news
    }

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
            if !resolve(server, self.quality, &mut entry).await {
                continue;
            }
            match load(ipc, &mut entry, index).await {
                Sent::Loaded => {}
                Sent::Skipped => continue,
                Sent::Gone => break,
            }
            // The server's names are for the list it was handed, not this one, so they
            // would clash with the names already here.
            entry.queue_item_id = Some(self.name());
            match index {
                Some(index) => self.entries.insert(index, entry),
                None => self.entries.push(entry),
            }
            at += 1;
        }
        self.place();
    }

    fn name(&mut self) -> String {
        self.named += 1;
        format!("added{}", self.named)
    }

    pub(super) fn place(&mut self) {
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
}

pub(super) enum Step {
    Named {
        built: Option<Built>,
        slot: Option<String>,
    },
    Before(Box<Entry>),
    After(Box<Entry>),
}

/// What goes around the item playing. Every entry can cost a round trip to the server, so
/// this runs beside the event loop, which hands each one to mpv as it comes.
pub(super) async fn follow_up(
    server: Server,
    follow: Follow,
    playing: String,
    quality: Quality,
    steps: mpsc::Sender<Step>,
) {
    let queue = match server.queue(&follow, &playing).await {
        Ok(queue) => queue,
        Err(e) => {
            tracing::warn!("could not build a play queue: {e:#}");
            return;
        }
    };
    let chosen = queue.chosen.as_deref();
    let Some((before, after)) = arrange(&server, &queue.items, &playing, chosen) else {
        return;
    };
    let slot = chosen.map(str::to_string).or_else(|| {
        queue
            .items
            .iter()
            .find(|item| item.id.as_deref() == Some(playing.as_str()))
            .and_then(|item| item.queue_id.clone())
    });
    let built = queue.named;
    if steps.send(Step::Named { built, slot }).await.is_err() {
        return;
    }

    let before = before.into_iter().map(|entry| (entry, true));
    let after = after.into_iter().map(|entry| (entry, false));
    for (mut entry, ahead) in before.chain(after) {
        if !resolve(&server, quality, &mut entry).await {
            continue;
        }
        let entry = Box::new(entry);
        let step = if ahead {
            Step::Before(entry)
        } else {
            Step::After(entry)
        };
        if steps.send(step).await.is_err() {
            return;
        }
    }
}

async fn resolve(server: &Server, quality: Quality, entry: &mut Entry) -> bool {
    match server.follower(&entry.wanted(quality)).await {
        Ok(playable) => {
            entry.settle(playable);
            true
        }
        Err(e) => {
            tracing::warn!("could not work out how to play {}: {e:#}", entry.title);
            false
        }
    }
}

async fn load(ipc: &mut Ipc, entry: &mut Entry, index: Option<usize>) -> Sent {
    let Some(open) = entry.opened() else {
        return Sent::Skipped;
    };
    let e = match ipc.load(open, index).await {
        Ok(id) => {
            entry.mpv_id = Some(id);
            return Sent::Loaded;
        }
        Err(e) => e,
    };
    if gone(&e) {
        tracing::debug!("mpv closed before the playlist was filled");
        return Sent::Gone;
    }
    tracing::warn!("could not add {} to the playlist: {e:#}", entry.title);
    if e.is::<Rejected>() {
        Sent::Skipped
    } else {
        Sent::Gone
    }
}

enum Sent {
    Loaded,
    Skipped,
    Gone,
}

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
    use tokio::task::JoinHandle;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::playback::{fixtures::*, Kind};

    use crate::plex::timeline::Slot;
    use crate::plex::Http;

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
        assert!(arrange(&test_server(), &list, "c", Some("playlistItem1")).is_none());
    }

    #[test]
    fn every_entry_is_told_the_queue_it_is_in() {
        let slotted = |id: &str, slot: Option<&str>| Entry {
            queue_item_id: slot.map(str::to_string),
            ..entry(id)
        };
        let mut playlist = Playlist::new(
            slotted("a", Some("playlistItem0")),
            crate::quality::Quality::Original,
        );
        playlist.push_for_test(slotted("b", Some("playlistItem1")));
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

        assert!(
            arrange(&test_server(), &season, "999", None).is_none(),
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
        let named = |id: &str, mpv_id| Entry {
            mpv_id: Some(mpv_id),
            ..entry(id)
        };
        let mut playlist = Playlist::new(named("101", 1), Quality::Original);
        playlist.entries.push(named("102", 2));

        assert!(
            playlist.move_to(1).is_none(),
            "mpv opens the file it was started on"
        );

        let previous = playlist.move_to(2).expect("a real change");
        assert_eq!(previous.item.id, "101");
        assert_eq!(playlist.current().item.id, "102");
    }

    #[test]
    fn a_file_we_did_not_queue_is_not_an_episode_change() {
        let mut playlist = Playlist::new(entry("101"), Quality::Original);

        assert!(playlist.move_to(7).is_none());
        assert_eq!(playlist.current().item.id, "101");
    }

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
            Http::new("shelfmpv-test").expect("client"),
            plex.uri(),
            "token".into(),
            Some("test-machine".into()),
        )
        .into()
    }

    async fn filled(playlist: &mut Playlist, server: &Server, ipc: &mut Ipc, follow: Follow) {
        let playing = playlist.current().item.id.clone();
        let (tx, mut steps) = mpsc::channel(1);
        tokio::join!(
            follow_up(server.clone(), follow, playing, playlist.quality, tx),
            async {
                while let Some(step) = steps.recv().await {
                    assert!(playlist.take(ipc, step).await);
                }
            }
        );
        playlist.place();
    }

    #[test]
    fn a_lookup_that_found_nothing_does_not_undo_one_that_did() {
        let mut playlist = Playlist::new(entry("a"), Quality::Original);
        let found = [Segment {
            stretch: crate::playback::markers::Stretch::Intro,
            start_ms: 0,
            end_ms: 1,
        }];
        assert!(playlist.learn("a", &found));
        assert!(!playlist.learn("a", &[]));
        assert!(!playlist.learn("a", &found), "and is news only once");
        assert_eq!(playlist.current().segments, found);
    }

    #[tokio::test]
    async fn one_put_in_ahead_goes_before_the_first_even_after_moving_back() {
        let (mut ipc, mpv) = answering(|_| "success");
        let settled = |id: &str| {
            let mut entry = entry(id);
            entry.settle(conversion(id));
            Box::new(entry)
        };
        let mut first = settled("c");
        first.mpv_id = Some(1);
        let mut playlist = Playlist::new(*first, Quality::Original);
        assert!(playlist.take(&mut ipc, Step::Before(settled("a"))).await);
        playlist.move_to(2).expect("back to a");
        assert!(playlist.take(&mut ipc, Step::Before(settled("b"))).await);
        assert!(playlist.take(&mut ipc, Step::After(settled("d"))).await);
        drop(ipc);

        assert_eq!(keys(&playlist.entries), ["a", "b", "c", "d"]);
        assert_eq!(playlist.current().item.id, "a");
        let places: Vec<_> = loaded(mpv).await.into_iter().map(|(_, at)| at).collect();
        assert_eq!(places, [json!(0), json!(1), json!(-1)]);
    }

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

        let (mut ipc, _mpv) = answering(|_| "success");

        let mut playlist = Playlist::new(
            Entry {
                mpv_id: Some(1),
                ..entry("102")
            },
            Quality::Original,
        );
        let follow = Follow::Siblings {
            id: "100".into(),
            queue: Queue::Video,
        };
        filled(&mut playlist, &against(&plex), &mut ipc, follow).await;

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
        assert!(playlist.move_to(1).is_none(), "and has not been moved off");
        let previous = playlist.move_to(3).expect("the third is another file");
        assert_eq!((previous.item.id.as_str(), playlist.pos), ("102", 2));
    }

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

        let (mut ipc, mpv) = answering(|_| "success");
        let mut playlist = Playlist::new(
            Entry::from_metadata(&server, &episode("c", 3)).expect("playable"),
            Quality::Capped(crate::quality::LADDER[0]),
        );
        let follow = Follow::Given {
            ids: ["a", "b", "c", "d", "e"].map(String::from).to_vec(),
            at: 2,
        };
        filled(&mut playlist, &server, &mut ipc, follow).await;
        drop(ipc);

        assert_eq!(keys(&playlist.entries), ["b", "c", "d"]);
        assert_eq!(playlist.current().item.id, "c");
        let loaded = loaded(mpv).await;
        assert_eq!(loaded.len(), 2, "{loaded:?}");
        assert!(loaded[0].0.contains("/Videos/b/"), "{loaded:?}");
        assert_eq!(loaded[0].1, 0, "b is first, where a would have been");
        assert!(loaded[1].0.contains("/Videos/d/"), "{loaded:?}");
    }

    async fn loaded(mpv: JoinHandle<Vec<serde_json::Value>>) -> Vec<(String, serde_json::Value)> {
        commands(mpv)
            .await
            .into_iter()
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

    #[tokio::test]
    async fn what_a_controller_adds_goes_next_or_last_in_both_playlists() {
        let jellyfin = MockServer::start().await;
        episodes(&jellyfin, &["p", "q"]).await;
        let server = jellyfin_at(&jellyfin);
        let slotted = |id: &str, n: usize| Entry {
            queue_item_id: Some(format!("playlistItem{n}")),
            ..Entry::from_metadata(&server, &episode(id, n as i64)).expect("playable")
        };
        let mut playlist = Playlist::new(slotted("x", 0), Quality::Original);
        playlist.push_for_test(slotted("y", 1));

        let (mut ipc, mpv) = answering(|_| "success");
        playlist
            .add(&server, &mut ipc, vec!["p".into(), "q".into()], true)
            .await;
        playlist
            .add(&server, &mut ipc, vec!["p".into(), "q".into()], false)
            .await;
        drop(ipc);

        assert_eq!(keys(&playlist.entries), ["x", "p", "q", "y", "p", "q"]);
        assert_eq!(playlist.current().item.id, "x");
        let places: Vec<_> = loaded(mpv)
            .await
            .into_iter()
            .map(|(_, place)| place)
            .collect();
        assert_eq!(places, [json!(1), json!(2), json!(-1), json!(-1)]);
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

    async fn commands(mpv: JoinHandle<Vec<serde_json::Value>>) -> Vec<serde_json::Value> {
        mpv.await.expect("mpv hung up")
    }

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
        let mut playlist = Playlist::new(converted("w", 1), Quality::Original);
        playlist.push_for_test(converted("x", 2));
        playlist.pos = 1;
        playlist
    }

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
            .and(query_param("deviceId", "shelfmpv-test"))
            .and(query_param("playSessionId", "ps1"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&jellyfin)
            .await;
        let server = jellyfin_at(&jellyfin);
        let mut playlist = converting(&server);
        let wanted = playlist.current().tracks.as_ref().unwrap();
        let wanted = wanted.picking(Some("2"), Some(&Pick::Stream("3".into())));

        let (mut ipc, mpv) = answering(|_| "success");
        let changed = playlist.retrack(&server, &mut ipc, wanted, 90_000).await;
        drop(ipc);

        assert!(changed);
        let sent = commands(mpv).await;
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
        let mut playlist = Playlist::new(entry, Quality::Capped(crate::quality::LADDER[3]));
        let wanted = playlist.current().tracks.as_ref().unwrap();
        let wanted = wanted.picking(Some("102"), None);

        let (mut ipc, mpv) = answering(|_| "success");
        assert!(playlist.retrack(&server, &mut ipc, wanted, 5_000).await);
        drop(ipc);

        let sent = commands(mpv).await;
        let url = sent[0][1].as_str().unwrap();
        assert!(url.contains("/transcode/universal/start.m3u8"), "{url}");
        assert!(
            !url.contains("session=abc"),
            "a conversion of its own: {url}"
        );
        assert_eq!(sent[1], json!(["playlist-remove", 0]));
    }

    #[tokio::test]
    async fn a_file_mpv_refuses_does_not_push_out_the_one_playing() {
        let jellyfin = MockServer::start().await;
        Mock::given(path("/Items/x/PlaybackInfo"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "PlaySessionId": "ps2",
                "MediaSources": [{ "Id": "src", "TranscodingUrl": "/videos/x/master.m3u8" }],
            })))
            .mount(&jellyfin)
            .await;
        Mock::given(path("/Videos/ActiveEncodings"))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
            .mount(&jellyfin)
            .await;
        let server = jellyfin_at(&jellyfin);
        let mut playlist = converting(&server);
        let wanted = playlist.current().tracks.as_ref().unwrap();
        let wanted = wanted.picking(Some("2"), None);

        let (mut ipc, mpv) = answering(|_| "invalid parameter");
        assert!(!playlist.retrack(&server, &mut ipc, wanted, 90_000).await);
        drop(ipc);

        let sent = commands(mpv).await;
        assert_eq!(sent.len(), 1, "nothing is removed: {sent:?}");
        let settled = &playlist.current().item.settled;
        assert_eq!(settled.play_session.as_deref(), Some("ps1"));
    }

    #[tokio::test]
    async fn an_entry_mpv_refuses_leaves_no_gap_and_the_rest_still_follow() {
        let jellyfin = MockServer::start().await;
        episodes(&jellyfin, &["p", "q"]).await;
        let server = jellyfin_at(&jellyfin);
        let lone = Entry::from_metadata(&server, &episode("x", 1)).expect("playable");
        let mut playlist = Playlist::new(lone, Quality::Original);

        let (mut ipc, _mpv) = answering(|command| {
            if command[1].as_str().unwrap().contains("/p/") {
                "invalid parameter"
            } else {
                "success"
            }
        });
        playlist
            .add(&server, &mut ipc, vec!["p".into(), "q".into()], false)
            .await;
        assert_eq!(keys(&playlist.entries), ["x", "q"]);
    }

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

        let (mut ipc, mpv) = answering(|_| "success");
        let changed = playlist.retrack(&server, &mut ipc, wanted, 90_000).await;
        drop(ipc);

        assert!(!changed);
        assert_eq!(commands(mpv).await, Vec::<serde_json::Value>::new());
        let current = playlist.current();
        assert_eq!(current.tracks.as_ref().unwrap().audio, Some(1));
        assert_eq!(current.item.settled.play_session.as_deref(), Some("ps1"));
    }

    #[tokio::test]
    async fn adding_to_a_lone_item_puts_it_in_the_queue_too() {
        let jellyfin = MockServer::start().await;
        episodes(&jellyfin, &["p"]).await;
        let server = jellyfin_at(&jellyfin);
        let lone = Entry::from_metadata(&server, &episode("x", 1)).expect("playable");
        let mut playlist = Playlist::new(lone, Quality::Original);

        let (mut ipc, _mpv) = answering(|_| "success");
        playlist
            .add(&server, &mut ipc, vec!["p".into()], false)
            .await;

        assert_eq!(slots(&playlist), ["added1", "added2"]);
        assert_eq!(playlist.current().item.slot.as_deref(), Some("added1"));
    }
}
