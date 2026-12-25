use std::collections::VecDeque;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, Command};

use crate::playback::{Kind, Tracks};

const TIME_POS: u64 = 1;
const PAUSE: u64 = 2;
const DURATION: u64 = 3;
const AID: u64 = 4;
const SID: u64 = 5;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_RETRY: Duration = Duration::from_millis(25);

const SETTLE_TIMEOUT: Duration = Duration::from_secs(10);
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
const SETTLE_RETRY: Duration = Duration::from_millis(10);

/// ffmpeg's HLS reader lands a sent-to-a-moment seek on the first keyframe at or after it, and a converted stream has one only per segment start (3s on Jellyfin), so read this far ahead and decode forward.
const CONVERSION_SEEK_LEAD: &str = "6";

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    TimePos(f64),
    Pause(bool),
    Duration(f64),
    /// mpv has turned to this playlist entry, by the id it gave when it was handed the file.
    Began(i64),
    Aid(Track),
    Sid(Track),
    Seek,
    /// mpv follows this with a seek to the file's start that nobody asked for.
    Loaded,
    /// Said before the next file begins, so the entry still current is the one that failed.
    Failed(String),
    Ended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Track {
    Off,
    Number(i64),
}

impl Track {
    pub fn number(self) -> i64 {
        match self {
            Track::Off => 0,
            Track::Number(n) => n,
        }
    }
}

/// mpv answered, and the answer was no. Anything else that goes wrong is the socket's doing.
#[derive(Debug)]
pub struct Rejected(String);

impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "mpv rejected the command: {}", self.0)
    }
}

impl std::error::Error for Rejected {}

pub struct Ipc {
    lines: Lines<BufReader<Box<dyn AsyncRead + Unpin + Send>>>,
    writer: Box<dyn AsyncWrite + Unpin + Send>,
    held: VecDeque<Event>,
    requests: u64,
}

impl Ipc {
    pub fn new(stream: impl AsyncRead + AsyncWrite + Send + 'static) -> Self {
        let (reader, writer) = tokio::io::split(stream);
        Self {
            lines: BufReader::new(Box::new(reader) as Box<_>).lines(),
            writer: Box::new(writer),
            held: VecDeque::new(),
            requests: 0,
        }
    }

    pub async fn connect(socket: &Path) -> Result<Self> {
        let deadline = tokio::time::Instant::now() + CONNECT_TIMEOUT;
        loop {
            match Self::open(socket).await {
                Ok(stream) => return Ok(Self::new(stream)),
                Err(e) if tokio::time::Instant::now() >= deadline => {
                    return Err(e).with_context(|| {
                        format!("mpv never opened its IPC socket at {}", socket.display())
                    })
                }
                Err(_) => tokio::time::sleep(CONNECT_RETRY).await,
            }
        }
    }

    #[cfg(unix)]
    async fn open(path: &Path) -> std::io::Result<tokio::net::UnixStream> {
        tokio::net::UnixStream::connect(path).await
    }

    #[cfg(windows)]
    async fn open(
        path: &Path,
    ) -> std::io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
        tokio::net::windows::named_pipe::ClientOptions::new().open(path)
    }

    pub async fn send(&mut self, command: Value) -> Result<()> {
        self.write(json!({ "command": command })).await
    }

    async fn write(&mut self, message: Value) -> Result<()> {
        let mut line = serde_json::to_vec(&message)?;
        line.push(b'\n');
        self.writer.write_all(&line).await?;
        self.writer.flush().await?;
        Ok(())
    }

    pub async fn observe(&mut self) -> Result<()> {
        for (id, name) in [
            (TIME_POS, "time-pos"),
            (PAUSE, "pause"),
            (DURATION, "duration"),
            (AID, "aid"),
            (SID, "sid"),
        ] {
            self.send(json!(["observe_property", id, name])).await?;
        }
        Ok(())
    }

    pub async fn load(&mut self, open: Open<'_>, index: Option<usize>) -> Result<i64> {
        let Open {
            url,
            title,
            start_secs,
            tracks,
            sidecar,
            converted,
            ..
        } = open;
        // Set even at zero: the launch `--start` is global, so queued episodes would seek to the first's resume point.
        let mut options = open.file_options();
        options.insert("force-media-title".into(), json!(title));
        options.insert("start".into(), json!(start_secs.to_string()));
        // --aid/--sid are global too, so a queued episode has to state its own tracks.
        let [aid, sid] = tracks.map_or(["auto".into(), "auto".into()], |t| {
            t.args(converted, sidecar.is_some())
        });
        options.insert("aid".into(), json!(aid));
        options.insert("sid".into(), json!(sid));
        // The launch value is global; reset so it does not carry to a file that is not a conversion.
        options.insert(
            "hr-seek-demuxer-offset".into(),
            json!(if converted { CONVERSION_SEEK_LEAD } else { "0" }),
        );
        let (flag, index) = match index {
            Some(index) => ("insert-at", index as i64),
            None => ("append", -1),
        };
        self.open_file(json!(["loadfile", url, flag, index, options]))
            .await
    }

    async fn open_file(&mut self, loadfile: Value) -> Result<i64> {
        let reply = self.request(loadfile).await?;
        entry_id(&reply).context("mpv did not name the file it was handed")
    }

    /// The new file goes in just after the old, so removing the old plays the new, in its place.
    pub async fn swap(&mut self, open: Open<'_>, pos: usize) -> Result<i64> {
        let id = self.load(open, Some(pos + 1)).await?;
        self.request(json!(["playlist-remove", pos])).await?;
        Ok(id)
    }

    pub async fn set_pause(&mut self, paused: bool) -> Result<()> {
        self.send(json!(["set_property", "pause", paused])).await
    }

    pub async fn seek_to(&mut self, secs: f64) -> Result<()> {
        self.send(json!(["seek", secs, "absolute"])).await
    }

    pub async fn show_text(&mut self, text: &str, ms: i64) -> Result<()> {
        self.send(json!(["show-text", text, ms])).await
    }

    pub async fn seek_by(&mut self, secs: f64) -> Result<()> {
        self.send(json!(["seek", secs, "relative"])).await
    }

    pub async fn playlist_next(&mut self) -> Result<()> {
        self.send(json!(["playlist-next", "force"])).await
    }

    pub async fn playlist_prev(&mut self) -> Result<()> {
        self.send(json!(["playlist-prev", "force"])).await
    }

    pub async fn set_volume(&mut self, percent: i64) -> Result<()> {
        self.send(json!(["set_property", "volume", percent.clamp(0, 100)]))
            .await
    }

    pub async fn set_audio(&mut self, id: i64) -> Result<()> {
        self.send(json!(["set_property", "aid", id])).await
    }

    pub async fn set_subtitle(&mut self, id: i64) -> Result<()> {
        self.send(json!(["set_property", "sid", id])).await
    }

    pub async fn playing(&mut self) -> Result<Option<i64>> {
        let data = self
            .request(json!(["get_property", "playlist-playing-pos"]))
            .await?;
        Ok(data.as_i64().filter(|at| *at >= 0))
    }

    async fn request(&mut self, command: Value) -> Result<Value> {
        // Never reused, so an answer that came too late is not taken for the next one's.
        self.requests += 1;
        let id = self.requests;
        tokio::time::timeout(REPLY_TIMEOUT, async {
            self.write(json!({ "command": command, "request_id": id }))
                .await?;
            while let Some(line) = self.lines.next_line().await? {
                let Ok(value) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if value.get("request_id").and_then(Value::as_u64) == Some(id) {
                    if value["error"] != "success" {
                        let why = value["error"].as_str().unwrap_or("no reason given");
                        return Err(Rejected(why.into()).into());
                    }
                    return Ok(value["data"].clone());
                }
                if let Some(event) = parse(&value) {
                    self.held.push_back(event);
                }
            }
            Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe).into())
        })
        .await
        .context("mpv did not answer the IPC request in time")?
    }

    /// Until mpv has started on its launched file it takes the first playlist entry, so a file inserted ahead in that moment is played instead.
    pub async fn settled(&mut self) {
        let deadline = tokio::time::Instant::now() + SETTLE_TIMEOUT;
        loop {
            match self.playing().await {
                Ok(Some(_)) => return,
                Ok(None) if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(SETTLE_RETRY).await
                }
                Ok(None) => {
                    tracing::warn!("mpv never started on its first file");
                    return;
                }
                Err(_) => return,
            }
        }
    }

    pub async fn next(&mut self) -> Result<Option<Event>> {
        if let Some(event) = self.held.pop_front() {
            return Ok(Some(event));
        }
        while let Some(line) = self.lines.next_line().await? {
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if let Some(event) = parse(&value) {
                return Ok(Some(event));
            }
        }
        Ok(None)
    }
}

fn parse(value: &Value) -> Option<Event> {
    match value.get("event")?.as_str()? {
        "seek" => Some(Event::Seek),
        "file-loaded" => Some(Event::Loaded),
        "start-file" => Some(Event::Began(entry_id(value)?)),
        "end-file" => match value.get("reason")?.as_str()? {
            "error" => Some(Event::Failed(
                value
                    .get("file_error")
                    .and_then(Value::as_str)
                    .unwrap_or("no reason given")
                    .to_string(),
            )),
            "eof" => Some(Event::Ended),
            _ => None,
        },
        "property-change" => {
            let data = value.get("data")?;
            match value.get("id")?.as_u64()? {
                TIME_POS => Some(Event::TimePos(data.as_f64()?)),
                PAUSE => Some(Event::Pause(data.as_bool()?)),
                DURATION => Some(Event::Duration(data.as_f64()?)),
                AID => Some(Event::Aid(track(data)?)),
                SID => Some(Event::Sid(track(data)?)),
                _ => None,
            }
        }
        _ => None,
    }
}

fn entry_id(value: &Value) -> Option<i64> {
    value.get("playlist_entry_id")?.as_i64()
}

fn track(data: &Value) -> Option<Track> {
    match data {
        Value::Bool(false) => Some(Track::Off),
        Value::Number(n) => n.as_i64().map(Track::Number),
        _ => None,
    }
}

pub struct Mpv {
    child: Child,
    #[cfg(unix)]
    _ipc_dir: tempfile::TempDir,
}

#[cfg(unix)]
fn ipc_dir() -> Result<tempfile::TempDir> {
    use std::os::unix::fs::PermissionsExt;

    tempfile::Builder::new()
        .prefix("shelfmpv-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .context("creating a private directory for mpv IPC")
}

impl Mpv {
    /// The id is mpv's for the file it is opened on.
    pub async fn spawn(settings: &Settings, open: Open<'_>) -> Result<(Self, Ipc, i64)> {
        #[cfg(unix)]
        let dir = ipc_dir()?;
        #[cfg(unix)]
        let socket = dir.path().join("mpv.sock");
        #[cfg(windows)]
        let socket =
            std::path::PathBuf::from(format!(r"\\.\pipe\shelfmpv-{}", uuid::Uuid::new_v4()));

        let mut command = Command::new(&settings.binary);
        command
            .args(args(settings, &socket, open))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        let child = command
            .spawn()
            .context("could not start mpv - is it installed? See https://mpv.io/installation/")?;
        let mut mpv = Self {
            child,
            #[cfg(unix)]
            _ipc_dir: dir,
        };
        let mut ipc = tokio::select! {
            ipc = Ipc::connect(&socket) => ipc?,
            status = mpv.child.wait() => match status {
                Ok(status) => bail!("mpv exited before it was ready ({status})"),
                Err(e) => return Err(e).context("could not wait on mpv"),
            },
        };
        let id = ipc
            .open_file(open.first_file())
            .await
            .context("opening the first file in mpv")?;
        Ok((mpv, ipc, id))
    }

    pub async fn wait(&mut self) -> Result<Option<i32>> {
        Ok(self.child.wait().await?.code())
    }

    #[cfg(test)]
    pub(crate) fn stand_in(program: &str) -> Self {
        Self {
            child: Command::new(program).spawn().expect("a stand-in for mpv"),
            #[cfg(unix)]
            _ipc_dir: ipc_dir().expect("a directory"),
        }
    }

    /// `kill_on_drop` sends the signal but reaps on a queue the runtime drains later, and until then mpv is still in the process table.
    pub async fn quit(&mut self) {
        let _ = self.child.kill().await;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub binary: String,
    pub args: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            binary: "mpv".into(),
            args: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Open<'a> {
    pub url: &'a str,
    pub title: &'a str,
    pub start_secs: f64,
    pub tracks: Option<&'a Tracks>,
    pub kind: Kind,
    pub headers: &'a [String],
    pub sidecar: Option<&'a str>,
    pub converted: bool,
}

impl Open<'_> {
    fn first_file(self) -> Value {
        json!(["loadfile", self.url, "replace", -1, self.file_options()])
    }

    fn file_options(self) -> serde_json::Map<String, Value> {
        let mut options = serde_json::Map::new();
        if let Some(url) = self.sidecar {
            options.insert("sub-files-append".into(), json!(url));
        }
        match self.headers {
            [] => {}
            [one] => {
                options.insert("http-header-fields-append".into(), json!(one));
            }
            many => {
                let fields = many
                    .iter()
                    .map(|s| s.replace(',', r"\,"))
                    .collect::<Vec<_>>();
                options.insert("http-header-fields-add".into(), json!(fields.join(",")));
            }
        }
        options
    }
}

fn args(settings: &Settings, socket: &std::path::Path, open: Open<'_>) -> Vec<String> {
    let mut args = vec![
        format!("--force-media-title={}", open.title),
        "--no-terminal".into(),
    ];

    if open.kind == Kind::Music {
        // `yes` would pin the device to the first track's rate and resample the rest - a 44.1k head downsamples every 96k album behind it; `weak` reopens only on a real rate change, rare within an album.
        args.push("--gapless-audio=weak".into());
        // Ours arrive over http; without the next file prefetched, the gapless buffer empties at the boundary.
        args.push("--prefetch-playlist=yes".into());
        args.push("--force-window=yes".into());
    }

    if open.start_secs > 0.0 {
        args.push(format!("--start={}", open.start_secs));
    }
    if open.converted {
        args.push(format!("--hr-seek-demuxer-offset={CONVERSION_SEEK_LEAD}"));
    }
    if let Some(tracks) = open.tracks {
        let [aid, sid] = tracks.args(open.converted, open.sidecar.is_some());
        args.push(format!("--aid={aid}"));
        args.push(format!("--sid={sid}"));
    }
    args.extend(settings.args.iter().cloned());
    args.push(format!("--input-ipc-server={}", socket.display()));
    args.push("--idle=once".into());
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_rejected_first_file_does_not_leave_an_idle_player_waiting() {
        let (ours, mut theirs) = tokio::io::duplex(1024);
        let mut ipc = Ipc::new(ours);
        theirs
            .write_all(b"{\"request_id\":1,\"error\":\"invalid parameter\"}\n")
            .await
            .unwrap();
        let refused = ipc.request(json!(["loadfile"])).await.unwrap_err();
        assert!(refused.is::<Rejected>(), "{refused:#}");
    }

    #[tokio::test]
    async fn an_answer_that_came_too_late_is_not_taken_for_the_next_one() {
        let (ours, mut theirs) = tokio::io::duplex(1024);
        let mut ipc = Ipc::new(ours);
        let given_up = Duration::from_millis(10);
        tokio::time::timeout(given_up, ipc.request(json!(["loadfile"])))
            .await
            .expect_err("nothing answers");

        theirs
            .write_all(
                b"{\"request_id\":1,\"error\":\"success\",\"data\":1}\n\
                  {\"event\":\"seek\"}\n\
                  {\"request_id\":2,\"error\":\"success\",\"data\":2}\n",
            )
            .await
            .unwrap();
        assert_eq!(ipc.request(json!(["next"])).await.unwrap(), json!(2));
        assert_eq!(ipc.next().await.unwrap(), Some(Event::Seek));
    }

    fn event(line: &str) -> Option<Event> {
        parse(&serde_json::from_str(line).expect("valid json"))
    }

    #[cfg(unix)]
    #[test]
    fn the_ipc_directory_is_private_and_removed_with_its_socket() {
        use std::os::unix::fs::PermissionsExt;

        let dir = ipc_dir().unwrap();
        let mode = dir.path().metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        let socket = dir.path().join("mpv.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        drop(dir);
        assert!(!socket.parent().unwrap().exists());
    }

    #[tokio::test]
    async fn quitting_leaves_no_mpv_behind() {
        let child = Command::new("sleep")
            .arg("300")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("could not start a stand-in for mpv");

        let mut mpv = Mpv {
            child,
            #[cfg(unix)]
            _ipc_dir: ipc_dir().unwrap(),
        };

        mpv.quit().await;

        assert!(
            matches!(mpv.child.try_wait(), Ok(Some(_))),
            "mpv was signalled but never collected, so it is still in the process table"
        );
    }

    #[test]
    fn property_changes_map_to_events() {
        assert_eq!(
            event(r#"{"event":"property-change","id":1,"name":"time-pos","data":12.5}"#),
            Some(Event::TimePos(12.5))
        );
        assert_eq!(
            event(r#"{"event":"property-change","id":2,"name":"pause","data":true}"#),
            Some(Event::Pause(true))
        );
        assert_eq!(
            event(r#"{"event":"property-change","id":3,"name":"duration","data":2700.0}"#),
            Some(Event::Duration(2700.0))
        );
        assert_eq!(event(r#"{"event":"seek"}"#), Some(Event::Seek));
        assert_eq!(event(r#"{"event":"file-loaded"}"#), Some(Event::Loaded));
    }

    #[test]
    fn integer_json_still_reads_as_a_float() {
        assert_eq!(
            event(r#"{"event":"property-change","id":3,"name":"duration","data":2700}"#),
            Some(Event::Duration(2700.0))
        );
    }

    #[test]
    fn a_property_with_no_value_yet_is_ignored() {
        assert_eq!(
            event(r#"{"event":"property-change","id":1,"name":"time-pos","data":null}"#),
            None
        );
        assert_eq!(
            event(r#"{"event":"property-change","id":1,"name":"time-pos"}"#),
            None
        );
    }

    #[tokio::test]
    async fn waiting_for_mpv_to_start_keeps_what_it_said_meanwhile() {
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        let mpv = tokio::spawn(async move {
            let (reader, mut writer) = tokio::io::split(theirs);
            let mut asked = BufReader::new(reader).lines();
            let answers = [
                "{\"event\":\"seek\"}\n{\"request_id\":1,\"error\":\"success\",\"data\":-1}\n",
                "{\"request_id\":2,\"error\":\"success\",\"data\":0}\n",
            ];
            for answer in answers {
                asked.next_line().await.expect("read").expect("a question");
                writer.write_all(answer.as_bytes()).await.expect("answer");
            }
        });

        let mut ipc = Ipc::new(ours);
        ipc.settled().await;
        assert_eq!(ipc.next().await.expect("read"), Some(Event::Seek));
        tokio::time::timeout(Duration::from_secs(5), mpv)
            .await
            .expect("asked until mpv was playing")
            .expect("and no more");
        assert_eq!(ipc.next().await.expect("read"), None);
    }

    #[test]
    fn command_replies_and_other_events_are_skipped() {
        assert_eq!(
            event(r#"{"request_id":1,"error":"success","data":null}"#),
            None
        );
        assert_eq!(event(r#"{"event":"playback-restart"}"#), None);
        assert_eq!(
            event(r#"{"event":"end-file","reason":"eof"}"#),
            Some(Event::Ended)
        );
        assert_eq!(event(r#"{"event":"end-file","reason":"stop"}"#), None);
        assert_eq!(
            event(r#"{"event":"property-change","id":99,"name":"volume","data":50}"#),
            None
        );
    }

    #[test]
    fn a_file_that_would_not_play_says_why_in_mpvs_words() {
        assert_eq!(
            event(
                r#"{"event":"end-file","reason":"error","playlist_entry_id":1,"file_error":"loading failed"}"#
            ),
            Some(Event::Failed("loading failed".into()))
        );
        assert_eq!(
            event(r#"{"event":"end-file","reason":"error"}"#),
            Some(Event::Failed("no reason given".into()))
        );
    }

    #[test]
    fn extra_arguments_can_override_the_music_defaults() {
        let settings = Settings {
            binary: "mpv".into(),
            args: vec!["--vo=gpu".into(), "--force-window=no".into()],
        };

        let args = args(
            &settings,
            std::path::Path::new("/tmp/shelfmpv.sock"),
            Open {
                headers: &["X-Plex-Token: SECRET".to_string()],
                sidecar: None,
                url: "http://server:32400/album.flac",
                title: "Selected Ambient Works",
                start_secs: 0.0,
                tracks: None,
                kind: Kind::Music,
                converted: false,
            },
        );

        let ours = args
            .iter()
            .position(|a| a == "--force-window=yes")
            .expect("music opens a window");
        let theirs = args
            .iter()
            .position(|a| a == "--force-window=no")
            .expect("the extra argument is passed on");
        assert!(theirs > ours, "the user's argument has to win: {args:?}");
    }

    #[test]
    fn the_first_file_and_its_headers_are_sent_over_ipc_only() {
        let settings = Settings {
            binary: "mpv".into(),
            args: vec!["--http-header-fields=User-Agent: mine".into()],
        };
        let open = Open {
            headers: &[
                "X-Plex-Token: SECRET".into(),
                "X-Plex-Client-Profile-Name: Plex Home Theater".into(),
            ],
            sidecar: Some("https://server/subs.srt?key=SECRET"),
            url: "https://server/stream?session=SECRET",
            title: "Stalker",
            start_secs: 0.0,
            tracks: None,
            kind: Kind::Video,
            converted: true,
        };
        let args = args(&settings, Path::new("/tmp/mpv.sock"), open);
        assert!(args.contains(&settings.args[0]));
        assert!(!args
            .iter()
            .any(|a| a.contains("SECRET") || a.contains("https://")));
        assert_eq!(
            open.first_file(),
            json!(["loadfile", open.url, "replace", -1, {
                "http-header-fields-add": "X-Plex-Token: SECRET,X-Plex-Client-Profile-Name: Plex Home Theater",
                "sub-files-append": open.sidecar,
            }])
        );
    }

    fn launched(kind: Kind) -> Vec<String> {
        args(
            &Settings::default(),
            std::path::Path::new("/tmp/shelfmpv.sock"),
            Open {
                headers: &["X-Plex-Token: SECRET".to_string()],
                sidecar: None,
                url: "http://server:32400/file.mkv",
                title: "Stalker",
                start_secs: 0.0,
                tracks: None,
                kind,
                converted: false,
            },
        )
    }

    #[test]
    fn mpv_waits_for_the_first_file_and_exits_after_the_playlist() {
        let args = launched(Kind::Video);
        assert!(args.contains(&"--input-ipc-server=/tmp/shelfmpv.sock".into()));
        assert!(args.contains(&"--force-media-title=Stalker".into()));
        assert!(args.contains(&"--no-terminal".into()));
        assert!(args.contains(&"--idle=once".into()));
    }

    #[test]
    fn music_is_launched_gapless_and_reading_ahead() {
        let args = launched(Kind::Music);
        assert!(args.contains(&"--gapless-audio=weak".into()), "{args:?}");
        assert!(!args.contains(&"--gapless-audio=yes".into()), "{args:?}");
        assert!(args.contains(&"--prefetch-playlist=yes".into()), "{args:?}");
        assert!(args.contains(&"--force-window=yes".into()), "{args:?}");
    }

    #[test]
    fn video_is_left_on_mpvs_own_defaults() {
        let args = launched(Kind::Video);
        assert!(
            !args.iter().any(|a| a.starts_with("--gapless-audio")),
            "{args:?}"
        );
        assert!(
            !args.contains(&"--prefetch-playlist=yes".into()),
            "{args:?}"
        );
        assert!(!args.contains(&"--force-window=yes".into()), "{args:?}");
    }

    #[test]
    fn starting_from_the_beginning_does_not_ask_mpv_to_seek() {
        assert!(!launched(Kind::Video)
            .iter()
            .any(|a| a.starts_with("--start")));
    }

    #[test]
    fn a_resume_point_is_passed_as_a_start_position() {
        let args = args(
            &Settings::default(),
            std::path::Path::new("/tmp/shelfmpv.sock"),
            Open {
                headers: &["X-Plex-Token: SECRET".to_string()],
                sidecar: None,
                url: "http://server:32400/file.mkv",
                title: "Stalker",
                start_secs: 61.5,
                tracks: None,
                kind: Kind::Video,
                converted: false,
            },
        );
        assert!(args.contains(&"--start=61.5".into()), "{args:?}");
    }

    #[test]
    fn a_conversion_is_read_from_ahead_of_where_it_resumes() {
        let args = args(
            &Settings::default(),
            std::path::Path::new("/tmp/shelfmpv.sock"),
            Open {
                headers: &[],
                sidecar: None,
                url: "http://server:8096/videos/1/master.m3u8",
                title: "Stalker",
                start_secs: 691.98,
                tracks: None,
                kind: Kind::Video,
                converted: true,
            },
        );
        assert!(
            args.contains(&"--hr-seek-demuxer-offset=6".into()),
            "{args:?}"
        );
        assert!(
            !launched(Kind::Video)
                .iter()
                .any(|a| a.starts_with("--hr-seek-demuxer-offset")),
            "a file as it stands is read from where it was asked"
        );
    }

    #[test]
    fn chosen_tracks_are_named_at_launch_rather_than_set_afterwards() {
        let args = args(
            &Settings::default(),
            std::path::Path::new("/tmp/shelfmpv.sock"),
            Open {
                headers: &["X-Plex-Token: SECRET".to_string()],
                sidecar: None,
                url: "http://server:32400/file.mkv",
                title: "Stalker",
                start_secs: 0.0,
                tracks: Some(&Tracks {
                    audio: Some(2),
                    subtitle: crate::playback::Subtitle::Off,
                    ids: Default::default(),
                }),
                kind: Kind::Video,
                converted: false,
            },
        );
        assert!(args.contains(&"--aid=2".into()), "{args:?}");
        assert!(args.contains(&"--sid=no".into()), "{args:?}");
        assert!(
            !args.iter().any(|a| a.starts_with("--sub-file")),
            "{args:?}"
        );
    }

    #[test]
    fn a_conversion_is_opened_on_the_tracks_it_holds() {
        let args = args(
            &Settings::default(),
            std::path::Path::new("/tmp/shelfmpv.sock"),
            Open {
                headers: &[],
                sidecar: None,
                url: "http://server:8096/videos/x/master.m3u8",
                title: "Stalker",
                start_secs: 0.0,
                tracks: Some(&Tracks {
                    audio: Some(2),
                    subtitle: crate::playback::Subtitle::Off,
                    ids: Default::default(),
                }),
                kind: Kind::Video,
                converted: true,
            },
        );
        assert!(args.contains(&"--aid=auto".into()), "{args:?}");
        assert!(args.contains(&"--sid=no".into()), "{args:?}");
    }
}
