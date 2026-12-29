use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::event::Msg;
use crate::media::events::{Debounce, News};
use crate::media::ServerId;
use crate::plex::Server;

// The `filters` param is only a hint, so client-side filtering below is still needed.
const PATH: &str = "/:/eventsource/notifications?filters=playing,activity";

const SILENCE: Duration = Duration::from_secs(60);

// The HTTP client caps requests at 30s, which would kill the stream mid-flow.
const SESSION: Duration = Duration::from_secs(3600);

const RETRY: Duration = Duration::from_secs(5);

const LONGEST_FRAME: usize = 64 * 1024;

pub async fn listen(server: Server, id: ServerId, tx: mpsc::Sender<Msg>) {
    while !tx.is_closed() {
        if let Err(e) = follow(&server, id, &tx).await {
            tracing::debug!("event stream ended: {e:#}");
        }
        tokio::time::sleep(RETRY).await;
    }
}

async fn follow(server: &Server, id: ServerId, tx: &mpsc::Sender<Msg>) -> Result<()> {
    let mut response = server
        .get(PATH)?
        .header(reqwest::header::ACCEPT, "text/event-stream")
        .timeout(SESSION)
        .send()
        .await
        .context("opening the event stream")?
        .error_for_status()?;

    let mut buffer = Vec::new();
    let mut debounce = Debounce::default();

    loop {
        let chunk = tokio::time::timeout(SILENCE, response.chunk())
            .await
            .context("the event stream went quiet")??;
        let Some(chunk) = chunk else { return Ok(()) };
        buffer.extend_from_slice(&chunk);

        while let Some(frame) = next_frame(&mut buffer) {
            let Some(news) = changed(&frame) else {
                continue;
            };
            let Some(news) = debounce.admit(news, Instant::now()) else {
                continue;
            };
            tracing::debug!(
                event = field(&frame, "event").unwrap_or("?"),
                "the server says something we show has changed"
            );
            if tx.send(Msg::news(id, news)).await.is_err() {
                return Ok(());
            }
        }

        if buffer.len() > LONGEST_FRAME {
            bail!("an event frame never ended");
        }
    }
}

/// Read as text only once it is whole: a chunk can end in the middle of a character.
fn next_frame(buffer: &mut Vec<u8>) -> Option<String> {
    let end = (0..buffer.len()).find_map(|at| {
        ["\n\n", "\n\r\n"]
            .into_iter()
            .find(|blank| buffer[at..].starts_with(blank.as_bytes()))
            .map(|blank| at + blank.len())
    })?;
    let frame: Vec<u8> = buffer.drain(..end).collect();
    Some(String::from_utf8_lossy(&frame).into_owned())
}

fn changed(frame: &str) -> Option<News> {
    let (Some(kind), Some(data)) = (field(frame, "event"), field(frame, "data")) else {
        return None;
    };
    let Ok(data) = serde_json::from_str::<Value>(data) else {
        return None;
    };

    match kind {
        // Our own sessions are deliberately not filtered out: the client identifier comes
        // from the state file, not the process, so another shelfmpv instance sharing the
        // state is indistinguishable from us here.
        "playing" => match data["PlaySessionStateNotification"]["state"] == "stopped" {
            true => Some(News::Settled),
            false => Some(News::Playing),
        },
        "activity" => {
            let activity = &data["ActivityNotification"];
            let ended = activity["event"] == "ended"
                && activity["Activity"]["type"]
                    .as_str()
                    .is_some_and(|kind| kind.starts_with("library.update."));
            ended.then_some(News::Settled)
        }
        _ => None,
    }
}

fn field<'a>(frame: &'a str, name: &str) -> Option<&'a str> {
    frame
        .lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
        .map(str::trim)
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn a_frame_is_whole_however_its_lines_end_and_its_bytes_arrive() {
        let stopped = playing("un-téléphone", "stopped");
        for stream in [stopped.repeat(2), stopped.repeat(2).replace('\n', "\r\n")] {
            let mut buffer = Vec::new();
            let mut frames = Vec::new();
            for byte in stream.bytes() {
                buffer.push(byte);
                frames.extend(next_frame(&mut buffer));
            }
            assert_eq!(frames.len(), 2);
            for frame in frames {
                assert_eq!(changed(&frame), Some(News::Settled));
                assert!(frame.contains("un-téléphone"), "{frame}");
            }
            assert!(buffer.is_empty());
        }
    }

    #[test]
    fn anyone_finishing_with_something_is_news_everywhere() {
        assert_eq!(changed(&playing("a-phone", "stopped")), Some(News::Settled));
    }

    #[test]
    fn a_session_still_running_is_news_only_where_sessions_are_shown() {
        for state in ["playing", "paused", "buffering"] {
            assert_eq!(
                changed(&playing("a-phone", state)),
                Some(News::Playing),
                "{state}"
            );
        }
    }

    #[test]
    fn a_session_wearing_our_own_identity_is_still_news() {
        assert_eq!(changed(&playing(US, "stopped")), Some(News::Settled));
        assert_eq!(changed(&playing(US, "playing")), Some(News::Playing));
    }

    #[test]
    fn a_finished_scan_is_news_but_the_running_commentary_is_not() {
        assert_eq!(
            changed(&activity("ended", "library.update.section")),
            Some(News::Settled)
        );
        assert!(changed(&activity("started", "library.update.section")).is_none());
        assert!(changed(&activity("updated", "library.update.section")).is_none());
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
        assert_eq!(field("eventsource: x\n", "event"), None);
    }
}
