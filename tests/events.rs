//! The server's change feed, driven by a stub that speaks server-sent events.

use std::time::Duration;

use shelfmpv::event::Msg;
use shelfmpv::plex::{events, Http, Server};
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
/// The next message, where one arrives inside the window.
async fn message(rx: &mut mpsc::Receiver<Msg>, within: Duration) -> Option<Msg> {
    tokio::time::timeout(within, rx.recv()).await.ok().flatten()
}

/// News every screen acts on, because a view offset has settled somewhere.
async fn refreshed(rx: &mut mpsc::Receiver<Msg>, within: Duration) -> bool {
    matches!(message(rx, within).await, Some(Msg::Refresh))
}

/// News only the sessions screen acts on.
async fn sessions_moved_on(rx: &mut mpsc::Receiver<Msg>, within: Duration) -> bool {
    matches!(message(rx, within).await, Some(Msg::Sessions))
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

/// A session part way through changes the list of what is playing and nothing else, so it
/// travels as its own message and every other screen ignores it.
#[tokio::test]
async fn a_session_still_running_is_news_only_for_the_sessions_screen() {
    let (_stub, mut rx) = streaming(playing("a-phone", "playing")).await;
    assert!(sessions_moved_on(&mut rx, Duration::from_secs(5)).await);
}

/// Keepalives, progress chatter and a scan that has only started say nothing worth acting
/// on at all, of either kind.
#[tokio::test]
async fn keepalives_and_chatter_are_left_alone() {
    let mut body = String::new();
    for _ in 0..5 {
        body.push_str("event: ping\ndata: {}\n\n");
    }
    body.push_str(&scan("started"));
    body.push_str("event: progress\ndata: {\"ProgressNotification\":{\"message\":\"x\"}}\n\n");

    let (_stub, mut rx) = streaming(body).await;
    assert!(message(&mut rx, Duration::from_secs(2)).await.is_none());
}

/// The two quiet windows are separate, so a heartbeat arriving just before a stop cannot
/// swallow it - and the stop is the one every other screen is waiting for.
#[tokio::test]
async fn a_heartbeat_does_not_swallow_the_stop_behind_it() {
    let mut body = String::new();
    body.push_str(&playing("a-phone", "playing"));
    body.push_str(&playing("a-phone", "stopped"));

    let (_stub, mut rx) = streaming(body).await;
    assert!(sessions_moved_on(&mut rx, Duration::from_secs(5)).await);
    assert!(refreshed(&mut rx, Duration::from_secs(5)).await);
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
