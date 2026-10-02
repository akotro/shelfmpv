//! An mpv child process and its JSON IPC socket.
//!
//! Only property observation is used, never request/reply: everything shelfmpv needs
//! (position, pause state, duration) arrives as an event, so command replies can be
//! parsed and dropped. That keeps the socket a plain event stream.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};

use crate::playback::{Kind, Tracks};

/// Observation ids, echoed back in every `property-change`.
const TIME_POS: u64 = 1;
const PAUSE: u64 = 2;
const DURATION: u64 = 3;
const PLAYLIST_POS: u64 = 4;
const AID: u64 = 5;
const SID: u64 = 6;

/// mpv creates its socket a moment after starting, so the first connects will fail.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_RETRY: Duration = Duration::from_millis(25);

/// The request id of the one question shelfmpv asks mpv and waits for the answer to. Any
/// other: a command sent without one is answered under 0.
const PLAYING_REQUEST: u64 = 7;
/// How long mpv is given to start on the file it was launched with, and how often it is
/// asked whether it has. It starts in milliseconds; a player that never does is on its
/// way out, and the wait ends with it.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(10);
const SETTLE_RETRY: Duration = Duration::from_millis(10);

/// How far before where it is asked to go mpv starts reading a conversion, in seconds.
///
/// A conversion reaches mpv as HLS, and ffmpeg's HLS reader, sent to a moment, throws
/// away everything up to the first keyframe at or after it. A converted picture has one
/// only where each segment starts - every 3 seconds on Jellyfin - and a repackaged one
/// only where the file had them, so a resume or a seek landed as much as a segment late
/// and the seconds in between were never shown. Reading from this much earlier puts a
/// keyframe before the target, and mpv decodes forward from it to the exact frame. 6
/// covers Jellyfin's converted segments and the keyframe spacing of most files; the price
/// is the server converting a segment or two nobody watches ahead of each start and seek.
const CONVERSION_SEEK_LEAD: &str = "6";

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    TimePos(f64),
    Pause(bool),
    Duration(f64),
    PlaylistPos(i64),
    Aid(Track),
    Sid(Track),
    Seek,
    /// A file has been opened. mpv follows this with a seek of its own, to where the file
    /// starts, which nobody asked for.
    Loaded,
    /// A file would not play, in mpv's words. mpv says so before its playlist position
    /// moves on, so the entry still current is the one that failed.
    Failed(String),
    /// A file was played to its end, rather than left for another or stopped. Said at the
    /// same moment as `Failed`, so the entry still current is the one that ended.
    Ended,
}

/// A track mpv has settled on, in mpv's own numbering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Track {
    Off,
    Number(i64),
}

impl Track {
    /// Zero for "no track", which is how Plex spells it too.
    pub fn number(self) -> i64 {
        match self {
            Track::Off => 0,
            Track::Number(n) => n,
        }
    }
}

pub struct Ipc {
    lines: Lines<BufReader<OwnedReadHalf>>,
    writer: OwnedWriteHalf,
    /// The headers mpv was launched with, which every file it opens sends unless told
    /// otherwise for that file.
    headers: Vec<String>,
    /// Events that arrived while waiting for an answer, handed out by `next` first.
    held: VecDeque<Event>,
}

impl Ipc {
    pub fn new(stream: UnixStream) -> Self {
        let (reader, writer) = stream.into_split();
        Self {
            lines: BufReader::new(reader).lines(),
            writer,
            headers: Vec::new(),
            held: VecDeque::new(),
        }
    }

    pub async fn connect(socket: &Path) -> Result<Self> {
        let deadline = tokio::time::Instant::now() + CONNECT_TIMEOUT;
        loop {
            match UnixStream::connect(socket).await {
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

    pub async fn send(&mut self, command: Value) -> Result<()> {
        let mut line = serde_json::to_vec(&json!({ "command": command }))?;
        line.push(b'\n');
        self.writer.write_all(&line).await?;
        self.writer.flush().await?;
        Ok(())
    }

    /// Ask mpv to report the properties shelfmpv cares about. Call this only once the
    /// playlist is built: mpv replies with each property's current value, and inserting
    /// entries ahead of the playing one shifts its index, so observing earlier would
    /// report a burst of positions that never corresponded to a track change.
    pub async fn observe(&mut self) -> Result<()> {
        for (id, name) in [
            (TIME_POS, "time-pos"),
            (PAUSE, "pause"),
            (DURATION, "duration"),
            (PLAYLIST_POS, "playlist-pos"),
            (AID, "aid"),
            (SID, "sid"),
        ] {
            self.send(json!(["observe_property", id, name])).await?;
        }
        Ok(())
    }

    /// Put a file in the playlist: at `index`, or at the end when that is `None`.
    pub async fn load(&mut self, open: Open<'_>, index: Option<usize>) -> Result<()> {
        let Open {
            url,
            title,
            start_secs,
            tracks,
            headers,
            sidecar,
            converted,
            kind: _,
        } = open;
        // `start` is set even at zero: the first episode's resume point is a global
        // `--start` on mpv's command line, so without this every queued episode would
        // seek to wherever that one was left off.
        let mut options = serde_json::Map::new();
        options.insert("force-media-title".into(), json!(title));
        options.insert("start".into(), json!(start_secs.to_string()));
        // Same reasoning as `start`: --aid/--sid are global, so a queued episode has to
        // state its own tracks or it inherits the first episode's.
        let [aid, sid] = tracks.map_or(["auto".into(), "auto".into()], |t| {
            t.args(converted, sidecar.is_some())
        });
        options.insert("aid".into(), json!(aid));
        options.insert("sid".into(), json!(sid));
        // And again: set at launch for a conversion, it would carry over to a file that
        // is not one.
        options.insert(
            "hr-seek-demuxer-offset".into(),
            json!(if converted { CONVERSION_SEEK_LEAD } else { "0" }),
        );
        // Appended as one item: `sub-files` is a list mpv splits at every colon, which
        // takes a url apart at its scheme and never loads any of it.
        if let Some(url) = sidecar {
            options.insert("sub-files-append".into(), json!(url));
        }
        if let Some((option, value)) = per_file(&self.headers, headers) {
            options.insert(option.into(), json!(value));
        }
        let (flag, index) = match index {
            Some(index) => ("insert-at", index as i64),
            None => ("append", -1),
        };
        self.send(json!(["loadfile", url, flag, index, options]))
            .await
    }

    /// Put a file in place of the one at `pos`, which is the one playing.
    ///
    /// The new file goes in straight after it, and taking the old one out plays whatever
    /// follows - the new one. mpv's playlist position never moves, so nothing reads this
    /// as moving on to the next entry. The old one is named by position rather than as
    /// the current one, so that if mpv had moved on in the meantime it is still the old
    /// one that goes and the rest stay where they are.
    pub async fn swap(&mut self, open: Open<'_>, pos: usize) -> Result<()> {
        self.load(open, Some(pos + 1)).await?;
        self.send(json!(["playlist-remove", pos])).await
    }

    pub async fn set_pause(&mut self, paused: bool) -> Result<()> {
        self.send(json!(["set_property", "pause", paused])).await
    }

    pub async fn seek_to(&mut self, secs: f64) -> Result<()> {
        self.send(json!(["seek", secs, "absolute"])).await
    }

    /// Put a line on mpv's own OSD. The viewer is watching that window, not the TUI.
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

    /// Where in its playlist mpv is playing, or `None` while it is playing nothing - which
    /// it is, for a moment after its socket opens, before it starts on the first file.
    /// Events that arrive before the answer are kept for `next`.
    pub async fn playing(&mut self) -> Result<Option<i64>> {
        let ask = json!({
            "command": ["get_property", "playlist-playing-pos"],
            "request_id": PLAYING_REQUEST,
        });
        let mut line = serde_json::to_vec(&ask)?;
        line.push(b'\n');
        self.writer.write_all(&line).await?;
        self.writer.flush().await?;
        while let Some(line) = self.lines.next_line().await? {
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if value.get("request_id").and_then(Value::as_u64) == Some(PLAYING_REQUEST) {
                return Ok(value
                    .get("data")
                    .and_then(Value::as_i64)
                    .filter(|at| *at >= 0));
            }
            if let Some(event) = parse(&value) {
                self.held.push_back(event);
            }
        }
        bail!("mpv closed its socket before saying what it was playing")
    }

    /// Wait until mpv has started on the file it was launched with.
    ///
    /// Until it has, it has not settled which entry of its playlist that is, and takes
    /// the first: a file put in ahead of it in that moment is played instead of it. So
    /// a queue that goes in before the playing entry waits for this, or an episode picked
    /// from the middle of a show plays the show from its start.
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
                // Gone, which the event loop will find out for itself.
                Err(_) => return,
            }
        }
    }

    /// Next event worth acting on, or `None` once mpv closes the socket. Command
    /// replies and uninteresting events are skipped.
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
            // A property with no value yet reports null; there is nothing to act on.
            let data = value.get("data")?;
            match value.get("id")?.as_u64()? {
                TIME_POS => Some(Event::TimePos(data.as_f64()?)),
                PAUSE => Some(Event::Pause(data.as_bool()?)),
                DURATION => Some(Event::Duration(data.as_f64()?)),
                PLAYLIST_POS => Some(Event::PlaylistPos(data.as_i64()?)),
                AID => Some(Event::Aid(track(data)?)),
                SID => Some(Event::Sid(track(data)?)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// mpv spells a disabled track as `false` and one it has not picked yet as `"auto"`.
/// Only a settled track says anything about what the viewer is watching.
fn track(data: &Value) -> Option<Track> {
    match data {
        Value::Bool(false) => Some(Track::Off),
        Value::Number(n) => n.as_i64().map(Track::Number),
        _ => None,
    }
}

/// A running mpv. Dropping it kills the process and removes the socket.
pub struct Mpv {
    child: Child,
    socket: PathBuf,
}

impl Mpv {
    pub async fn spawn(settings: &Settings, open: Open<'_>) -> Result<(Self, Ipc)> {
        let socket = std::env::temp_dir().join(format!("shelfmpv-{}.sock", uuid::Uuid::new_v4()));
        let mut command = Command::new(&settings.binary);
        command
            .args(args(settings, &socket, open))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        let child = command
            .spawn()
            .context("could not start mpv - is it installed?")?;
        let mut mpv = Self { child, socket };

        // A bad url or a broken install makes mpv exit at once; without this race the
        // connect retry would sit there for its full timeout instead.
        let socket = mpv.socket.clone();
        let mut ipc = tokio::select! {
            ipc = Ipc::connect(&socket) => ipc?,
            status = mpv.child.wait() => match status {
                Ok(status) => bail!("mpv exited before it was ready ({status})"),
                Err(e) => return Err(e).context("could not wait on mpv"),
            },
        };
        ipc.headers = open.headers.to_vec();
        Ok((mpv, ipc))
    }

    /// Wait for mpv to exit by itself, and say how, where it said. 2 is every file it was
    /// handed failing and 3 some of them.
    pub async fn wait(&mut self) -> Result<Option<i32>> {
        Ok(self.child.wait().await?.code())
    }

    /// Kill mpv and wait until it has actually gone.
    ///
    /// Dropping would send the same signal, but it only tries once to collect the corpse
    /// and otherwise leaves it on a queue drained the next time the runtime notices a
    /// child died - which may already have happened. A killed process nobody has collected
    /// is still a process, so anything looking for mpv still finds one long after it died.
    pub async fn quit(&mut self) {
        let _ = self.child.kill().await;
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// Everything mpv is told at launch, apart from which binary to be.
/// How to launch mpv, once every layer has had its say.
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

/// What mpv is being asked to open, as opposed to how it is being launched.
#[derive(Debug, Clone, Copy)]
pub struct Open<'a> {
    pub url: &'a str,
    pub title: &'a str,
    pub start_secs: f64,
    pub tracks: Option<&'a Tracks>,
    pub kind: Kind,
    /// Headers to fetch it with, already `Name: value`.
    pub headers: &'a [String],
    /// A subtitle file to fetch alongside it.
    pub sidecar: Option<&'a str>,
    /// Whether it arrives as a conversion's segments rather than as the file itself.
    pub converted: bool,
}

/// What one file has to say about headers, given the ones mpv was launched with.
///
/// Headers set at launch go with every file mpv opens afterwards, and the one server can
/// hand out files that must not carry them - Jellyfin's, when a subtitle lives somewhere
/// else and would be sent our token too. So a file that wants none clears them for itself,
/// and a file that wants one more than the launch gave it adds it. Clearing is a separate
/// option from adding, and a file can only name each once, which is why one extra header
/// is as far as this goes; nothing asks for more.
fn per_file(launched: &[String], wanted: &[String]) -> Option<(&'static str, String)> {
    if wanted == launched {
        return None;
    }
    if wanted.is_empty() {
        return Some(("http-header-fields", String::new()));
    }
    match wanted.strip_prefix(launched) {
        // Appending takes the value whole. Setting would split it at every comma, and a
        // Jellyfin header is made of them.
        Some([extra]) => Some(("http-header-fields-append", extra.clone())),
        _ => {
            tracing::warn!("mpv cannot be told these headers for one file alone");
            None
        }
    }
}

fn args(settings: &Settings, socket: &std::path::Path, open: Open<'_>) -> Vec<String> {
    let mut args = vec![
        format!("--input-ipc-server={}", socket.display()),
        format!("--force-media-title={}", open.title),
        // Without this mpv writes over the TUI.
        "--no-terminal".into(),
    ];

    if open.kind == Kind::Music {
        // An album is one performance, so a track boundary should not be audible. This is
        // mpv's own default, said out loud because the alternative is tempting and wrong:
        // `yes` pins the output device to the first track's sample rate and resamples
        // everything after it, so one 44.1 kHz track at the head of a playlist would
        // quietly downsample every 96 kHz album behind it. `weak` reopens the device only
        // when the rate actually changes, and rates are uniform within an album - 39 of 40
        // measured - so it is already gapless where that matters. Where it does reopen, the
        // boundary is between two different records and a gap there is no loss.
        args.push("--gapless-audio=weak".into());
        // The next track is opened while the current one plays, so that boundary is not a
        // network round trip. Gapless relies on the device buffer lasting until the next
        // file starts, and ours arrive over http.
        args.push("--prefetch-playlist=yes".into());
        // Audio alone would leave mpv with nothing to draw on and no way to be seen.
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
    // Last, so where they collide with ours the user's win, and before the url, which
    // mpv takes as the thing to play rather than as an option.
    args.extend(settings.args.iter().cloned());
    // After the user's, and appending rather than setting: the token is not a
    // preference to be overridden, and without it the server refuses to serve. mpv
    // fetches the file and every segment of a conversion itself, so whatever the server
    // answers those by has to travel with mpv and not only with our own asking.
    for header in open.headers {
        args.push(format!("--http-header-fields-append={header}"));
    }
    // The sidecar is this file's alone. Given plainly, `--sub-file` is global like the
    // rest, and every file after it - the next episode, or this one on other tracks -
    // would open with this subtitle as well as its own. mpv's per-file group keeps it to
    // the one url.
    match open.sidecar {
        Some(sidecar) => args.extend([
            "--{".into(),
            format!("--sub-file={sidecar}"),
            open.url.into(),
            "--}".into(),
        ]),
        None => args.push(open.url.into()),
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Which way each file is told about headers, against what mpv was launched with.
    #[test]
    fn a_file_says_only_how_its_headers_differ_from_the_launch() {
        let token = || vec!["Authorization: MediaBrowser Client=\"p\", Token=\"T\"".to_string()];
        let none: Vec<String> = Vec::new();
        let profile = "X-Plex-Client-Profile-Name: Plex Home Theater".to_string();
        let both = [token(), vec![profile.clone()]].concat();

        // The same as the launch: nothing to say.
        assert_eq!(per_file(&token(), &token()), None);
        assert_eq!(per_file(&none, &none), None);
        // Wanting none clears whatever the launch set, for this file only.
        assert_eq!(
            per_file(&token(), &none),
            Some(("http-header-fields", String::new()))
        );
        // Launched with none, wanting one: added whole, commas and all.
        assert_eq!(
            per_file(&none, &token()),
            Some(("http-header-fields-append", token()[0].clone()))
        );
        // One more than the launch: only the extra one.
        assert_eq!(
            per_file(&token(), &both),
            Some(("http-header-fields-append", profile))
        );
        // Different altogether cannot be said per file, and is left as launched.
        assert_eq!(per_file(&both, &token()), None);
    }

    fn event(line: &str) -> Option<Event> {
        parse(&serde_json::from_str(line).expect("valid json"))
    }

    /// Signalling mpv is not the same as being rid of it: until the process has been
    /// collected it is still listed, and a cast target that claims to have stopped while
    /// an mpv of its own is still there has not stopped.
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
            socket: std::env::temp_dir().join("shelfmpv-quit-test.sock"),
        };

        mpv.quit().await;

        // `Ok(None)` is "still running": the signal went out but nothing waited for it.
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

    /// mpv answers "nothing" for a moment after its socket opens, and anything it says
    /// meanwhile is still said once the waiting is over.
    #[tokio::test]
    async fn waiting_for_mpv_to_start_keeps_what_it_said_meanwhile() {
        let (ours, theirs) = UnixStream::pair().expect("a socket pair");
        let mpv = tokio::spawn(async move {
            let (reader, mut writer) = theirs.into_split();
            let mut asked = BufReader::new(reader).lines();
            let answers = [
                "{\"event\":\"seek\"}\n{\"request_id\":7,\"error\":\"success\",\"data\":-1}\n",
                "{\"request_id\":7,\"error\":\"success\",\"data\":0}\n",
            ];
            // Hangs up after the last answer, so a question too many is not answered.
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
        assert_eq!(event(r#"{"event":"start-file"}"#), None);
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

    /// As mpv 0.41 reports a url that would not open.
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

    /// mpv reads later options over earlier ones, so anything the user asked for has to
    /// come after ours; the url has to stay last or mpv takes an option as the file.
    #[test]
    fn extra_arguments_land_after_our_own_and_before_the_url() {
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
        assert_eq!(
            args.last().map(String::as_str),
            Some("http://server:32400/album.flac")
        );
    }

    #[test]
    fn the_token_goes_in_a_header_the_user_cannot_clobber() {
        let settings = Settings {
            binary: "mpv".into(),
            args: vec!["--http-header-fields=User-Agent: mine".into()],
        };

        let args = args(
            &settings,
            std::path::Path::new("/tmp/shelfmpv.sock"),
            Open {
                headers: &["X-Plex-Token: SECRET".to_string()],
                sidecar: None,
                url: "http://server:32400/file.mkv",
                title: "Stalker",
                start_secs: 0.0,
                tracks: None,
                kind: Kind::Video,
                converted: false,
            },
        );

        // Appending, and after the user's own, so setting the same option does not
        // leave mpv with no way to authenticate.
        let ours = args
            .iter()
            .position(|a| a == "--http-header-fields-append=X-Plex-Token: SECRET")
            .expect("the token is passed to mpv");
        let theirs = args
            .iter()
            .position(|a| a == "--http-header-fields=User-Agent: mine")
            .expect("the extra argument is passed on");
        assert!(ours > theirs, "the token has to survive: {args:?}");
        assert!(
            !args.iter().any(|a| a.contains("X-Plex-Token=")),
            "the token must not reach mpv in a url: {args:?}"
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
    fn mpv_is_told_where_to_listen_what_to_call_it_and_what_to_open() {
        let args = launched(Kind::Video);
        assert!(args.contains(&"--input-ipc-server=/tmp/shelfmpv.sock".into()));
        assert!(args.contains(&"--force-media-title=Stalker".into()));
        assert!(args.contains(&"--no-terminal".into()));
        // The url goes last, so nothing that follows can be read as an option.
        assert_eq!(args.last().unwrap(), "http://server:32400/file.mkv");
    }

    /// mpv fetches the playlist and every segment of a converted stream itself, and the
    /// server answers those as whatever profile the request claims to be. A segment
    /// fetched without the claim is not the stream that was agreed.
    #[test]
    fn a_converted_stream_is_fetched_under_the_profile_it_was_agreed_as() {
        let args = args(
            &Settings::default(),
            std::path::Path::new("/tmp/shelfmpv.sock"),
            Open {
                headers: &[
                    "X-Plex-Token: SECRET".to_string(),
                    "X-Plex-Client-Profile-Name: Plex Home Theater".to_string(),
                ],
                sidecar: None,
                url: "http://server:32400/video/:/transcode/universal/start.m3u8?session=abc",
                title: "Stalker",
                start_secs: 0.0,
                tracks: None,
                kind: Kind::Video,
                converted: true,
            },
        );

        assert!(
            args.contains(
                &"--http-header-fields-append=X-Plex-Client-Profile-Name: Plex Home Theater".into()
            ),
            "{args:?}"
        );
        // Appended rather than set, so it joins the token instead of replacing it.
        assert!(
            args.contains(&"--http-header-fields-append=X-Plex-Token: SECRET".into()),
            "{args:?}"
        );
    }

    /// An album should play as one performance rather than as a list of files.
    #[test]
    fn music_is_launched_gapless_and_reading_ahead() {
        let args = launched(Kind::Music);
        assert!(args.contains(&"--gapless-audio=weak".into()), "{args:?}");
        // Not `yes`, which would resample a whole playlist to whatever the first track was.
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

    /// A conversion is only cut where its segments start, so mpv has to start reading
    /// before the resume point to decode its way onto it. A file as it stands has no such
    /// gaps and is read from where it was asked.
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

    /// The second sound track of the file is the only one in its conversion, and
    /// `--aid=2` there would play it silent.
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

    #[test]
    fn a_subtitle_that_is_its_own_file_is_handed_to_mpv_as_a_url() {
        let args = args(
            &Settings::default(),
            std::path::Path::new("/tmp/shelfmpv.sock"),
            Open {
                headers: &["X-Plex-Token: SECRET".to_string()],
                sidecar: Some("http://server:32400/subs.srt"),
                url: "http://server:32400/file.mkv",
                title: "Stalker",
                start_secs: 0.0,
                tracks: Some(&Tracks {
                    audio: Some(1),
                    subtitle: crate::playback::Subtitle::External(
                        "http://server:32400/subs.srt".into(),
                    ),
                    ids: Default::default(),
                }),
                kind: Kind::Video,
                converted: false,
            },
        );
        assert_eq!(
            args[args.len() - 4..],
            [
                "--{",
                "--sub-file=http://server:32400/subs.srt",
                "http://server:32400/file.mkv",
                "--}",
            ],
            "for this file only, not every one after it"
        );
    }
}
