use std::collections::VecDeque;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::fmt::format::FmtSpan;
use tracing_subscriber::layer::{Context as Layers, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::Layer;

const KEPT: usize = 500;

const ROOM: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sink {
    File(PathBuf),
    Stderr,
    Off,
}

pub fn sink(setting: &str) -> Sink {
    match setting.trim() {
        "-" => Sink::Stderr,
        "" | "off" | "none" => Sink::Off,
        path => Sink::File(PathBuf::from(path)),
    }
}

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

#[derive(Debug, Clone)]
pub struct Record {
    pub level: Level,
    pub target: String,
    pub message: String,
    at: Instant,
}

impl Record {
    pub fn said(level: Level, target: &str, message: String) -> Self {
        Self {
            level,
            target: target.to_string(),
            message,
            at: Instant::now(),
        }
    }

    pub fn age(&self) -> Duration {
        self.at.elapsed()
    }
}

#[derive(Clone, Default)]
pub struct Records {
    kept: Arc<Mutex<Kept>>,
    file: Option<Arc<Path>>,
}

#[derive(Default)]
struct Kept {
    records: VecDeque<Record>,
    alarming: u64,
}

impl Records {
    fn with_file(path: &Path) -> Self {
        Self {
            kept: Arc::default(),
            file: Some(Arc::from(path)),
        }
    }

    pub fn all(&self) -> Vec<Record> {
        self.held().records.iter().cloned().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.held().records.is_empty()
    }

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
        match field.name() {
            "message" => self.message = value.to_string(),
            _ => self.record_debug(field, &value),
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        match field.name() {
            "message" => self.message = format!("{value:?}"),
            name if name.starts_with("log.") => {}
            name => {
                let _ = write!(self.fields, " {name}={value:?}");
            }
        }
    }
}

pub fn to_stderr(filter: &str) -> Result<()> {
    tracing_subscriber::registry()
        .with(parse(filter)?)
        .with(
            tracing_subscriber::fmt::layer()
                .with_span_events(FmtSpan::CLOSE)
                .with_writer(std::io::stderr),
        )
        .init();
    Ok(())
}

pub fn in_app(filter: &str, sink: Sink) -> Result<Records> {
    let filter = parse(filter)?;

    let records = match &sink {
        Sink::File(path) => Records::with_file(path),
        _ => Records::default(),
    };
    let file = match &sink {
        Sink::File(path) => writer(path, &records).map(|file| {
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_span_events(FmtSpan::CLOSE)
                .with_writer(file)
        }),
        _ => None,
    };
    let stderr = matches!(sink, Sink::Stderr).then(|| {
        tracing_subscriber::fmt::layer()
            .with_span_events(FmtSpan::CLOSE)
            .with_writer(std::io::stderr)
    });

    tracing_subscriber::registry()
        .with(filter)
        .with(records.clone())
        .with(file)
        .with(stderr)
        .init();
    Ok(records)
}

fn parse(filter: &str) -> Result<Targets> {
    let targets: Targets = filter
        .parse()
        .with_context(|| format!("{filter:?} is not a usable log filter"))?;
    // It logs the event socket's request whole, Jellyfin token included.
    Ok(targets.with_target("tungstenite::handshake::client", LevelFilter::OFF))
}

fn writer(path: &Path, records: &Records) -> Option<Mutex<std::fs::File>> {
    match open(path) {
        Ok(file) => Some(Mutex::new(file)),
        Err(e) => {
            records.note(format!(
                "logs are not being written to {}: {e}",
                path.display()
            ));
            None
        }
    }
}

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
    fn a_file_that_has_outgrown_its_room_is_started_again() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("shelfmpv.log");
        std::fs::write(&path, vec![b'x'; ROOM as usize + 1]).expect("an oversized log");

        let mut file = open(&path).expect("open");
        file.write_all(b"fresh\n").expect("write");

        assert_eq!(std::fs::read_to_string(&path).expect("read"), "fresh\n");
    }

    #[test]
    fn a_log_file_that_cannot_be_opened_is_complained_about_in_the_pane() {
        let dir = tempfile::tempdir().expect("tempdir");
        let blocked = dir.path().join("file");
        std::fs::write(&blocked, "not a directory").expect("write");

        let records = Records::default();
        assert!(writer(&blocked.join("shelfmpv.log"), &records).is_none());

        let lines = recorded(&records);
        assert_eq!(lines.len(), 1);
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
