//! What comes next: the play queue the server built, mirrored into mpv's own.

use crate::event::Playback;
use crate::media::Item;
use crate::mpv::Ipc;
use crate::plex::timeline::Queued;
use crate::plex::Container;
use crate::quality::Quality;

use super::{gone, Entry, Follow};
use crate::plex::Server;

/// Names the queue itself, as opposed to a position in it. Both halves are needed
/// together or not at all, so they travel as one.
#[derive(Debug, Clone, Copy)]
struct Built {
    id: i64,
    version: i64,
}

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
    pub(super) fn queued(&self) -> Option<Queued> {
        let built = self.built?;
        Some(Queued {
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

        let Some(queue) = build(server, &follow, &playing).await else {
            return;
        };
        let Some((before, after)) = arrange(server, &queue.items, &playing, self.quality) else {
            return;
        };

        // Claimed only once the queue is known to describe what is playing, so a queue
        // built around the wrong item is never reported as this one's.
        self.built = queue.play_queue_id.map(|id| Built {
            id,
            // Every queue observed so far starts at one, and a queue with no version is
            // still a queue worth naming.
            version: queue.play_queue_version.unwrap_or(1),
        });
        self.entries[0].queue_item_id = queue
            .items
            .iter()
            .find(|item| item.id.as_deref() == Some(playing.as_str()))
            .and_then(|item| item.queue_id.clone());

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
    siblings: &[Item],
    playing: &str,
    quality: Quality,
) -> Option<(Vec<Entry>, Vec<Entry>)> {
    let mut before = Vec::new();
    let mut after = Vec::new();
    let mut found = false;

    for item in siblings {
        if item.id.as_deref() == Some(playing) {
            found = true;
            continue;
        }
        let Ok(entry) = Entry::from_metadata(server, item, quality) else {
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

/// The whole queue the server builds around an item. Creating one only answers with a
/// window onto it - 21 of the 24 episodes, on the show this was written against - and
/// `window` is the only thing that widens it; the container headers that page every other
/// endpoint are ignored here.
///
/// Unlike a listing, a queue arrives with its `Stream` and `Marker` elements already on
/// it, so there is nothing further to fetch for the tracks or the intro markers.
async fn build(server: &Server, follow: &Follow, rating_key: &str) -> Option<Container> {
    let asked = match follow {
        Follow::Item(kind) => server.create_queue(*kind, rating_key).await,
        // The starting item is named, so the server centres its window on it rather than
        // handing back the top of the playlist.
        Follow::Playlist { id, queue } => {
            server.create_playlist_queue(*queue, id, rating_key).await
        }
    };
    let created = match asked {
        Ok(created) => created,
        Err(e) => {
            tracing::warn!("could not build a play queue: {e:#}");
            return None;
        }
    };

    let whole = created.play_queue_total_count.unwrap_or_default() <= created.items.len() as i64;
    let Some(id) = created.play_queue_id.filter(|_| !whole) else {
        return Some(created);
    };

    match server.play_queue(id).await {
        Ok(rest) => Some(rest),
        Err(e) => {
            // The window we already have is a shorter playlist, not a broken one.
            tracing::warn!("could not read the whole play queue: {e:#}");
            Some(created)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::plex::Queue;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param, query_param_is_missing};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::playback::{fixtures::*, Kind};

    use crate::plex::timeline::Queued;
    use crate::plex::Http;
    use std::time::Duration;

    #[test]
    fn an_album_is_split_around_the_track_already_playing_just_as_a_season_is() {
        let album: Vec<_> = (1..=4).map(|i| track(&(200 + i).to_string(), i)).collect();

        let (before, after) =
            arrange(&test_server(), &album, "202", Quality::Original).expect("on this album");

        assert_eq!(keys(&before), ["201"]);
        assert_eq!(keys(&after), ["203", "204"]);
    }

    #[test]
    fn a_queued_track_carries_music_with_it_so_mpv_is_launched_for_music() {
        let entry = Entry::from_metadata(&test_server(), &track("201", 1), Quality::Original)
            .expect("playable");
        assert_eq!(entry.kind, Kind::Music);
    }

    #[test]
    fn a_season_is_split_around_the_episode_already_playing() {
        let season: Vec<_> = (1..=4)
            .map(|i| episode(&(100 + i).to_string(), i))
            .collect();

        let (before, after) =
            arrange(&test_server(), &season, "103", Quality::Original).expect("in this season");

        assert_eq!(keys(&before), ["101", "102"]);
        assert_eq!(keys(&after), ["104"]);
    }

    #[test]
    fn an_episode_from_another_season_does_not_get_a_playlist() {
        let season = vec![episode("101", 1), episode("102", 2)];

        assert_eq!(
            arrange(&test_server(), &season, "999", Quality::Original),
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
            arrange(&test_server(), &season, "102", Quality::Original).expect("in this season");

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
        Server::new(
            Http::new("plexmpv-test").expect("client"),
            plex.uri(),
            "token".into(),
            Some("test-machine".into()),
        )
    }

    /// The queue is addressed by a URI naming the server, and naming it wrongly is
    /// answered with an empty queue rather than an error, so the address is worth
    /// pinning. `continuous` is what carries the queue past the end of a season.
    #[tokio::test]
    async fn a_queue_is_asked_for_by_naming_both_the_server_and_the_item() {
        let plex = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/playQueues"))
            .and(query_param("type", "video"))
            .and(query_param("continuous", "1"))
            .and(query_param(
                "uri",
                "server://test-machine/com.plexapp.plugins.library/library/metadata/102",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": {
                    "playQueueID": 7,
                    "playQueueTotalCount": 3,
                    "Metadata": [queued_json("101", 1), queued_json("102", 2), queued_json("103", 3)],
                }
            })))
            .expect(1)
            .mount(&plex)
            .await;

        // Asking again for a queue we were already given in full is a wasted round trip.
        Mock::given(method("GET"))
            .and(path("/playQueues/7"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&plex)
            .await;

        let queue = build(&against(&plex), &Follow::Item(Queue::Video), "102")
            .await
            .expect("the server built a queue");
        assert_eq!(queue.items.len(), 3);
    }

    /// Creating a queue answers with a window onto it rather than all of it - 21 of 24
    /// episodes, on the show this was written against - and quietly playing only the
    /// window looks exactly like a working playlist until the episodes are counted.
    #[tokio::test]
    async fn a_queue_longer_than_the_reply_is_read_back_in_full() {
        let plex = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/playQueues"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": {
                    "playQueueID": 7,
                    "playQueueTotalCount": 4,
                    "Metadata": [queued_json("101", 1), queued_json("102", 2)],
                }
            })))
            .mount(&plex)
            .await;
        Mock::given(method("GET"))
            .and(path("/playQueues/7"))
            .and(query_param("window", "500"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": {
                    "playQueueID": 7,
                    "playQueueTotalCount": 4,
                    "Metadata": (1..=4)
                        .map(|i| queued_json(&(100 + i).to_string(), i))
                        .collect::<Vec<_>>(),
                }
            })))
            .expect(1)
            .mount(&plex)
            .await;

        let queue = build(&against(&plex), &Follow::Item(Queue::Video), "102")
            .await
            .expect("the server built a queue");
        assert_eq!(keys_of(&queue.items), ["101", "102", "103", "104"]);
    }

    /// A track picked out of a mix is followed by the mix, not by its album. That is a
    /// different request from the ordinary one: it names the playlist and where in it to
    /// start, and sends no `server://` URI at all, which is what the server would
    /// otherwise use to work out the surroundings we are trying not to get.
    #[tokio::test]
    async fn a_queue_out_of_a_playlist_names_the_playlist_and_not_the_item() {
        let plex = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/playQueues"))
            .and(query_param("type", "audio"))
            .and(query_param("playlistID", "10681"))
            // Sent encoded; wiremock matches what it decodes to.
            .and(query_param("key", "/library/metadata/102"))
            .and(query_param_is_missing("uri"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": {
                    "playQueueID": 7,
                    "playQueueTotalCount": 2,
                    "Metadata": [queued_json("101", 1), queued_json("102", 2)],
                }
            })))
            .expect(1)
            .mount(&plex)
            .await;

        let follow = Follow::Playlist {
            id: "10681".into(),
            queue: Queue::Audio,
        };
        let queue = build(&against(&plex), &follow, "102")
            .await
            .expect("the server built a queue");
        assert_eq!(keys_of(&queue.items), ["101", "102"]);
    }

    /// Three separate mistakes - a missing machine identifier, a wrong one, and a bare
    /// metadata path in place of the URI - are all answered with `200` and nothing in it.
    /// An empty queue is the failure it looks like, not a playlist of length zero.
    #[tokio::test]
    async fn an_empty_queue_is_treated_as_the_failure_it_is() {
        let plex = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/playQueues"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": { "playQueueID": 7, "playQueueTotalCount": 0 }
            })))
            .mount(&plex)
            .await;

        assert!(
            build(&against(&plex), &Follow::Item(Queue::Video), "102")
                .await
                .is_none(),
            "an empty queue means the item plays on its own, not that nothing plays"
        );
    }

    /// Without a machine identifier there is no URI to ask with, and asking anyway is
    /// answered with an empty queue, so it is refused before the round trip.
    #[tokio::test]
    async fn a_server_that_never_said_its_name_is_not_asked_for_a_queue() {
        let plex = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/playQueues"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&plex)
            .await;

        let anonymous = Server::new(
            Http::new("plexmpv-test").expect("client"),
            plex.uri(),
            "token".into(),
            None,
        );
        assert!(anonymous.create_queue(Queue::Video, "102").await.is_err());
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
            Some(Follow::Item(Queue::Video)),
            Quality::Original,
        );
        playlist.fill(&against(&plex), &mut ipc).await;

        assert_eq!(
            playlist.queued(),
            Some(Queued {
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

    fn keys_of(items: &[Item]) -> Vec<&str> {
        items.iter().filter_map(|i| i.id.as_deref()).collect()
    }
}
