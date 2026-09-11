//! An mpv child process and its JSON IPC socket.
//!
//! Only property observation is used, never request/reply: everything plexmpv needs
//! (position, pause state, duration) arrives as an event, so command replies can be
//! parsed and dropped. That keeps the socket a plain event stream.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};

use crate::playback::Tracks;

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

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Event {
    TimePos(f64),
    Pause(bool),
    Duration(f64),
    PlaylistPos(i64),
    Aid(Track),
    Sid(Track),
    Seek,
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
}

impl Ipc {
    pub fn new(stream: UnixStream) -> Self {
        let (reader, writer) = stream.into_split();
        Self {
            lines: BufReader::new(reader).lines(),
            writer,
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

    /// Ask mpv to report the properties plexmpv cares about. Call this only once the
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
    pub async fn load(
        &mut self,
        url: &str,
        title: &str,
        start_secs: f64,
        tracks: Option<&Tracks>,
        index: Option<usize>,
    ) -> Result<()> {
        // `start` is set even at zero: the first episode's resume point is a global
        // `--start` on mpv's command line, so without this every queued episode would
        // seek to wherever that one was left off.
        let mut options = serde_json::Map::new();
        options.insert("force-media-title".into(), json!(title));
        options.insert("start".into(), json!(start_secs.to_string()));
        // Same reasoning as `start`: --aid/--sid are global, so a queued episode has to
        // state its own tracks or it inherits the first episode's.
        options.insert(
            "aid".into(),
            json!(tracks.map_or("auto".into(), Tracks::audio_arg)),
        );
        options.insert(
            "sid".into(),
            json!(tracks.map_or("auto".into(), Tracks::subtitle_arg)),
        );
        if let Some(url) = tracks.and_then(Tracks::sub_file) {
            options.insert("sub-files".into(), json!(url));
        }
        let (flag, index) = match index {
            Some(index) => ("insert-at", index as i64),
            None => ("append", -1),
        };
        self.send(json!(["loadfile", url, flag, index, options]))
            .await
    }

    pub async fn set_pause(&mut self, paused: bool) -> Result<()> {
        self.send(json!(["set_property", "pause", paused])).await
    }

    /// Next event worth acting on, or `None` once mpv closes the socket. Command
    /// replies and uninteresting events are skipped.
    pub async fn next(&mut self) -> Result<Option<Event>> {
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
    pub async fn spawn(
        url: &str,
        title: &str,
        start_secs: f64,
        tracks: Option<&Tracks>,
    ) -> Result<(Self, Ipc)> {
        let socket = std::env::temp_dir().join(format!("plexmpv-{}.sock", uuid::Uuid::new_v4()));
        let binary = std::env::var("PLEXMPV_MPV").unwrap_or_else(|_| "mpv".into());
        let mut command = Command::new(binary);
        command
            .arg(format!("--input-ipc-server={}", socket.display()))
            .arg(format!("--force-media-title={title}"))
            // Without this mpv writes over the TUI.
            .arg("--no-terminal")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        if start_secs > 0.0 {
            command.arg(format!("--start={start_secs}"));
        }
        if let Some(tracks) = tracks {
            command
                .arg(format!("--aid={}", tracks.audio_arg()))
                .arg(format!("--sid={}", tracks.subtitle_arg()));
            if let Some(url) = tracks.sub_file() {
                command.arg(format!("--sub-file={url}"));
            }
        }
        command.arg(url);

        let child = command
            .spawn()
            .context("could not start mpv - is it installed?")?;
        let mut mpv = Self { child, socket };

        // A bad url or a broken install makes mpv exit at once; without this race the
        // connect retry would sit there for its full timeout instead.
        let socket = mpv.socket.clone();
        let ipc = tokio::select! {
            ipc = Ipc::connect(&socket) => ipc?,
            status = mpv.child.wait() => match status {
                Ok(status) => bail!("mpv exited before it was ready ({status})"),
                Err(e) => return Err(e).context("could not wait on mpv"),
            },
        };
        Ok((mpv, ipc))
    }

    pub async fn wait(&mut self) -> Result<()> {
        self.child.wait().await?;
        Ok(())
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(line: &str) -> Option<Event> {
        parse(&serde_json::from_str(line).expect("valid json"))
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

    #[test]
    fn command_replies_and_other_events_are_skipped() {
        assert_eq!(
            event(r#"{"request_id":1,"error":"success","data":null}"#),
            None
        );
        assert_eq!(event(r#"{"event":"file-loaded"}"#), None);
        assert_eq!(event(r#"{"event":"end-file","reason":"eof"}"#), None);
        assert_eq!(
            event(r#"{"event":"property-change","id":99,"name":"volume","data":50}"#),
            None
        );
    }
}
