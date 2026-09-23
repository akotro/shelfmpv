//! The server's change feed, driven by a stub that speaks server-sent events.

use std::time::Duration;

use plexmpv::event::Msg;
use plexmpv::plex::{events, Http, Server};
use tokio::sync::mpsc;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const US: &str = "test-client";

fn playing(client: &str, state: &str) -> String {
    format!(
        "event: playing\ndata: {{\"PlaySessionStateNotification\":{{\"sessionKey\":\"10\",\
         \"clientIdentifier\":\"{client}\",\"ratingKey\":\"20340\",\
         \"key\":\"/library/metadata/20340\",\"viewOffset\":193068,\"state\":\"{state}\"}}}}\n\n"
    )
}

fn scan(event: &str) -> String {
    format!(
        "event: activity\ndata: {{\"ActivityNotification\":{{\"event\":\"{event}\",\
         \"Activity\":{{\"type\":\"library.update.section\",\"title\":\"Scanning Movies\",\
         \"progress\":100}}}}}}\n\n"
    )
}

/// A stub that answers the event stream with `body` and then hangs up.
async fn streaming(body: String) -> (MockServer, mpsc::Receiver<Msg>) {
    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/:/eventsource/notifications"))
        .and(header("accept", "text/event-stream"))
        .and(header("x-plex-token", "server-token"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&stub)
        .await;

    let http = Http::new(US).expect("client builds");
    let server = Server::new(
        http,
        stub.uri(),
        "server-token".into(),
        Some("test-machine".into()),
    );
    let (tx, rx) = mpsc::channel(16);
    tokio::spawn(events::listen(server, tx));
    (stub, rx)
}

/// Whether a refresh turns up before `within`. Nothing else is ever sent down this
/// channel, so the variant does not need checking.
async fn refreshed(rx: &mut mpsc::Receiver<Msg>, within: Duration) -> bool {
    matches!(tokio::time::timeout(within, rx.recv()).await, Ok(Some(_)))
}

#[tokio::test]
async fn a_finished_scan_asks_for_a_refresh() {
    let (_stub, mut rx) = streaming(scan("ended")).await;
    assert!(refreshed(&mut rx, Duration::from_secs(5)).await);
}

#[tokio::test]
async fn someone_finishing_asks_for_a_refresh() {
    let (_stub, mut rx) = streaming(playing("a-phone", "stopped")).await;
    assert!(refreshed(&mut rx, Duration::from_secs(5)).await);
}

/// A second instance sharing our config sends our client identifier, so a stop cannot be
/// attributed to one instance or the other. Both have to count.
#[tokio::test]
async fn a_stop_wearing_our_own_identity_asks_for_a_refresh() {
    let (_stub, mut rx) = streaming(playing(US, "stopped")).await;
    assert!(refreshed(&mut rx, Duration::from_secs(5)).await);
}

#[tokio::test]
async fn a_burst_costs_one_refresh_rather_than_one_each() {
    let mut body = String::new();
    body.push_str("event: ping\ndata: {}\n\n");
    for _ in 0..20 {
        body.push_str(&scan("updated"));
    }
    body.push_str(&scan("ended"));
    body.push_str(&playing("a-phone", "stopped"));
    body.push_str(&scan("ended"));

    let (_stub, mut rx) = streaming(body).await;
    assert!(refreshed(&mut rx, Duration::from_secs(5)).await);
    // The rest of the burst falls inside the quiet period, and the stub hangs up long
    // before the stream would be picked back up.
    assert!(!refreshed(&mut rx, Duration::from_millis(500)).await);
}

#[tokio::test]
async fn sessions_still_running_and_keepalives_are_left_alone() {
    let mut body = String::new();
    for _ in 0..5 {
        body.push_str("event: ping\ndata: {}\n\n");
        body.push_str(&playing("a-phone", "playing"));
        body.push_str(&playing(US, "paused"));
    }
    body.push_str(&scan("started"));
    body.push_str("event: progress\ndata: {\"ProgressNotification\":{\"message\":\"x\"}}\n\n");

    let (_stub, mut rx) = streaming(body).await;
    assert!(!refreshed(&mut rx, Duration::from_secs(2)).await);
}

#[tokio::test]
async fn a_stream_that_never_answers_is_not_fatal() {
    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/:/eventsource/notifications"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&stub)
        .await;

    let http = Http::new(US).expect("client builds");
    let server = Server::new(
        http,
        stub.uri(),
        "server-token".into(),
        Some("test-machine".into()),
    );
    let (tx, mut rx) = mpsc::channel(16);
    let listening = tokio::spawn(events::listen(server, tx));

    assert!(!refreshed(&mut rx, Duration::from_millis(500)).await);
    assert!(!listening.is_finished(), "the listener keeps trying");
    listening.abort();
}
