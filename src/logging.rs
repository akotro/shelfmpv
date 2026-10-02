//! Where logs go, and the few hundred of them the TUI keeps to hand.
//!
//! Anything written to the terminal while the TUI owns it lands on top of the frame
//! ratatui last drew and stays there until something draws over it, which is why a
//! single warning smears the screen. So the browsing session writes its logs to a file
//! and keeps the recent ones in memory for the log pane to show, while the commands
//! that print to the terminal anyway carry on writing to stderr.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context as Layers, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

/// How far the pane can look back. Enough for a session's worth of warnings without the
/// buffer being something anyone has to think about.
const KEPT: usize = 500;

/// A log file past this size is started again rather than appended to, so leaving
/// shelfmpv on a debug filter cannot quietly fill a disk.
const ROOM: u64 = 8 * 1024 * 1024;

/// Where the TUI's logs are written, as the `log_file` setting asks for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sink {
    File(PathBuf),
    /// The old behaviour, for anyone who would rather redirect it themselves. The TUI
    /// draws over it, so this is only useful with `2>` pointing somewhere.
    Stderr,
    /// Kept in memory for the pane and nowhere else.
    Off,
}

/// Read the `log_file` setting. A path is a path; `-` is stderr; nothing at all, `off`
/// or `none` keeps the records in memory only.
pub fn sink(setting: &str) -> Sink {
    match setting.trim() {
        "-" => Sink::Stderr,
        "" | "off" | "none" => Sink::Off,
        path => Sink::File(PathBuf::from(path)),
    }
}

/// Where logs go when nobody says otherwise: beside the other state this machine keeps,
/// rather than in the config directory, which is for what someone wrote by hand.
pub fn default_file() -> PathBuf {
    directories::ProjectDirs::from("dev", "shelfmpv", "shelfmpv")
        .map(|dirs| {
            dirs.state_dir()
                .unwrap_or_else(|| dirs.cache_dir())
                .to_path_buf()
        })
        .unwrap_or_else(std::env::temp_dir)
        .join("shelfmpv.log")
}

/// One line of log, as the pane shows it.
#[derive(Debug, Clone)]
pub struct Record {
    pub level: Level,
    /// The module it came from, `shelfmpv::cast` and the like.
    pub target: String,
    /// The message and whatever fields came with it, run together as one line.
    pub message: String,
    at: Instant,
}

impl Record {
    /// Said just now, by whatever is passed here rather than by the tracing machinery.
    /// What shelfmpv itself has to say about its own logging goes through this, and so
    /// does anything that puts a record in front of the pane without an event behind it.
    pub fn said(level: Level, target: &str, message: String) -> Self {
        Self {
            level,
            target: target.to_string(),
            message,
            at: Instant::now(),
        }
    }

    /// How long ago it was said. The file carries the wall clock; on screen, next to a
    /// frame that is redrawn constantly, "how long ago" is what anyone is asking.
    pub fn age(&self) -> Duration {
        self.at.elapsed()
    }
}

/// The recent logs, shared between whatever is recording them and the pane that shows
/// them. Cheap to clone, and empty by default, so tests need not set logging up at all.
#[derive(Clone, Default)]
pub struct Records {
    kept: Arc<Mutex<Kept>>,
    /// Where the same lines are also being written, for the pane to name.
    file: Option<Arc<Path>>,
}

#[derive(Default)]
struct Kept {
    records: VecDeque<Record>,
    /// Warnings and errors since the start, counted rather than found by looking,
    /// because the buffer forgets the old ones and the count is what says whether
    /// anything has gone wrong while nobody was looking.
    alarming: u64,
}

impl Records {
    fn with_file(path: &Path) -> Self {
        Self {
            kept: Arc::default(),
            file: Some(Arc::from(path)),
        }
    }

    /// The records as they stand, oldest first.
    pub fn all(&self) -> Vec<Record> {
        self.held().records.iter().cloned().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.held().records.is_empty()
    }

    /// Warnings and errors since the start, including ones the buffer has forgotten.
    pub fn alarming(&self) -> u64 {
        self.held().alarming
    }

    pub fn file(&self) -> Option<&Path> {
        self.file.as_deref()
    }

    pub fn record(&self, record: Record) {
        let mut kept = self.held();
        if record.level <= Level::WARN {
            kept.alarming += 1;
        }
        kept.records.push_back(record);
        while kept.records.len() > KEPT {
            kept.records.pop_front();
        }
    }

    /// A poisoned lock is a panic somewhere else, and losing the logs is the worst
    /// possible moment to make a second one out of it.
    fn held(&self) -> std::sync::MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(|held| held.into_inner())
    }

    fn note(&self, message: String) {
        self.record(Record::said(Level::ERROR, env!("CARGO_PKG_NAME"), message));
    }
}

impl<S: Subscriber> Layer<S> for Records {
    fn on_event(&self, event: &Event<'_>, _: Layers<'_, S>) {
        let mut said = Said::default();
        event.record(&mut said);

        self.record(Record {
            level: *event.metadata().level(),
            target: event.metadata().target().to_string(),
            message: said.line(),
            at: Instant::now(),
        });
    }
}

/// An event's message and its fields, flattened into the one line a list row can hold.
#[derive(Default)]
struct Said {
    message: String,
    fields: String,
}

impl Said {
    fn line(self) -> String {
        format!("{}{}", self.message, self.fields)
    }
}

impl Visit for Said {
    fn record_str(&mut self, field: &Field, value: &str) {
        // Quoted by the `Debug` path, which is right for a field and wrong for the
        // message, since the message is the sentence.
        match field.name() {
            "message" => self.message = value.to_string(),
            _ => self.record_debug(field, &value),
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        match field.name() {
            "message" => self.message = format!("{value:?}"),
            // What the `log` crate's own records carry: the file and line are already
            // in the metadata, and neither belongs in a one-line summary.
            name if name.starts_with("log.") => {}
            name => {
                let _ = write!(self.fields, " {name}={value:?}");
            }
        }
    }
}

/// Logging for the commands that print to the terminal anyway.
pub fn to_stderr(filter: &str) -> Result<()> {
    tracing_subscriber::registry()
        .with(parse(filter)?)
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
        .init();
    Ok(())
}

/// Logging for the browsing session: kept in memory for the pane, and written wherever
/// `sink` says, which is deliberately not the screen.
pub fn in_app(filter: &str, sink: Sink) -> Result<Records> {
    // Parsed before anything is opened, so a filter nobody can read still fails while
    // the terminal is ours to say so on.
    let filter = parse(filter)?;

    let records = match &sink {
        Sink::File(path) => Records::with_file(path),
        _ => Records::default(),
    };
    let file = match &sink {
        Sink::File(path) => Some(
            tracing_subscriber::fmt::layer()
                // A file is read later, by something that shows the escapes rather than
                // acting on them.
                .with_ansi(false)
                .with_writer(Appending::to(path.clone(), records.clone())),
        ),
        _ => None,
    };
    let stderr = matches!(sink, Sink::Stderr)
        .then(|| tracing_subscriber::fmt::layer().with_writer(std::io::stderr));

    tracing_subscriber::registry()
        .with(filter)
        .with(records.clone())
        .with(file)
        .with(stderr)
        .init();
    Ok(records)
}

fn parse(filter: &str) -> Result<EnvFilter> {
    // Parsed strictly: the lossy parse drops what it cannot read, which would mean a
    // typo in the filter quietly producing no logs at all.
    EnvFilter::builder()
        .parse(filter)
        .with_context(|| format!("{filter:?} is not a usable log filter"))
}

/// The log file, opened when there is first something to put in it. A filter that lets
/// nothing through therefore leaves no file behind, and a run that logs nothing does not
/// touch the disk.
#[derive(Clone)]
struct Appending {
    state: Arc<Mutex<Opening>>,
    /// Where to complain if the file cannot be opened, since the terminal is not
    /// available to complain on and the pane is exactly where someone would look.
    records: Records,
}

enum Opening {
    Waiting(PathBuf),
    Open(std::fs::File),
    /// Already complained about once. Trying again every line would fill the pane with
    /// the same sentence.
    Failed,
}

impl Appending {
    fn to(path: PathBuf, records: Records) -> Self {
        Self {
            state: Arc::new(Mutex::new(Opening::Waiting(path))),
            records,
        }
    }
}

/// Appended to, so that what a previous run logged is still there to read, until the
/// file has grown past what anyone would want to open.
fn open(path: &Path) -> std::io::Result<std::fs::File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let outgrown = std::fs::metadata(path).is_ok_and(|file| file.len() > ROOM);
    std::fs::OpenOptions::new()
        .create(true)
        .append(!outgrown)
        .write(true)
        .truncate(outgrown)
        .open(path)
}

impl std::io::Write for Appending {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut state = self.state.lock().unwrap_or_else(|held| held.into_inner());

        if let Opening::Waiting(path) = &*state {
            *state = match open(path) {
                Ok(file) => Opening::Open(file),
                Err(e) => {
                    self.records.note(format!(
                        "logs are not being written to {}: {e}",
                        path.display()
                    ));
                    Opening::Failed
                }
            };
        }

        if let Opening::Open(file) = &mut *state {
            // A write that fails is not worth a second complaint per line, and there is
            // nowhere to make it that would not be over the top of the screen.
            let _ = file.write_all(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let mut state = self.state.lock().unwrap_or_else(|held| held.into_inner());
        if let Opening::Open(file) = &mut *state {
            let _ = file.flush();
        }
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Appending {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    fn recorded(records: &Records) -> Vec<String> {
        records
            .all()
            .into_iter()
            .map(|record| format!("{} {} {}", record.level, record.target, record.message))
            .collect()
    }

    /// The layer under a subscriber of its own, so these do not fight over the one
    /// global subscriber a process has.
    fn while_recording(f: impl FnOnce()) -> Records {
        let records = Records::default();
        let subscriber = tracing_subscriber::registry().with(records.clone());
        tracing::subscriber::with_default(subscriber, f);
        records
    }

    #[test]
    fn an_event_is_kept_with_its_fields_run_into_the_message() {
        let records = while_recording(|| {
            tracing::warn!(key = "10713", "details: no such item");
        });

        assert_eq!(
            recorded(&records),
            ["WARN shelfmpv::logging::tests details: no such item key=\"10713\""]
        );
    }

    #[test]
    fn the_buffer_forgets_the_oldest_rather_than_growing_without_end() {
        let records = while_recording(|| {
            for i in 0..KEPT + 10 {
                tracing::info!("{i}");
            }
        });

        let lines = recorded(&records);
        assert_eq!(lines.len(), KEPT);
        assert!(
            lines[0].ends_with(" 10"),
            "the first ten are gone: {lines:?}"
        );
    }

    /// The buffer forgets, so a count found by looking through it would say a session
    /// had gone perfectly the moment enough was logged afterwards.
    #[test]
    fn warnings_are_counted_even_once_they_have_been_forgotten() {
        let records = while_recording(|| {
            tracing::error!("first");
            tracing::warn!("second");
            for i in 0..KEPT {
                tracing::info!("{i}");
            }
        });

        assert_eq!(records.alarming(), 2);
        assert!(
            records.all().iter().all(|r| r.level == Level::INFO),
            "the two alarming ones have been forgotten"
        );
    }

    #[test]
    fn the_setting_says_where_the_logs_go() {
        assert_eq!(
            sink("/tmp/shelfmpv.log"),
            Sink::File("/tmp/shelfmpv.log".into())
        );
        assert_eq!(sink("-"), Sink::Stderr);
        assert_eq!(sink("off"), Sink::Off);
        assert_eq!(sink("none"), Sink::Off);
        assert_eq!(sink("  "), Sink::Off);
    }

    #[test]
    fn a_file_is_only_opened_once_there_is_something_to_put_in_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("logs").join("shelfmpv.log");
        let mut writer = Appending::to(path.clone(), Records::default());

        assert!(!path.exists(), "nothing logged, nothing written");

        writer.write_all(b"warning\n").expect("write");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "warning\n");
    }

    #[test]
    fn a_file_that_has_outgrown_its_room_is_started_again() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("shelfmpv.log");
        std::fs::write(&path, vec![b'x'; ROOM as usize + 1]).expect("an oversized log");

        let mut writer = Appending::to(path.clone(), Records::default());
        writer.write_all(b"fresh\n").expect("write");

        assert_eq!(std::fs::read_to_string(&path).expect("read"), "fresh\n");
    }

    /// The terminal belongs to the TUI, so a log file that cannot be opened has to say
    /// so somewhere the TUI can show it.
    #[test]
    fn a_log_file_that_cannot_be_opened_is_complained_about_in_the_pane() {
        let dir = tempfile::tempdir().expect("tempdir");
        let blocked = dir.path().join("file");
        std::fs::write(&blocked, "not a directory").expect("write");

        let records = Records::default();
        let mut writer = Appending::to(blocked.join("shelfmpv.log"), records.clone());
        writer.write_all(b"warning\n").expect("write");
        writer.write_all(b"another\n").expect("write");

        let lines = recorded(&records);
        assert_eq!(lines.len(), 1, "complained about once, not per line");
        assert!(
            lines[0].contains("logs are not being written to"),
            "{lines:?}"
        );
    }

    #[test]
    fn a_filter_nobody_can_read_is_refused_rather_than_silently_dropped() {
        let refused = parse("shelfmpv=notalevel").expect_err("not a level");

        assert!(format!("{refused:#}").contains("not a usable log filter"));
    }
}
