use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, PtySize};
use wiremock::matchers::{method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

const READY: Duration = Duration::from_secs(20);
const ROWS: u16 = 30;
const COLS: u16 = 100;

struct Session {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    writer: Box<dyn Write + Send>,
    screen: Arc<Mutex<vt100::Parser>>,
    reader: Option<std::thread::JoinHandle<()>>,
    _master: Box<dyn portable_pty::MasterPty + Send>,
}

impl Session {
    fn start(state: &std::path::Path, plex_tv: &str) -> Self {
        Self::start_with(state, plex_tv, &[])
    }

    fn start_with(state: &std::path::Path, plex_tv: &str, extra: &[&str]) -> Self {
        let pair = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: ROWS,
                cols: COLS,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open pty");

        let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_shelfmpv"));
        command.args(extra);
        command.env("SHELFMPV_CONFIG", state.with_file_name("config.json"));
        command.env("SHELFMPV_STATE", state);
        command.env("SHELFMPV_PLEX_TV", plex_tv);
        command.env("TERM", "xterm-256color");
        command.env("SHELFMPV_LOG", "off");
        command.env("SHELFMPV_LOG_FILE", "off");
        command.env("SHELFMPV_MPV", "false");
        // Nothing answers a graphics query on this pty: the probe would sit there
        // swallowing the keystrokes the test sends.
        command.env("SHELFMPV_POSTERS", "0");
        command.cwd(state.parent().expect("state has a parent"));

        let child = pair.slave.spawn_command(command).expect("spawn shelfmpv");
        let mut reader = pair.master.try_clone_reader().expect("clone reader");
        let writer = pair.master.take_writer().expect("take writer");

        // The child inherits its own slave handle: ours has to go or the read side never ends.
        drop(pair.slave);

        let screen = Arc::new(Mutex::new(vt100::Parser::new(ROWS, COLS, 0)));
        let sink = Arc::clone(&screen);
        let pump = std::thread::spawn(move || {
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
            reader: Some(pump),
            _master: pair.master,
        }
    }

    fn output(&self) -> String {
        self.screen.lock().unwrap().screen().contents()
    }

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

    /// A frame arrives in pieces, so what it removes can still be there when it shows something.
    fn wait_until_gone(&mut self, needles: &[&str]) {
        let deadline = Instant::now() + READY;
        while needles.iter().any(|needle| self.output().contains(needle)) {
            let seen = self.output();
            assert!(Instant::now() < deadline, "{needles:?} stayed in\n{seen}");
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn send(&mut self, keys: &str) {
        self.writer.write_all(keys.as_bytes()).expect("write keys");
        self.writer.flush().expect("flush keys");
    }

    fn click(&mut self, button: u8, column: u16, row: u16) {
        self.send(&format!(
            "\x1b[<{button};{column};{row}M\x1b[<{button};{column};{row}m"
        ));
    }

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

    // Exit does not mean the pty was read to the end: the last output may still be
    // in flight on the reading thread, so wait for it before anyone reads the screen.
    fn drain(&mut self) {
        let Some(pump) = self.reader.take() else {
            return;
        };
        let deadline = Instant::now() + READY;
        while !pump.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        if pump.is_finished() {
            let _ = pump.join();
        }
    }

    fn wait_for_exit(&mut self) -> u32 {
        let deadline = Instant::now() + READY;
        while Instant::now() < deadline {
            if let Some(status) = self.child.try_wait().expect("try_wait") {
                self.drain();
                return status.exit_code();
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("shelfmpv did not exit\n--- screen ---\n{}", self.output());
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
        .and(path("/hubs/continueWatching"))
        .respond_with(json(
            serde_json::json!({ "MediaContainer": { "size": 1, "Hub": [{
                "hubIdentifier": "home.continue",
                "title": "Continue Watching",
                "type": "mixed",
                "Metadata": [{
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
            }]}]}}),
        ))
        .mount(&stub)
        .await;

    let recently_added = serde_json::json!({
        "title": "Recently Added", "hubIdentifier": "movie.recentlyadded.1",
        "context": "hub.movie.recentlyadded",
        "key": "/library/sections/1/all?sort=addedAt:desc",
        "size": 1,
        "Metadata": [{
            "ratingKey": "901", "type": "movie", "title": "Stalker", "year": 1979,
            "librarySectionID": 1
        }]
    });
    Mock::given(method("GET"))
        .and(path("/hubs/promoted"))
        .and(query_param_is_missing("contentDirectoryID"))
        .respond_with(json(
            serde_json::json!({ "MediaContainer": { "size": 2, "Hub": [
                {
                    "title": "Continue Watching", "hubIdentifier": "home.continue",
                    "context": "hub.home.continue", "size": 0
                },
                recently_added,
            ]}}),
        ))
        .mount(&stub)
        .await;
    for (library, hubs) in [("1", vec![recently_added]), ("2", Vec::new())] {
        Mock::given(method("GET"))
            .and(path("/hubs/promoted"))
            .and(query_param("contentDirectoryID", library))
            .respond_with(json(
                serde_json::json!({ "MediaContainer": { "Hub": hubs } }),
            ))
            .mount(&stub)
            .await;
    }

    Mock::given(method("GET"))
        .and(path("/library/sections/all"))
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
        .and(path("/library/metadata/901"))
        .respond_with(json(
            serde_json::json!({ "MediaContainer": { "size": 1, "Metadata": [{
                "ratingKey": "901",
                "type": "movie",
                "title": "Stalker",
                "year": 1979,
                "duration": 9_540_000,
                "key": "/library/metadata/901",
                "Media": [{ "Part": [{ "id": 9001, "key": "/library/parts/901/file.mkv" }] }]
            }]}}),
        ))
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

fn signed_in_state(dir: &std::path::Path) -> std::path::PathBuf {
    let path = dir.join("state.json");
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(&serde_json::json!({
            "client_id": "e2e-client",
            "plex": { "token": "ACCOUNT_TOKEN", "server_id": "SERVER-1" }
        }))
        .expect("serialise state"),
    )
    .expect("write state");
    path
}

#[tokio::test(flavor = "multi_thread")]
async fn browse_drill_down_search_and_quit() {
    let stub = fake_plex().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let state = signed_in_state(dir.path());

    let mut session = Session::start(&state, &stub.uri());

    let home = session.wait_for_all(&["CONTINUE WATCHING", "RECENTLY ADDED", "LIBRARIES"]);
    assert!(home.contains("Andor - S01E04 - Reckoning"), "{home}");
    assert!(home.contains("50%"), "resume progress should show: {home}");

    session.send("jjjj\r");
    let library = session.wait_for("shelfmpv › TV Shows");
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
    assert!(show.contains("shelfmpv › TV Shows › Andor"), "{show}");
    assert!(show.contains("Season 1"), "{show}");

    session.send("\x1b");
    let back = session.wait_for("12/12 watched");
    assert!(back.contains("shelfmpv › TV Shows"), "{back}");

    session.send("?");
    let help = session.wait_for("filter the rows on screen");
    assert!(help.contains("search the whole library"), "{help}");
    session.send(" ");

    session.send("/zzz");
    let filtered = session.wait_for("/zzz");
    assert!(
        !filtered.contains("Andor"),
        "nothing matches, so the list should be empty: {filtered}"
    );

    session.send("\x1b");
    let restored = session.wait_for("ALL TV SHOWS");
    assert!(restored.contains("Andor"), "{restored}");

    let results = {
        session.send("fstalker\r");
        session.wait_for("Stalker (1979)")
    };
    assert!(results.contains("MOVIES"), "{results}");

    session.send("q");
    assert_eq!(session.wait_for_exit(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_opens_the_row_it_landed_on_and_the_right_button_backs_out() {
    let stub = fake_plex().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let state = signed_in_state(dir.path());

    let mut session = Session::start(&state, &stub.uri());
    let home = session.wait_for_all(&["CONTINUE WATCHING", "RECENTLY ADDED", "LIBRARIES"]);

    let row = home
        .lines()
        .position(|line| line.contains("TV Shows"))
        .expect("home lists the libraries") as u16
        + 1;

    session.click(0, 10, row);
    session.click(0, 10, row);
    let library = session.wait_for("shelfmpv › TV Shows");
    assert!(library.contains("ALL TV SHOWS"), "{library}");

    session.click(2, 10, row);
    let back = session.wait_for_all(&["CONTINUE WATCHING", "LIBRARIES"]);
    assert!(
        !back.contains("shelfmpv › TV Shows"),
        "the right button should have backed out: {back}"
    );

    session.click(0, 10, row);
    session.click(0, 10, row);
    session.wait_for("ALL TV SHOWS");
    session.send("\r");
    let show = session.wait_for("shelfmpv › TV Shows › Andor");
    let crumb = show
        .lines()
        .next()
        .expect("the header is the first line")
        .find("shelfmpv")
        .expect("home is named first") as u16
        + 1;

    session.click(0, crumb, 1);
    let unwound = session.wait_for_all(&["CONTINUE WATCHING", "LIBRARIES"]);
    assert!(
        !unwound.contains("› Andor") && !unwound.contains("› TV Shows"),
        "one click on home should have unwound both screens: {unwound}"
    );

    session.send("q");
    assert_eq!(session.wait_for_exit(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_player_that_will_not_start_is_reported_without_taking_the_ui_down() {
    let stub = fake_plex().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let state = signed_in_state(dir.path());

    let mut session = Session::start(&state, &stub.uri());
    session.wait_for("Andor - S01E04 - Reckoning");

    session.send("\r");
    let failed = session.wait_for("mpv exited");
    assert!(
        failed.contains("CONTINUE WATCHING"),
        "the browser should still be usable: {failed}"
    );

    session.send("j");
    session.send("q");
    assert_eq!(session.wait_for_exit(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chatty_run_writes_its_logs_to_a_file_and_not_over_the_screen() {
    let stub = fake_plex().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let state = signed_in_state(dir.path());
    let logs = dir.path().join("shelfmpv.log");

    let mut session = Session::start_with(
        &state,
        &stub.uri(),
        &[
            "--log",
            "shelfmpv=debug",
            "--log-file",
            logs.to_str().expect("a printable path"),
        ],
    );
    let screen = session.wait_for("Andor - S01E04 - Reckoning");

    let written = wait_for_file(&logs);
    assert!(
        written.contains("shelfmpv::"),
        "the logs went somewhere, and it is this file: {written}"
    );
    assert!(
        !screen.contains("DEBUG") && !screen.contains("shelfmpv::"),
        "and not onto the screen: {screen}"
    );

    session.send("L");
    let pane = session.wait_for("logs");
    assert!(
        pane.contains(&logs.display().to_string()),
        "the pane says where the file is: {pane}"
    );

    session.send("L");
    session.send("q");
    assert_eq!(session.wait_for_exit(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_browser_stops_cleanly_on_sigterm() {
    let stub = fake_plex().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let state = signed_in_state(dir.path());

    let mut session = Session::start(&state, &stub.uri());
    session.wait_for("Andor - S01E04 - Reckoning");

    let pid = session.child.process_id().expect("the browser has a pid");
    let sent = std::process::Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .expect("send SIGTERM");
    assert!(sent.success());

    assert_eq!(session.wait_for_exit(), 0, "SIGTERM was not a clean stop");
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
    let state = signed_in_state(dir.path());

    let mut session = Session::start(&state, &stub.uri());
    let code = session.wait_for_exit();

    assert_ne!(code, 0, "a missing server should be a failure");
    assert!(
        session.output().contains("SERVER-1"),
        "the error should name the server: {}",
        session.output()
    );
}

/// A second server, to go with the one of `fake_plex`.
async fn away() -> MockServer {
    let away = MockServer::start().await;
    for (at, body) in [
        (
            "/identity",
            serde_json::json!({ "machineIdentifier": "SERVER-0" }),
        ),
        (
            "/library/sections/all",
            serde_json::json!({ "Directory": [{ "key": "1", "title": "Films", "type": "movie" }] }),
        ),
    ] {
        Mock::given(path(at))
            .respond_with(json(serde_json::json!({ "MediaContainer": body })))
            .mount(&away)
            .await;
    }
    away
}

async fn list_beside(stub: &MockServer, away: &str, priority: u8) {
    let server = |name: &str, id: &str, uri: &str| {
        serde_json::json!({
            "name": name, "clientIdentifier": id, "provides": "server",
            "accessToken": "SERVER_TOKEN", "owned": true,
            "connections": [{ "uri": uri, "protocol": "http" }]
        })
    };
    Mock::given(path("/api/v2/resources"))
        .respond_with(json(serde_json::json!([
            server("away", "SERVER-0", away),
            server("stubbed", "SERVER-1", &stub.uri()),
        ])))
        .with_priority(priority)
        .mount(stub)
        .await;
}

fn all_plex_state(dir: &std::path::Path) -> std::path::PathBuf {
    let path = dir.join("state.json");
    let state = serde_json::json!({
        "client_id": "e2e-client",
        "server": { "kind": "plex" },
        "plex": { "token": "ACCOUNT_TOKEN", "server_id": "SERVER-0", "all_servers": true }
    });
    std::fs::write(&path, state.to_string()).expect("write state");
    path
}

#[tokio::test(flavor = "multi_thread")]
async fn all_plex_servers_open_on_the_first_answer() {
    let (stub, away) = (fake_plex().await, away().await);
    let gate = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let held = format!("http://{}", gate.local_addr().unwrap());
    list_beside(&stub, &held, 1).await;
    let dir = tempfile::tempdir().expect("tempdir");

    let mut session = Session::start(&all_plex_state(dir.path()), &stub.uri());
    session.wait_for("TV Shows");

    // Had the start waited, the probe would have given up by now and it could not join.
    let address = *away.address();
    tokio::spawn(async move {
        while let Ok((mut client, _)) = gate.accept().await {
            tokio::spawn(async move {
                let mut server = tokio::net::TcpStream::connect(address).await?;
                tokio::io::copy_bidirectional(&mut client, &mut server).await
            });
        }
    });
    session.wait_for_all(&["Movies · stubbed", "Films · away"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn all_plex_servers_open_without_the_primary_and_can_be_left_and_chosen_again() {
    let stub = fake_plex().await;
    list_beside(&stub, "http://127.0.0.1:1", 2).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let state = all_plex_state(dir.path());
    let plex = || -> serde_json::Value {
        let saved = std::fs::read(&state).expect("read state");
        serde_json::from_slice::<serde_json::Value>(&saved).expect("state parses")["plex"].clone()
    };

    let mut session = Session::start(&state, &stub.uri());
    session.wait_for_all(&[
        "all servers (plex)",
        "Movies · stubbed",
        "could not reach away",
    ]);
    let order: Vec<_> = (plex()["servers"].as_array().expect("saved").iter())
        .map(|server| server["name"].clone())
        .collect();
    assert_eq!(order, ["stubbed", "away"]);

    session.send("\t");
    session.wait_for_all(&["* All Plex servers", "  stubbed  (plex)"]);
    session.send("G\r");
    session.wait_for_all(&["  stubbed (plex)", "LIBRARIES"]);
    assert_eq!(plex()["server_id"], "SERVER-1");
    assert!(plex()["all_servers"].is_null());

    session.send("\t");
    session.wait_for_all(&["  All Plex servers", "* stubbed"]);
    session.send("g\r");
    session.wait_for_all(&[
        "all servers (plex)",
        "Movies · stubbed",
        "could not reach away",
    ]);
    assert_eq!(plex()["server_id"], "SERVER-1");
    assert_eq!(plex()["all_servers"], true);

    let back = away().await;
    list_beside(&stub, &back.uri(), 1).await;
    let ours = std::fs::read_to_string(&state).expect("read state");
    std::fs::write(&state, ours.replace("ACCOUNT_TOKEN", "SOMEONE_ELSE")).expect("write state");
    session.send("r");
    session.wait_for("the plex.tv sign-in has changed");
    let asked = stub.received_requests().await.expect("recorded");
    let theirs = |token: &reqwest::header::HeaderValue| token == "SOMEONE_ELSE";
    assert!(!asked
        .iter()
        .any(|request| request.headers.get("X-Plex-Token").is_some_and(theirs)));

    std::fs::write(&state, ours).expect("write state");
    session.send("r");
    session.wait_for("Films · away");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unpinned_library_is_off_home_at_the_next_start_too() {
    let stub = fake_plex().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let state = signed_in_state(dir.path());

    let mut session = Session::start(&state, &stub.uri());
    session.wait_for_all(&["CONTINUE WATCHING", "Stalker", "Movies", "TV Shows"]);
    session.send("jjjp");
    session.wait_for("MORE LIBRARIES");
    session.wait_until_gone(&["Movies", "Stalker"]);
    session.send("q");
    assert_eq!(session.wait_for_exit(), 0);

    for all_servers in [false, true] {
        let saved = std::fs::read(&state).expect("read state");
        let mut saved: serde_json::Value = serde_json::from_slice(&saved).expect("state parses");
        saved["plex"]["all_servers"] = all_servers.into();
        std::fs::write(&state, saved.to_string()).expect("write state");
        let mut session = Session::start(&state, &stub.uri());
        let home = session.wait_for_all(&["CONTINUE WATCHING", "TV Shows", "MORE LIBRARIES"]);
        assert!(!home.contains("Movies"), "{home}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_signed_out_state_says_how_to_sign_in() {
    let stub = MockServer::start().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state.json");
    std::fs::write(&path, br#"{"client_id":"e2e-client"}"#).expect("write state");

    let mut session = Session::start(&path, &stub.uri());
    assert_ne!(session.wait_for_exit(), 0);
    assert!(
        session.output().contains("shelfmpv login"),
        "{}",
        session.output()
    );
}

#[cfg(unix)]
fn recording_player(dir: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;

    let record = dir.join("argv");
    let script = dir.join("fake-mpv");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\nexit 1\n",
            record.display()
        ),
    )
    .expect("write the stand-in player");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .expect("make it runnable");
    (script, record)
}

#[cfg(unix)]
fn wait_for_line(path: &std::path::Path, needle: &str) -> String {
    let deadline = Instant::now() + READY;
    while Instant::now() < deadline {
        if let Ok(contents) = std::fs::read_to_string(path) {
            if let Some(line) = contents.lines().find(|line| line.contains(needle)) {
                return line.to_string();
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let seen = std::fs::read_to_string(path).unwrap_or_default();
    panic!("never saw {needle:?}, only:\n{seen}");
}

fn wait_for_file(path: &std::path::Path) -> String {
    let deadline = Instant::now() + READY;
    while Instant::now() < deadline {
        if let Ok(contents) = std::fs::read_to_string(path) {
            if !contents.is_empty() {
                return contents;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("the player was never launched");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn the_player_and_its_arguments_come_from_the_command_line() {
    let stub = fake_plex().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let state = signed_in_state(dir.path());
    let (player, record) = recording_player(dir.path());

    let mut session = Session::start_with(
        &state,
        &stub.uri(),
        &[
            "--mpv",
            player.to_str().expect("path is utf8"),
            "--mpv-arg",
            "--vo=null",
        ],
    );
    session.wait_for("CONTINUE WATCHING");
    session.send("\r");

    let argv: Vec<String> = wait_for_file(&record).lines().map(String::from).collect();

    assert!(
        argv.iter().any(|a| a == "--vo=null"),
        "the extra argument should reach mpv: {argv:?}"
    );
    assert!(
        argv.iter().any(|a| a.starts_with("--force-media-title=")),
        "our own arguments should still be there: {argv:?}"
    );
    assert!(
        argv.iter()
            .all(|arg| !arg.contains("SERVER_TOKEN") && !arg.contains("http://")),
        "the media URL and credentials must travel over IPC"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_log_filter_is_refused_at_startup() {
    let stub = MockServer::start().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let state = signed_in_state(dir.path());

    let mut session = Session::start_with(&state, &stub.uri(), &["--log", "shelfmpv=notalevel"]);

    assert_ne!(session.wait_for_exit(), 0);
    let output = session.output();
    assert!(output.contains("not a usable log filter"), "{output}");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn headless_plays_what_a_controller_sends_it() {
    let stub = fake_plex().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let state = signed_in_state(dir.path());
    let (player, record) = recording_player(dir.path());
    let log = dir.path().join("stderr");

    let mut child = Headless(
        std::process::Command::new(env!("CARGO_BIN_EXE_shelfmpv"))
            .arg("serve")
            .args(["--cast-bind", "127.0.0.1", "--cast-port", "0"])
            .arg("--mpv")
            .arg(&player)
            .env("SHELFMPV_CONFIG", dir.path().join("config.json"))
            .env("SHELFMPV_STATE", &state)
            .env("SHELFMPV_PLEX_TV", stub.uri())
            .stderr(std::fs::File::create(&log).expect("create log"))
            // Stdout must not be inherited: an orphan holding cargo's output pipe open hangs the run.
            .stdout(std::process::Stdio::null())
            .stdin(std::process::Stdio::null())
            .spawn()
            .expect("spawn shelfmpv serve"),
    );

    let announced = wait_for_line(&log, "listening for cast commands on");
    let address = announced
        .rsplit_once(' ')
        .map(|(_, address)| address.to_string())
        .expect("an address to talk to");

    let query = "key=%2Flibrary%2Fmetadata%2F901&offset=0&machineIdentifier=SERVER-1";
    let sent = reqwest::Client::new()
        .get(format!(
            "http://{address}/player/playback/playMedia?{query}"
        ))
        .header("X-Plex-Client-Identifier", "e2e-controller")
        .header("X-Plex-Device-Name", "Pixel 7")
        .send()
        .await
        .expect("the cast player answers");
    assert_eq!(sent.status(), 200, "{:?}", sent.text().await);

    let argv = wait_for_file(&record);
    assert!(
        !argv.contains("/library/parts/") && !argv.contains("SERVER_TOKEN"),
        "neither the media URL nor the token belongs in the command line"
    );
    assert!(
        argv.contains("--force-media-title=Stalker"),
        "the player was not told what it was playing: {argv}"
    );

    assert_eq!(terminate(&mut child), 0, "SIGTERM was not a clean stop");
}

#[cfg(unix)]
fn terminate(child: &mut Headless) -> i32 {
    let sent = std::process::Command::new("kill")
        .args(["-TERM", &child.0.id().to_string()])
        .status()
        .expect("send SIGTERM");
    assert!(sent.success());

    let deadline = Instant::now() + READY;
    while Instant::now() < deadline {
        match child.0.try_wait().expect("check on shelfmpv") {
            Some(done) => return done.code().unwrap_or(-1),
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    panic!("shelfmpv ignored SIGTERM");
}

// Killed in Drop: an orphan holding cargo's output pipe open would hang the whole run.
#[cfg(unix)]
struct Headless(std::process::Child);

#[cfg(unix)]
impl Drop for Headless {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn headless_with_casting_turned_off_says_so_rather_than_sitting_there() {
    let stub = fake_plex().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let state = signed_in_state(dir.path());

    let done = std::process::Command::new(env!("CARGO_BIN_EXE_shelfmpv"))
        .args(["serve", "--no-cast"])
        .env("SHELFMPV_CONFIG", dir.path().join("config.json"))
        .env("SHELFMPV_STATE", &state)
        .env("SHELFMPV_PLEX_TV", stub.uri())
        .output()
        .expect("run shelfmpv serve");

    assert!(!done.status.success());
    let said = String::from_utf8_lossy(&done.stderr);
    assert!(said.contains("nothing for `serve` to do"), "{said}");
}
