//! End-to-end: the real binary, in a real pty, against a stub Plex. No network, no
//! credentials, no assumptions about the machine it runs on.

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, PtySize};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const READY: Duration = Duration::from_secs(20);
const ROWS: u16 = 30;
const COLS: u16 = 100;

/// A running plexmpv, with its pty fed through a terminal emulator. ratatui only
/// redraws the cells that changed, so the raw byte stream is not readable on its own -
/// the emulator is what turns it back into a screen.
struct Session {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    writer: Box<dyn Write + Send>,
    screen: Arc<Mutex<vt100::Parser>>,
    _pair: portable_pty::PtyPair,
}

impl Session {
    fn start(config: &std::path::Path, plex_tv: &str) -> Self {
        let pair = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: ROWS,
                cols: COLS,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");

        let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_plexmpv"));
        command.env("PLEXMPV_CONFIG", config);
        command.env("PLEXMPV_PLEX_TV", plex_tv);
        command.env("TERM", "xterm-256color");
        // Keep the run hermetic even if the developer has these set. `false` exits at
        // once, so a test can press play without a video window appearing.
        command.env("PLEXMPV_LOG", "off");
        command.env("PLEXMPV_MPV", "false");
        // Nothing answers the graphics query on this pty, so the probe would sit there
        // swallowing the keystrokes the test is trying to send.
        command.env("PLEXMPV_POSTERS", "0");
        command.cwd(config.parent().expect("config has a parent"));

        let child = pair.slave.spawn_command(command).expect("spawn plexmpv");
        let mut reader = pair.master.try_clone_reader().expect("clone reader");
        let writer = pair.master.take_writer().expect("take writer");

        let screen = Arc::new(Mutex::new(vt100::Parser::new(ROWS, COLS, 0)));
        let sink = Arc::clone(&screen);
        std::thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buffer) {
                if n == 0 {
                    break;
                }
                sink.lock().unwrap().process(&buffer[..n]);
            }
        });

        Self {
            child,
            writer,
            screen,
            _pair: pair,
        }
    }

    /// What is on the screen right now.
    fn output(&self) -> String {
        self.screen.lock().unwrap().screen().contents()
    }

    /// Wait until `needle` is on screen, and hand back the screen it appeared on.
    fn wait_for(&mut self, needle: &str) -> String {
        let deadline = Instant::now() + READY;
        while Instant::now() < deadline {
            let seen = self.output();
            if seen.contains(needle) {
                return seen;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!(
            "timed out waiting for {needle:?}\n--- screen ---\n{}",
            self.output()
        );
    }

    fn send(&mut self, keys: &str) {
        self.writer.write_all(keys.as_bytes()).expect("write keys");
        self.writer.flush().expect("flush keys");
    }

    /// Home's rows are fetched independently and land in any order, so waiting on one of
    /// them says nothing about the others.
    fn wait_for_all(&mut self, needles: &[&str]) -> String {
        let deadline = Instant::now() + READY;
        while Instant::now() < deadline {
            let seen = self.output();
            if needles.iter().all(|needle| seen.contains(needle)) {
                return seen;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let seen = self.output();
        let missing: Vec<&&str> = needles
            .iter()
            .filter(|needle| !seen.contains(**needle))
            .collect();
        panic!("timed out waiting for {missing:?}\n--- screen ---\n{seen}");
    }

    fn wait_for_exit(&mut self) -> u32 {
        let deadline = Instant::now() + READY;
        while Instant::now() < deadline {
            if let Some(status) = self.child.try_wait().expect("try_wait") {
                return status.exit_code();
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("plexmpv did not exit\n--- screen ---\n{}", self.output());
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn json(value: serde_json::Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(value)
}

/// A stub that answers both plex.tv and library requests.
async fn fake_plex() -> MockServer {
    let stub = MockServer::start().await;
    let uri = stub.uri();

    Mock::given(method("GET"))
        .and(path("/api/v2/resources"))
        .respond_with(json(serde_json::json!([{
            "name": "stubbed",
            "clientIdentifier": "SERVER-1",
            "provides": "server",
            "accessToken": "SERVER_TOKEN",
            "owned": true,
            "connections": [
                { "uri": uri, "protocol": "http", "local": true, "relay": false, "IPv6": false }
            ]
        }])))
        .mount(&stub)
        .await;

    Mock::given(method("GET"))
        .and(path("/identity"))
        .respond_with(json(
            serde_json::json!({ "MediaContainer": { "machineIdentifier": "SERVER-1" } }),
        ))
        .mount(&stub)
        .await;

    Mock::given(method("GET"))
        .and(path("/hubs/continueWatching/items"))
        .respond_with(json(
            serde_json::json!({ "MediaContainer": { "size": 1, "Metadata": [{
                "ratingKey": "900",
                "type": "episode",
                "title": "Reckoning",
                "grandparentTitle": "Andor",
                "parentIndex": 1,
                "index": 4,
                "duration": 2_700_000,
                "viewOffset": 1_350_000,
                "key": "/library/metadata/900",
                "Media": [{ "Part": [{ "key": "/library/parts/9/file.mkv" }] }]
            }]}}),
        ))
        .mount(&stub)
        .await;

    Mock::given(method("GET"))
        .and(path("/library/recentlyAdded"))
        .respond_with(json(
            serde_json::json!({ "MediaContainer": { "size": 1, "Metadata": [{
                "ratingKey": "901", "type": "movie", "title": "Stalker", "year": 1979
            }]}}),
        ))
        .mount(&stub)
        .await;

    Mock::given(method("GET"))
        .and(path("/library/sections"))
        .respond_with(json(
            serde_json::json!({ "MediaContainer": { "size": 2, "Directory": [
                { "key": "1", "title": "Movies", "type": "movie" },
                { "key": "2", "title": "TV Shows", "type": "show" }
            ]}}),
        ))
        .mount(&stub)
        .await;

    Mock::given(method("GET"))
        .and(path("/hubs/sections/2"))
        .respond_with(json(serde_json::json!({ "MediaContainer": { "Hub": [
            { "title": "Recently Added in TV Shows", "type": "show", "size": 1,
              "Metadata": [{
                  "ratingKey": "500", "type": "show", "title": "Andor",
                  "year": 2022, "leafCount": 12, "viewedLeafCount": 12
              }]},
            { "title": "Nothing Here", "type": "show", "size": 0 }
        ]}})))
        .mount(&stub)
        .await;

    Mock::given(method("GET"))
        .and(path("/library/sections/2/all"))
        .respond_with(json(
            serde_json::json!({ "MediaContainer": { "size": 1, "totalSize": 1,
            "Metadata": [{
                "ratingKey": "500", "type": "show", "title": "Andor",
                "year": 2022, "leafCount": 12, "viewedLeafCount": 12
            }]}}),
        ))
        .mount(&stub)
        .await;

    Mock::given(method("GET"))
        .and(path("/library/metadata/500/children"))
        .respond_with(json(serde_json::json!({ "MediaContainer": { "size": 2, "Metadata": [
            { "ratingKey": "501", "type": "season", "title": "Season 1", "parentTitle": "Andor" },
            { "ratingKey": "502", "type": "season", "title": "Season 2", "parentTitle": "Andor" }
        ]}})))
        .mount(&stub)
        .await;

    Mock::given(method("GET"))
        .and(path("/hubs/search"))
        .and(query_param("query", "stalker"))
        .respond_with(json(serde_json::json!({ "MediaContainer": { "Hub": [
            { "title": "Movies", "Metadata": [
                { "ratingKey": "901", "type": "movie", "title": "Stalker", "year": 1979 }
            ]}
        ]}})))
        .mount(&stub)
        .await;

    stub
}

fn signed_in_config(dir: &std::path::Path) -> std::path::PathBuf {
    let path = dir.join("config.json");
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(&serde_json::json!({
            "client_id": "e2e-client",
            "token": "ACCOUNT_TOKEN",
            "server_id": "SERVER-1"
        }))
        .expect("serialise config"),
    )
    .expect("write config");
    path
}

#[tokio::test(flavor = "multi_thread")]
async fn browse_drill_down_search_and_quit() {
    let stub = fake_plex().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let config = signed_in_config(dir.path());

    let mut session = Session::start(&config, &stub.uri());

    let home = session.wait_for_all(&["CONTINUE WATCHING", "RECENTLY ADDED", "LIBRARIES"]);
    assert!(home.contains("Andor - s01e04 - Reckoning"), "{home}");
    assert!(home.contains("50%"), "resume progress should show: {home}");

    // Four rows down from Continue Watching lands on TV Shows, skipping headers.
    session.send("jjjj\r");
    let library = session.wait_for("plexmpv › TV Shows");
    assert!(library.contains("Andor"), "{library}");
    assert!(
        library.contains("RECENTLY ADDED IN TV SHOWS"),
        "the library should lead with the server's shelves: {library}"
    );
    assert!(
        library.contains("ALL TV SHOWS"),
        "the full list should follow the shelves: {library}"
    );
    assert!(
        !library.contains("NOTHING HERE"),
        "an empty shelf should be dropped: {library}"
    );

    session.send("\r");
    let show = session.wait_for("Season 2");
    assert!(show.contains("plexmpv › TV Shows › Andor"), "{show}");
    assert!(show.contains("Season 1"), "{show}");

    // Escape pops back to the library, where the detail pane describes the show again.
    session.send("\x1b");
    let back = session.wait_for("12/12 watched");
    assert!(back.contains("plexmpv › TV Shows"), "{back}");

    // '?' overlays the keybinds, and the next keypress clears it.
    session.send("?");
    let help = session.wait_for("filter the rows on screen");
    assert!(help.contains("search the whole library"), "{help}");
    session.send(" ");

    // '/' filters what is already on screen and never reaches the server.
    session.send("/zzz");
    let filtered = session.wait_for("/zzz");
    assert!(
        !filtered.contains("Andor"),
        "nothing matches, so the list should be empty: {filtered}"
    );

    session.send("\x1b");
    let restored = session.wait_for("ALL TV SHOWS");
    assert!(restored.contains("Andor"), "{restored}");

    // 'f' is the one that asks the server, and it leaves the library behind.
    let results = {
        session.send("fstalker\r");
        session.wait_for("Stalker (1979)")
    };
    assert!(results.contains("MOVIES"), "{results}");

    session.send("q");
    assert_eq!(session.wait_for_exit(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_player_that_will_not_start_is_reported_without_taking_the_ui_down() {
    let stub = fake_plex().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let config = signed_in_config(dir.path());

    let mut session = Session::start(&config, &stub.uri());
    session.wait_for("Andor - s01e04 - Reckoning");

    session.send("\r");
    let failed = session.wait_for("mpv exited");
    assert!(
        failed.contains("CONTINUE WATCHING"),
        "the browser should still be usable: {failed}"
    );

    // Still responsive afterwards.
    session.send("j");
    session.send("q");
    assert_eq!(session.wait_for_exit(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_server_fails_before_the_ui_starts() {
    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/resources"))
        .respond_with(json(serde_json::json!([])))
        .mount(&stub)
        .await;

    let dir = tempfile::tempdir().expect("tempdir");
    let config = signed_in_config(dir.path());

    let mut session = Session::start(&config, &stub.uri());
    let code = session.wait_for_exit();

    assert_ne!(code, 0, "a missing server should be a failure");
    assert!(
        session.output().contains("SERVER-1"),
        "the error should name the server: {}",
        session.output()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_signed_out_config_says_how_to_sign_in() {
    let stub = MockServer::start().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.json");
    std::fs::write(
        &path,
        br#"{"client_id":"e2e-client","token":null,"server_id":null}"#,
    )
    .expect("write config");

    let mut session = Session::start(&path, &stub.uri());
    assert_ne!(session.wait_for_exit(), 0);
    assert!(
        session.output().contains("plexmpv login"),
        "{}",
        session.output()
    );
}
