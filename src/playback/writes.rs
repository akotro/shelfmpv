//! The one ordered queue every write to the server goes through.

use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::media::progress::{Playing, Report};
use crate::media::Change;
use crate::server::Server;

/// A write to the server, queued rather than awaited: the event loop is the only thing
/// reading mpv's socket, and mpv stalls once that socket fills up.
pub(super) enum Write {
    Timeline(Playing, Report),
    Streams(Change),
    /// This item was played to its end.
    Finished(String),
}

/// One task drains the queue in order. Two timeline posts that crossed would leave
/// the server holding the older position.
pub(super) fn spawn_writes(server: Server) -> (mpsc::UnboundedSender<Write>, JoinHandle<()>) {
    let (tx, mut rx) = mpsc::unbounded_channel::<Write>();
    let task = tokio::spawn(async move {
        while let Some(write) = rx.recv().await {
            let failed = match &write {
                Write::Timeline(item, report) => server
                    .report(item, *report)
                    .await
                    .err()
                    .map(|e| format!("timeline post failed: {e:#}")),
                Write::Streams(change) => server
                    .select_streams(change)
                    .await
                    .err()
                    .map(|e| format!("could not save the track choice: {e:#}")),
                Write::Finished(id) => server
                    .finished(id)
                    .await
                    .err()
                    .map(|e| format!("could not mark {id} watched: {e:#}")),
            };
            if let Some(message) = failed {
                tracing::warn!("{message}");
            }
        }
    });
    (tx, task)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use crate::media::progress::State;

    use super::*;

    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::playback::fixtures::*;

    #[tokio::test]
    async fn queued_writes_go_out_in_order_and_are_all_finished_before_the_session_returns() {
        let mock = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/:/timeline"))
            // Slow enough that awaiting these in the event loop would stop it reading
            // mpv's socket for most of a second.
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(80)))
            .mount(&mock)
            .await;
        Mock::given(method("PUT"))
            .and(path("/library/parts/77"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&mock)
            .await;

        let (writes, writer) = spawn_writes(stub_server(&mock));
        let item = Playing::new("20472".into(), "/library/metadata/20472".into());
        let queued = Instant::now();
        for time_ms in [1000, 2000] {
            let report = Report {
                state: State::Playing,
                time_ms,
                duration_ms: 9000,
            };
            writes
                .send(Write::Timeline(item.clone(), report))
                .expect("queued");
        }
        writes
            .send(Write::Streams(Change {
                part_id: "77".into(),
                audio_stream_id: Some("102".into()),
                subtitle_stream_id: None,
            }))
            .expect("queued");
        assert!(
            queued.elapsed() < Duration::from_millis(50),
            "queueing must not wait on the network"
        );

        drop(writes);
        writer.await.expect("the writer finishes the queue");

        let sent: Vec<String> = mock
            .received_requests()
            .await
            .expect("recorded")
            .iter()
            .map(|r| {
                format!(
                    "{} {}?{}",
                    r.method,
                    r.url.path(),
                    r.url.query().unwrap_or("")
                )
            })
            .collect();
        assert_eq!(
            sent.len(),
            3,
            "nothing was dropped on the way out: {sent:?}"
        );
        assert!(sent[0].contains("time=1000"), "{:?}", sent[0]);
        assert!(
            sent[1].contains("time=2000"),
            "the later position must not overtake the earlier one: {:?}",
            sent[1]
        );
        assert!(sent[2].contains("audioStreamID=102"), "{:?}", sent[2]);
    }

    /// Plex was seen not to count a film played out as watched from the reports alone,
    /// so it is told. Jellyfin counts it from the stopped report, and hears nothing more.
    #[tokio::test]
    async fn an_item_played_to_its_end_is_marked_watched_where_the_reports_are_not_enough() {
        let mock = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/:/scrobble"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&mock)
            .await;
        for server in [stub_server(&mock), jellyfin_at(&mock)] {
            let (writes, writer) = spawn_writes(server);
            writes
                .send(Write::Finished("20472".into()))
                .expect("queued");
            drop(writes);
            writer.await.expect("the writer finishes the queue");
        }

        let sent: Vec<String> = mock
            .received_requests()
            .await
            .expect("recorded")
            .iter()
            .map(|r| format!("{}?{}", r.url.path(), r.url.query().unwrap_or("")))
            .collect();
        assert_eq!(sent.len(), 1, "only plex is told: {sent:?}");
        assert!(sent[0].starts_with("/:/scrobble?"), "{sent:?}");
        assert!(sent[0].contains("key=20472"), "{sent:?}");
    }

    #[tokio::test]
    async fn a_write_plex_rejects_does_not_stop_the_ones_behind_it() {
        let mock = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/:/timeline"))
            .respond_with(ResponseTemplate::new(500))
            .up_to_n_times(1)
            .mount(&mock)
            .await;
        Mock::given(method("GET"))
            .and(path("/:/timeline"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&mock)
            .await;

        let (writes, writer) = spawn_writes(stub_server(&mock));
        let item = Playing::new("20472".into(), "/library/metadata/20472".into());
        for time_ms in [1000, 2000] {
            writes
                .send(Write::Timeline(
                    item.clone(),
                    Report {
                        state: State::Playing,
                        time_ms,
                        duration_ms: 9000,
                    },
                ))
                .expect("queued");
        }
        drop(writes);
        writer.await.expect("the writer survives a rejection");

        assert_eq!(
            mock.received_requests().await.expect("recorded").len(),
            2,
            "the stopped ping still has to get through after a failed heartbeat"
        );
    }
}
