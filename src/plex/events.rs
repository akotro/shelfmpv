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
    let mut sent: Option<Instant> = None;

    loop {
        let chunk = tokio::time::timeout(SILENCE, response.chunk())
            .await
            .context("the event stream went quiet")??;
        let Some(chunk) = chunk else { return Ok(()) };
        buffer.push_str(&String::from_utf8_lossy(&chunk));

        while let Some(end) = buffer.find("\n\n") {
            let frame: String = buffer.drain(..end + 2).collect();
            if !changed(&frame) || sent.is_some_and(|at| at.elapsed() < QUIET) {
                continue;
            }
            tracing::debug!(
                event = field(&frame, "event").unwrap_or("?"),
                "the server says something we show has changed"
            );
            if tx.send(Msg::Refresh).await.is_err() {
                return Ok(());
            }
            sent = Some(Instant::now());
        }

        if buffer.len() > LONGEST_FRAME {
            bail!("an event frame never ended");
        }
    }
}

/// Whether a frame is the server telling us that something we show has moved on.
fn changed(frame: &str) -> bool {
    let (Some(kind), Some(data)) = (field(frame, "event"), field(frame, "data")) else {
        return false;
    };
    let Ok(data) = serde_json::from_str::<Value>(data) else {
        return false;
    };

    match kind {
        // Someone has stopped watching, so the view offset we show for that item has
        // settled on something new. Only the stop is worth acting on: a session reports
        // itself every few seconds, and refreshing along with it would rebuild the
        // screen under the viewer for the length of a film.
        //
        // Sessions we are driving ourselves are not filtered out, deliberately. The
        // notification identifies a client, and our client identifier belongs to the
        // config file rather than the process, so two plexmpv instances sharing a config
        // cannot be told apart here - discarding our own would have discarded the other
        // instance's too. Letting ours through costs one extra refresh at the moment we
        // were about to refresh anyway.
        "playing" => data["PlaySessionStateNotification"]["state"] == "stopped",
        // A scan finished. The thousands of per-file updates leading up to it say
        // nothing that is still true by the end.
        "activity" => {
            let activity = &data["ActivityNotification"];
            activity["event"] == "ended"
                && activity["Activity"]["type"]
                    .as_str()
                    .is_some_and(|kind| kind.starts_with("library.update."))
        }
        _ => false,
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

    #[test]
    fn anyone_finishing_with_something_is_news() {
        assert!(changed(&playing("a-phone", "stopped")));
    }

    #[test]
    fn a_session_still_running_is_not_news_yet() {
        assert!(!changed(&playing("a-phone", "playing")));
        assert!(!changed(&playing("a-phone", "paused")));
        assert!(!changed(&playing("a-phone", "buffering")));
    }

    /// Our client identifier belongs to the config file, not to the process, so a second
    /// instance sharing that config is indistinguishable from us here. Both are news.
    #[test]
    fn a_session_wearing_our_own_identity_is_still_news() {
        assert!(changed(&playing(US, "stopped")));
        assert!(!changed(&playing(US, "playing")));
    }

    #[test]
    fn a_finished_scan_is_news_but_the_running_commentary_is_not() {
        assert!(changed(&activity("ended", "library.update.section")));
        assert!(!changed(&activity("started", "library.update.section")));
        assert!(!changed(&activity("updated", "library.update.section")));
    }

    #[test]
    fn work_that_does_not_touch_the_library_is_not_news() {
        assert!(!changed(&activity(
            "ended",
            "provider.subscriptions.process"
        )));
        assert!(!changed(&activity(
            "ended",
            "media.generate.music.analysis"
        )));
    }

    #[test]
    fn keepalives_and_nonsense_are_ignored() {
        assert!(!changed("event: ping\ndata: {}\n\n"));
        assert!(!changed("event: playing\ndata: not json\n\n"));
        assert!(!changed("event: playing\n\n"));
        assert!(!changed("data: {}\n\n"));
        assert!(!changed(""));
    }

    #[test]
    fn an_event_we_have_never_seen_before_is_left_alone() {
        assert!(!changed(
            "event: backgroundProcessingQueue\ndata: {\"BackgroundProcessingQueueEventNotification\":{\"queueID\":1}}\n\n"
        ));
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
