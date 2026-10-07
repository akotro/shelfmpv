//! The two halves of playback that talk to something outside the process: the mpv IPC
//! socket, and the Plex timeline endpoint. Neither test needs mpv or a Plex server.

use std::path::Path;
use std::time::Duration;

use shelfmpv::media::progress::{Playing, Report, State};
use shelfmpv::mpv::{Event, Ipc, Mpv, Open, Track};
use shelfmpv::playback::{Kind, StreamIds, Subtitle, Tracks};
use shelfmpv::plex::{Http, Server};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Stands in for mpv: reads `commands` command lines, replies to each, emits `script`,
/// then hangs up. Returns what the client sent.
async fn fake_mpv(stream: UnixStream, commands: usize, script: &[&str]) -> Vec<String> {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();

    let mut received = Vec::new();
    for id in 0..commands {
        match lines.next_line().await.expect("read command") {
            Some(line) => received.push(line),
            None => break,
        }
        let reply = format!(r#"{{"request_id":{id},"error":"success"}}"#);
        writer
            .write_all(format!("{reply}\n").as_bytes())
            .await
            .expect("reply");
    }

    for line in script {
        writer
            .write_all(format!("{line}\n").as_bytes())
            .await
            .expect("emit event");
    }
    writer.shutdown().await.expect("hang up");
    received
}

fn socket_path(dir: &Path) -> std::path::PathBuf {
    dir.join("mpv.sock")
}

#[tokio::test]
async fn observed_properties_arrive_as_events_and_replies_are_ignored() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = socket_path(dir.path());
    let listener = UnixListener::bind(&socket).expect("bind");

    let mpv = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        fake_mpv(
            stream,
            6,
            &[
                r#"{"event":"file-loaded"}"#,
                r#"{"event":"property-change","id":3,"name":"duration","data":9660.0}"#,
                r#"{"event":"property-change","id":2,"name":"pause","data":false}"#,
                r#"{"event":"property-change","id":5,"name":"aid","data":"auto"}"#,
                r#"{"event":"property-change","id":5,"name":"aid","data":2}"#,
                r#"{"event":"property-change","id":6,"name":"sid","data":false}"#,
                r#"{"event":"property-change","id":1,"name":"time-pos","data":null}"#,
                r#"{"event":"property-change","id":1,"name":"time-pos","data":120.5}"#,
                r#"{"event":"seek"}"#,
                r#"{"event":"property-change","id":1,"name":"time-pos","data":600.0}"#,
                r#"{"event":"end-file","reason":"quit"}"#,
            ],
        )
        .await
    });

    let mut ipc = Ipc::connect(&socket).await.expect("connect");
    ipc.observe().await.expect("observe");

    let mut events = Vec::new();
    while let Some(event) = ipc.next().await.expect("read event") {
        events.push(event);
    }

    assert_eq!(
        events,
        vec![
            Event::Loaded,
            Event::Duration(9660.0),
            Event::Pause(false),
            Event::Aid(Track::Number(2)),
            Event::Sid(Track::Off),
            Event::TimePos(120.5),
            Event::Seek,
            Event::TimePos(600.0),
        ],
        "replies, unknown events, null properties and an unsettled \"auto\" track \
         should be skipped"
    );

    let sent = mpv.await.expect("fake mpv");
    assert_eq!(sent.len(), 6, "one observe_property per property");
    assert!(sent[0].contains("observe_property"), "{:?}", sent[0]);
    assert!(sent[0].contains("time-pos"), "{:?}", sent[0]);
    assert!(sent[1].contains("pause"), "{:?}", sent[1]);
    assert!(sent[2].contains("duration"), "{:?}", sent[2]);
    assert!(sent[3].contains("playlist-pos"), "{:?}", sent[3]);
    assert!(sent[4].contains("aid"), "{:?}", sent[4]);
    assert!(sent[5].contains("sid"), "{:?}", sent[5]);
}

#[tokio::test]
async fn a_playlist_position_names_the_episode_that_took_over() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = socket_path(dir.path());
    let listener = UnixListener::bind(&socket).expect("bind");

    let mpv = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        fake_mpv(
            stream,
            0,
            &[
                r#"{"event":"property-change","id":4,"name":"playlist-pos","data":2}"#,
                r#"{"event":"property-change","id":4,"name":"playlist-pos","data":-1}"#,
                r#"{"event":"property-change","id":4,"name":"playlist-pos","data":null}"#,
            ],
        )
        .await
    });

    let mut ipc = Ipc::connect(&socket).await.expect("connect");
    let mut events = Vec::new();
    while let Some(event) = ipc.next().await.expect("read event") {
        events.push(event);
    }

    assert_eq!(
        events,
        vec![Event::PlaylistPos(2), Event::PlaylistPos(-1)],
        "-1 is a real report that nothing is playing; null is not"
    );
    mpv.await.expect("fake mpv");
}

#[tokio::test]
async fn queued_episodes_carry_their_own_title_and_resume_point() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = socket_path(dir.path());
    let listener = UnixListener::bind(&socket).expect("bind");

    let mpv = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        fake_mpv(stream, 3, &[]).await
    });

    let mut ipc = Ipc::connect(&socket).await.expect("connect");
    let dubbed = Tracks {
        audio: Some(1),
        subtitle: Subtitle::Embedded(2),
        ids: StreamIds::default(),
    };
    let silent = Tracks {
        audio: None,
        subtitle: Subtitle::Off,
        ids: StreamIds::default(),
    };
    let open = |url, title, start_secs, tracks, headers, converted| Open {
        url,
        title,
        start_secs,
        tracks,
        kind: Kind::Video,
        headers,
        sidecar: None,
        converted,
    };
    // A header mpv was not launched with, commas and all, as Jellyfin's is.
    let jellyfin = ["Authorization: MediaBrowser Client=\"shelfmpv\", Token=\"T\"".to_string()];
    ipc.load(
        open("http://s/1", "Andor - S01E01", 0.0, None, &[], false),
        Some(0),
    )
    .await
    .expect("insert");
    ipc.load(
        open(
            "http://s/2",
            "Andor - S01E02",
            61.5,
            Some(&dubbed),
            &[],
            false,
        ),
        None,
    )
    .await
    .expect("append");
    ipc.load(
        open(
            "http://s/3",
            "Andor - S01E03",
            0.0,
            Some(&silent),
            &jellyfin,
            true,
        ),
        None,
    )
    .await
    .expect("append");

    let sent = mpv.await.expect("fake mpv");
    let sent: Vec<serde_json::Value> = sent
        .iter()
        .map(|line| serde_json::from_str(line).expect("json"))
        .collect();

    assert_eq!(
        sent[0]["command"],
        serde_json::json!([
            "loadfile",
            "http://s/1",
            "insert-at",
            0,
            {
                "force-media-title": "Andor - S01E01",
                "start": "0",
                "aid": "auto",
                "sid": "auto",
                "hr-seek-demuxer-offset": "0"
            }
        ]),
        "episodes before the chosen one have to keep their order"
    );
    assert_eq!(
        sent[1]["command"],
        serde_json::json!([
            "loadfile",
            "http://s/2",
            "append",
            -1,
            {
                "force-media-title": "Andor - S01E02",
                "start": "61.5",
                "aid": "1",
                "sid": "2",
                "hr-seek-demuxer-offset": "0"
            }
        ]),
        "a part-watched episode resumes where it was left"
    );
    assert_eq!(sent[2]["command"][2], "append");
    assert_eq!(
        sent[2]["command"][4]["sid"], "no",
        "an item with no subtitle chosen in Plex plays without subtitles"
    );
    assert_eq!(
        sent[2]["command"][4]["http-header-fields-append"], jellyfin[0],
        "a header one file needs is added for that file, whole"
    );
    assert_eq!(
        sent[2]["command"][4]["hr-seek-demuxer-offset"], "6",
        "a conversion is read from ahead of where it is sent, whatever the file before it was"
    );
    assert_eq!(
        sent[2]["command"][4]["start"], "0",
        "an unwatched episode says so, rather than inheriting the resume point that          --start put on mpv's command line for the first one"
    );
}

#[tokio::test]
async fn the_event_stream_ends_when_mpv_hangs_up() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = socket_path(dir.path());
    let listener = UnixListener::bind(&socket).expect("bind");

    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        drop(stream);
    });

    let mut ipc = Ipc::connect(&socket).await.expect("connect");
    assert_eq!(ipc.next().await.expect("read"), None);
}

#[tokio::test]
async fn connecting_waits_for_mpv_to_create_its_socket() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = socket_path(dir.path());

    let late = socket.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let listener = UnixListener::bind(&late).expect("bind");
        let (stream, _) = listener.accept().await.expect("accept");
        fake_mpv(stream, 0, &[r#"{"event":"seek"}"#]).await;
    });

    let mut ipc = Ipc::connect(&socket).await.expect("connect should retry");
    assert_eq!(ipc.next().await.expect("read"), Some(Event::Seek));
}

#[tokio::test]
async fn a_socket_that_never_appears_is_an_error_not_a_hang() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = socket_path(dir.path());

    let result = tokio::time::timeout(Duration::from_secs(30), Ipc::connect(&socket)).await;

    let error = result
        .expect("connect should give up on its own")
        .err()
        .expect("there is no socket");
    assert!(format!("{error:#}").contains("IPC socket"), "{error:#}");
}

fn player(binary: &str) -> shelfmpv::mpv::Settings {
    shelfmpv::mpv::Settings {
        binary: binary.into(),
        args: Vec::new(),
    }
}

#[tokio::test]
async fn a_player_that_dies_at_once_fails_instead_of_waiting_for_a_socket() {
    let spawned = tokio::time::timeout(
        Duration::from_secs(5),
        Mpv::spawn(
            &player("false"),
            Open {
                headers: &["X-Plex-Token: SECRET".to_string()],
                sidecar: None,
                url: "http://server/file.mkv",
                title: "Stalker",
                start_secs: 0.0,
                tracks: None,
                kind: Kind::Video,
                converted: false,
            },
        ),
    )
    .await;

    let error = spawned
        .expect("spawn should not wait out the connect timeout")
        .err()
        .expect("a player that exits is a failure");
    assert!(
        format!("{error:#}").contains("exited before it was ready"),
        "{error:#}"
    );
}

#[tokio::test]
async fn a_missing_player_says_so() {
    let spawned = Mpv::spawn(
        &player("shelfmpv-no-such-player"),
        Open {
            headers: &["X-Plex-Token: SECRET".to_string()],
            sidecar: None,
            url: "http://server/file.mkv",
            title: "Stalker",
            start_secs: 0.0,
            tracks: None,
            kind: Kind::Video,
            converted: false,
        },
    )
    .await;

    let error = spawned.err().expect("there is no such binary");
    assert!(
        format!("{error:#}").contains("is it installed?"),
        "{error:#}"
    );
}

fn test_server(base: String) -> Server {
    Server::new(
        Http::new("test-client").expect("client builds"),
        base,
        "SERVER_TOKEN".into(),
        Some("test-machine".into()),
    )
}

#[tokio::test]
async fn a_progress_ping_carries_everything_plex_needs_to_resume() {
    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/:/timeline"))
        .and(query_param("ratingKey", "901"))
        .and(query_param("key", "/library/metadata/901"))
        .and(query_param("identifier", "com.plexapp.plugins.library"))
        .and(query_param("state", "playing"))
        .and(query_param("time", "120500"))
        .and(query_param("duration", "9660000"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&stub)
        .await;

    let server = test_server(stub.uri());
    let item = Playing::new("901".into(), "/library/metadata/901".into());

    server
        .report(
            &item,
            Report {
                state: State::Playing,
                time_ms: 120_500,
                duration_ms: 9_660_000,
            },
        )
        .await
        .expect("post");

    let requests = stub.received_requests().await.expect("recorded");
    let session = requests[0]
        .headers
        .get("x-plex-session-identifier")
        .expect("sessions must be identified");
    assert_eq!(session.to_str().expect("ascii"), item.session_id);
    assert!(requests[0].headers.contains_key("x-plex-token"));
}

/// Where the play ended, which is what Plex resumes from. It is not what makes a play
/// count as watched: a real server was seen not to count one reported stopped a fifth of
/// a second from the end, so a file played out is scrobbled as well.
#[tokio::test]
async fn the_stopped_ping_says_where_the_play_ended() {
    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/:/timeline"))
        .and(query_param("state", "stopped"))
        .and(query_param("time", "9000000"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&stub)
        .await;

    test_server(stub.uri())
        .report(
            &Playing::new("901".into(), "/library/metadata/901".into()),
            Report {
                state: State::Stopped,
                time_ms: 9_000_000,
                duration_ms: 9_660_000,
            },
        )
        .await
        .expect("post");
}

#[tokio::test]
async fn a_rejected_ping_is_reported_rather_than_swallowed() {
    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/:/timeline"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&stub)
        .await;

    let error = test_server(stub.uri())
        .report(
            &Playing::new("901".into(), "/library/metadata/901".into()),
            Report {
                state: State::Playing,
                time_ms: 0,
                duration_ms: 1,
            },
        )
        .await
        .expect_err("401 is a failure");

    assert!(format!("{error:#}").contains("401"), "{error:#}");
}

#[tokio::test]
async fn scrobbling_marks_watched_and_unwatched_on_different_endpoints() {
    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/:/scrobble"))
        .and(query_param("key", "901"))
        .and(query_param("identifier", "com.plexapp.plugins.library"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&stub)
        .await;
    Mock::given(method("GET"))
        .and(path("/:/unscrobble"))
        .and(query_param("key", "901"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&stub)
        .await;

    let server = test_server(stub.uri());
    server.mark("901", true).await.expect("watched");
    server.mark("901", false).await.expect("unwatched");
}

/// Pressing `w` and quitting immediately is the natural way to use the key, and the
/// scrobble is fire-and-forget - so the exit path has to wait for it or the request
/// dies with the runtime and Plex never hears about it.
#[tokio::test]
async fn quitting_right_after_w_still_marks_the_item_watched() {
    use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use shelfmpv::app::App;
    use shelfmpv::event::{Load, Msg};

    fn page(json: &str) -> shelfmpv::media::PageItems {
        shelfmpv::plex::page(json).expect("fixture parses")
    }

    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/:/scrobble"))
        .and(query_param("key", "77"))
        .and(query_param("identifier", "com.plexapp.plugins.library"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&stub)
        .await;

    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let mut app = App::new(test_server(stub.uri()).into(), tx);
    app.handle(Msg::Loaded(Box::new(Load::ContinueWatching(page(
        r#"{"MediaContainer":{"Metadata":[
                {"type":"movie","title":"Stalker","ratingKey":"77","duration":100,"viewOffset":50}
            ]}}"#,
    )))));

    app.handle(Msg::Input(Event::Key(KeyEvent::new(
        KeyCode::Char('w'),
        KeyModifiers::NONE,
    ))));
    app.shutdown().await;

    // `expect(1)` above is asserted when the stub drops, but check it here so the
    // failure names this test rather than a panic in the harness. Counted by path rather
    // than in total: selecting a row also asks the server to describe it, and that is
    // nothing to do with whether shutdown waited.
    let scrobbles = stub
        .received_requests()
        .await
        .expect("recorded")
        .iter()
        .filter(|request| request.url.path() == "/:/scrobble")
        .count();
    assert_eq!(scrobbles, 1, "shutdown should have waited for the scrobble");
}
