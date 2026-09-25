//! The server's own change feed. Plex publishes what it is up to over server-sent
//! events, which is both cheaper and far more timely than asking it again on a timer.

use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::event::Msg;
use crate::plex::Server;

/// The server also streams per-file scan progress, which arrives in the thousands and
/// says nothing about what we show. Asking for less is a hint rather than a promise, so
/// the dispatch below still decides for itself.
const PATH: &str = "/:/eventsource/notifications?filters=playing,activity";

/// A scan finishes in a burst, and one refresh covers the lot of it.
const QUIET: Duration = Duration::from_secs(2);

/// Keepalives arrive about every ten seconds, so a stream this silent has died in a
/// way that never reached us as an error.
const SILENCE: Duration = Duration::from_secs(60);

/// The client caps every request at thirty seconds, which would cut the stream off
/// mid-flow. Reconnecting is ordinary for server-sent events, so we do it deliberately
/// rather than being surprised by it.
const SESSION: Duration = Duration::from_secs(3600);

/// How long to leave the server alone after the stream drops.
const RETRY: Duration = Duration::from_secs(5);

/// A frame that never ends is the stream having gone wrong, not a very long frame.
const LONGEST_FRAME: usize = 64 * 1024;

/// Watch until the receiver goes away, picking the stream back up whenever it ends.
pub async fn listen(server: Server, tx: mpsc::Sender<Msg>) {
    while !tx.is_closed() {
        if let Err(e) = follow(&server, &tx).await {
            tracing::debug!("event stream ended: {e:#}");
        }
        tokio::time::sleep(RETRY).await;
    }
}

async fn follow(server: &Server, tx: &mpsc::Sender<Msg>) -> Result<()> {
    let mut response = server
        .get(PATH)
        .header(reqwest::header::ACCEPT, "text/event-stream")
        .timeout(SESSION)
        .send()
        .await
        .context("opening the event stream")?
        .error_for_status()?;

    let mut buffer = String::new();
    let mut debounce = Debounce::default();

    loop {
        let chunk = tokio::time::timeout(SILENCE, response.chunk())
            .await
            .context("the event stream went quiet")??;
        let Some(chunk) = chunk else { return Ok(()) };
        buffer.push_str(&String::from_utf8_lossy(&chunk));

        while let Some(end) = buffer.find("\n\n") {
            let frame: String = buffer.drain(..end + 2).collect();
            let Some(change) = changed(&frame) else {
                continue;
            };
            let Some(msg) = debounce.admit(change, Instant::now()) else {
                continue;
            };
            tracing::debug!(
                event = field(&frame, "event").unwrap_or("?"),
                "the server says something we show has changed"
            );
            if tx.send(msg).await.is_err() {
                return Ok(());
            }
        }

        if buffer.len() > LONGEST_FRAME {
            bail!("an event frame never ended");
        }
    }
}

/// The quiet window, kept per kind of news rather than shared.
///
/// A session reports itself every few seconds, so one shared window would let heartbeats
/// swallow the stop that follows them - and the stop is the one every other screen is
/// waiting for, because it is what settles a view offset.
#[derive(Default)]
struct Debounce {
    settled: Option<Instant>,
    playing: Option<Instant>,
}

impl Debounce {
    /// What to send for this change, or nothing where news of the same kind went out too
    /// recently to be worth repeating. `now` is passed in so the rule can be tested
    /// without waiting for it.
    fn admit(&mut self, change: Change, now: Instant) -> Option<Msg> {
        let (last, msg) = match change {
            Change::Settled => (&mut self.settled, Msg::Refresh),
            Change::Playing => (&mut self.playing, Msg::Sessions),
        };
        if last.is_some_and(|at| now.duration_since(at) < QUIET) {
            return None;
        }
        *last = Some(now);
        Some(msg)
    }
}

/// What a frame says has moved on, where it says anything at all.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Change {
    /// Something we show has settled on a new value - a stop, or a finished scan. Every
    /// screen may be showing it, so every screen is refreshed.
    Settled,
    /// A session is part way through. Only the sessions screen shows this, and it arrives
    /// for as long as anybody is watching anything.
    Playing,
}

/// Whether a frame is the server telling us that something we show has moved on.
fn changed(frame: &str) -> Option<Change> {
    let (Some(kind), Some(data)) = (field(frame, "event"), field(frame, "data")) else {
        return None;
    };
    let Ok(data) = serde_json::from_str::<Value>(data) else {
        return None;
    };

    match kind {
        // A stop means the view offset we show for that item has settled on something new,
        // which any screen may be showing. Anything else is a session part way through: it
        // changes the list of what is playing without changing what anything else shows.
        //
        // Sessions we are driving ourselves are not filtered out, deliberately. The
        // notification identifies a client, and our client identifier belongs to the
        // config file rather than the process, so two plexmpv instances sharing a config
        // cannot be told apart here - discarding our own would have discarded the other
        // instance's too. Letting ours through costs one extra refresh at the moment we
        // were about to refresh anyway.
        "playing" => match data["PlaySessionStateNotification"]["state"] == "stopped" {
            true => Some(Change::Settled),
            false => Some(Change::Playing),
        },
        // A scan finished. The thousands of per-file updates leading up to it say
        // nothing that is still true by the end.
        "activity" => {
            let activity = &data["ActivityNotification"];
            let ended = activity["event"] == "ended"
                && activity["Activity"]["type"]
                    .as_str()
                    .is_some_and(|kind| kind.starts_with("library.update."));
            ended.then_some(Change::Settled)
        }
        _ => None,
    }
}

/// One `name: value` line out of a server-sent event frame.
fn field<'a>(frame: &'a str, name: &str) -> Option<&'a str> {
    frame
        .lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
        .map(str::trim)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Captured from a real server, trimmed only of the token.
    fn playing(client: &str, state: &str) -> String {
        format!(
            "event: playing\ndata: {{\"PlaySessionStateNotification\":{{\"sessionKey\":\"10\",\
             \"clientIdentifier\":\"{client}\",\"guid\":\"\",\"ratingKey\":\"20340\",\
             \"url\":\"\",\"key\":\"/library/metadata/20340\",\"viewOffset\":193068,\
             \"state\":\"{state}\"}}}}\n\n"
        )
    }

    fn activity(event: &str, kind: &str) -> String {
        format!(
            "event: activity\ndata: {{\"ActivityNotification\":{{\"event\":\"{event}\",\
             \"uuid\":\"cfa425d0\",\"Activity\":{{\"uuid\":\"cfa425d0\",\"type\":\"{kind}\",\
             \"cancellable\":false,\"userID\":1,\"title\":\"Scanning Movies\",\"progress\":100,\
             \"Context\":{{\"librarySectionID\":\"1\"}}}}}}}}\n\n"
        )
    }

    const US: &str = "256c6f02-6662-4734-8c57-62b1249f2ee8";

    /// A stop settles the view offset for whatever was being watched, and any screen may
    /// be showing that item, so it is news everywhere.
    #[test]
    fn anyone_finishing_with_something_is_news_everywhere() {
        assert_eq!(
            changed(&playing("a-phone", "stopped")),
            Some(Change::Settled)
        );
    }

    /// A session part way through changes the list of what is playing and nothing else, so
    /// it is news only where that list is what is on screen.
    #[test]
    fn a_session_still_running_is_news_only_where_sessions_are_shown() {
        for state in ["playing", "paused", "buffering"] {
            assert_eq!(
                changed(&playing("a-phone", state)),
                Some(Change::Playing),
                "{state}"
            );
        }
    }

    /// Our client identifier belongs to the config file, not to the process, so a second
    /// instance sharing that config is indistinguishable from us here. Both are news.
    #[test]
    fn a_session_wearing_our_own_identity_is_still_news() {
        assert_eq!(changed(&playing(US, "stopped")), Some(Change::Settled));
        assert_eq!(changed(&playing(US, "playing")), Some(Change::Playing));
    }

    #[test]
    fn a_finished_scan_is_news_but_the_running_commentary_is_not() {
        assert_eq!(
            changed(&activity("ended", "library.update.section")),
            Some(Change::Settled)
        );
        assert!(changed(&activity("started", "library.update.section")).is_none());
        assert!(changed(&activity("updated", "library.update.section")).is_none());
    }

    /// The two quiet windows are separate. A session reports itself every few seconds, and
    /// with one shared window the heartbeat arriving just before a stop would swallow it -
    /// losing the only notification that tells every other screen its offsets have moved.
    #[test]
    fn a_heartbeat_does_not_swallow_the_stop_that_follows_it() {
        let mut debounce = Debounce::default();
        let now = Instant::now();

        assert!(matches!(
            debounce.admit(Change::Playing, now),
            Some(Msg::Sessions)
        ));
        // Well inside the quiet window, and still admitted, because it is other news.
        assert!(matches!(
            debounce.admit(Change::Settled, now),
            Some(Msg::Refresh)
        ));
    }

    /// Within its own window, news of a kind already sent is dropped - that is what keeps a
    /// session's few-second heartbeat from redrawing the screen at that rate.
    #[test]
    fn news_of_a_kind_already_sent_waits_for_the_quiet_window_to_pass() {
        let mut debounce = Debounce::default();
        let now = Instant::now();

        assert!(debounce.admit(Change::Playing, now).is_some());
        assert!(debounce.admit(Change::Playing, now + QUIET / 2).is_none());
        assert!(debounce.admit(Change::Playing, now + QUIET).is_some());
    }

    #[test]
    fn work_that_does_not_touch_the_library_is_not_news() {
        assert!(changed(&activity("ended", "provider.subscriptions.process")).is_none());
        assert!(changed(&activity("ended", "media.generate.music.analysis")).is_none());
    }

    #[test]
    fn keepalives_and_nonsense_are_ignored() {
        assert!(changed("event: ping\ndata: {}\n\n").is_none());
        assert!(changed("event: playing\ndata: not json\n\n").is_none());
        assert!(changed("event: playing\n\n").is_none());
        assert!(changed("data: {}\n\n").is_none());
        assert!(changed("").is_none());
    }

    #[test]
    fn an_event_we_have_never_seen_before_is_left_alone() {
        assert!(changed(
            "event: backgroundProcessingQueue\ndata: {\"BackgroundProcessingQueueEventNotification\":{\"queueID\":1}}\n\n"
        )
        .is_none());
    }

    #[test]
    fn a_field_is_read_off_its_own_line_and_not_a_similar_one() {
        let frame = "event: playing\ndata: {\"a\":1}\n";
        assert_eq!(field(frame, "event"), Some("playing"));
        assert_eq!(field(frame, "data"), Some("{\"a\":1}"));
        assert_eq!(field(frame, "id"), None);
        // `eventsource` starts with `event` but is a different field.
        assert_eq!(field("eventsource: x\n", "event"), None);
    }
}
