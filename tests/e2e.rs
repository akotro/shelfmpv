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

/// A running shelfmpv, with its pty fed through a terminal emulator. ratatui only
/// redraws the cells that changed, so the raw byte stream is not readable on its own -
/// the emulator is what turns it back into a screen.
struct Session {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    writer: Box<dyn Write + Send>,
    screen: Arc<Mutex<vt100::Parser>>,
    reader: Option<std::thread::JoinHandle<()>>,
    _master: Box<dyn portable_pty::MasterPty + Send>,
}

impl Session {
    fn start(config: &std::path::Path, plex_tv: &str) -> Self {
        Self::start_with(config, plex_tv, &[])
    }

    fn start_with(config: &std::path::Path, plex_tv: &str, extra: &[&str]) -> Self {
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
        command.env("PLEXMPV_CONFIG", config);
        command.env("PLEXMPV_PLEX_TV", plex_tv);
        command.env("TERM", "xterm-256color");
        // Keep the run hermetic even if the developer has these set. `false` exits at
        // once, so a test can press play without a video window appearing.
        command.env("PLEXMPV_LOG", "off");
        // No stray log file in whatever state directory this machine keeps.
        command.env("PLEXMPV_LOG_FILE", "off");
        command.env("PLEXMPV_MPV", "false");
        // Nothing answers the graphics query on this pty, so the probe would sit there
        // swallowing the keystrokes the test is trying to send.
        command.env("PLEXMPV_POSTERS", "0");
        command.cwd(config.parent().expect("config has a parent"));

        let child = pair.slave.spawn_command(command).expect("spawn shelfmpv");
        let mut reader = pair.master.try_clone_reader().expect("clone reader");
        let writer = pair.master.take_writer().expect("take writer");

        // The read side only ends once every handle to the slave is gone. The child has
        // inherited its own, so ours has to go or the drain below would wait out its
        // deadline on every run.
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

    /// A press and its release, in the form a terminal reports them once the program has
    /// asked: `button;column;row`, counted from one, `M` down and `m` up.
    fn click(&mut self, button: u8, column: u16, row: u16) {
        self.send(&format!(
            "\x1b[<{button};{column};{row}M\x1b[<{button};{column};{row}m"
        ));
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

    /// Exiting says nothing about the pty having been read to the end. Whatever the
    /// binary printed on its way out may still be in flight on the reading thread, so
    /// give that thread a chance to finish before anyone looks at the screen.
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
        .and(path("/hubs/continueWatching"))
        .respond_with(json(
            // The real server wraps the items in the hub, and the client unwraps it.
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

    Mock::given(method("GET"))
        .and(path("/hubs/promoted"))
        .respond_with(json(
            serde_json::json!({ "MediaContainer": { "size": 2, "Hub": [
                {
                    "title": "Continue Watching", "hubIdentifier": "home.continue",
                    "context": "hub.home.continue", "size": 0
                },
                {
                    "title": "Recently Added", "hubIdentifier": "movie.recentlyadded.1",
                    "context": "hub.movie.recentlyadded",
                    "key": "/library/sections/1/all?sort=addedAt:desc",
                    "size": 1,
                    "Metadata": [{
                        "ratingKey": "901", "type": "movie", "title": "Stalker", "year": 1979
                    }]
                }
            ]}}),
        ))
        .mount(&stub)
        .await;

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
    assert!(home.contains("Andor - S01E04 - Reckoning"), "{home}");
    assert!(home.contains("50%"), "resume progress should show: {home}");

    // Four rows down from Continue Watching lands on TV Shows, skipping headers.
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

    // Escape pops back to the library, where the detail pane describes the show again.
    session.send("\x1b");
    let back = session.wait_for("12/12 watched");
    assert!(back.contains("shelfmpv › TV Shows"), "{back}");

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

/// The pty is a real terminal, so this is the whole path: the binary asks for mouse
/// reporting, the sequences a terminal would send arrive on stdin, and crossterm turns
/// them back into clicks at the place the frame was drawn.
#[tokio::test(flavor = "multi_thread")]
async fn a_click_opens_the_row_it_landed_on_and_the_right_button_backs_out() {
    let stub = fake_plex().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let config = signed_in_config(dir.path());

    let mut session = Session::start(&config, &stub.uri());
    let home = session.wait_for_all(&["CONTINUE WATCHING", "RECENTLY ADDED", "LIBRARIES"]);

    // Rows are counted from one in a mouse report, and the screen from zero.
    let row = home
        .lines()
        .position(|line| line.contains("TV Shows"))
        .expect("home lists the libraries") as u16
        + 1;

    // The first click takes the row, the second opens it, the way a pointer says which
    // one and then says go.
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

    // The header trail is the way back from deeper than one screen: into the library, into
    // a show, then home in one click on the name that says home.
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
    let config = signed_in_config(dir.path());

    let mut session = Session::start(&config, &stub.uri());
    session.wait_for("Andor - S01E04 - Reckoning");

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

/// The bug this is here for: a log line printed to the terminal lands on top of the
/// frame ratatui last drew, and ratatui only repaints cells it thinks have changed, so
/// the line sits there over the list until something happens to redraw it.
#[tokio::test(flavor = "multi_thread")]
async fn a_chatty_run_writes_its_logs_to_a_file_and_not_over_the_screen() {
    let stub = fake_plex().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let config = signed_in_config(dir.path());
    let logs = dir.path().join("shelfmpv.log");

    let mut session = Session::start_with(
        &config,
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

    // And they are readable without leaving the app or the file.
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

/// The headless mode has always left by this door; the browser now does too. A terminal
/// closing or a session manager tidying up sends SIGTERM, and whatever progress has not
/// reached Plex yet is lost if that kills us outright.
#[tokio::test(flavor = "multi_thread")]
async fn the_browser_stops_cleanly_on_sigterm() {
    let stub = fake_plex().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let config = signed_in_config(dir.path());

    let mut session = Session::start(&config, &stub.uri());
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
        session.output().contains("shelfmpv login"),
        "{}",
        session.output()
    );
}

/// A stand-in for mpv that records how it was called and then fails, so the arguments
/// can be read back without a video window ever appearing.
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

/// Poll a growing file until the line we are waiting for turns up in it.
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

/// The command line has to beat the environment, which here asks for a player that
/// records nothing, and the extra arguments have to survive the whole way down.
#[tokio::test(flavor = "multi_thread")]
async fn the_player_and_its_arguments_come_from_the_command_line() {
    let stub = fake_plex().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let config = signed_in_config(dir.path());
    let (player, record) = recording_player(dir.path());

    let mut session = Session::start_with(
        &config,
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
        argv.last().is_some_and(|a| a.starts_with("http")),
        "the url has to stay last: {argv:?}"
    );
}

/// The lossy parse would drop a bad directive and carry on producing no logs, which is
/// the sort of thing nobody notices until they need the logs.
#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_log_filter_is_refused_at_startup() {
    let stub = MockServer::start().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let config = signed_in_config(dir.path());

    let mut session = Session::start_with(&config, &stub.uri(), &["--log", "shelfmpv=notalevel"]);

    assert_ne!(session.wait_for_exit(), 0);
    let output = session.output();
    assert!(output.contains("not a usable log filter"), "{output}");
}

/// Headless has no terminal and nothing to press, so it is driven entirely from
/// outside: a controller hands it a key and it has to put that in front of the player.
#[tokio::test(flavor = "multi_thread")]
async fn headless_plays_what_a_controller_sends_it() {
    let stub = fake_plex().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let config = signed_in_config(dir.path());
    let (player, record) = recording_player(dir.path());
    let log = dir.path().join("stderr");

    let mut child = Headless(
        std::process::Command::new(env!("CARGO_BIN_EXE_shelfmpv"))
            .arg("serve")
            // Loopback and a kernel-chosen port: the test must not open a door on the LAN,
            // and must not fight another copy of itself for a fixed one.
            .args(["--cast-bind", "127.0.0.1", "--cast-port", "0"])
            .arg("--mpv")
            .arg(&player)
            .env("PLEXMPV_CONFIG", &config)
            .env("PLEXMPV_PLEX_TV", stub.uri())
            .stderr(std::fs::File::create(&log).expect("create log"))
            // Not inherited: an orphan holding cargo's output pipe open outlives the test
            // and the run never ends.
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
        argv.contains("/library/parts/901/file.mkv"),
        "the controller's choice never reached the player: {argv}"
    );
    assert!(
        argv.contains("--force-media-title=Stalker"),
        "the player was not told what it was playing: {argv}"
    );

    // The way a service manager would stop it, rather than the way the guard would.
    assert_eq!(terminate(&mut child), 0, "SIGTERM was not a clean stop");
}

/// SIGTERM, then the exit status. Killing it outright would throw away whatever
/// progress has not been reported to Plex yet, so the graceful path has to work.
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

/// A background process that has to die even when an assertion above it fails, or the
/// orphan keeps cargo's output pipe open and the whole run hangs.
struct Headless(std::process::Child);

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
    let config = signed_in_config(dir.path());

    let done = std::process::Command::new(env!("CARGO_BIN_EXE_shelfmpv"))
        .args(["serve", "--no-cast"])
        .env("PLEXMPV_CONFIG", &config)
        .env("PLEXMPV_PLEX_TV", stub.uri())
        .output()
        .expect("run shelfmpv serve");

    assert!(!done.status.success());
    let said = String::from_utf8_lossy(&done.stderr);
    assert!(said.contains("nothing for `serve` to do"), "{said}");
}
