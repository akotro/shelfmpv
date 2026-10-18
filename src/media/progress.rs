#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Jellyfin needs the start told apart from the ticks: it is what puts a play in Now Playing.
    Started,
    Playing,
    Paused,
    Stopped,
}

use std::sync::Arc;

use super::{Method, Pick};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    pub state: State,
    pub time_ms: i64,
    pub duration_ms: i64,
}

/// `session_id` is fresh per item, not per playback: the server tells two plays of one
/// episode apart by it. Identify a playback by `Epoch`, not this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Playing {
    pub id: String,
    pub key: String,
    pub session_id: String,
    pub settled: Settled,
    pub slot: Option<String>,
    pub queue: Arc<[Placed]>,
    pub picked: Picked,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Picked {
    pub audio: Option<String>,
    pub subtitle: Option<Pick>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placed {
    pub id: String,
    pub slot: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settled {
    pub play_session: Option<String>,
    pub source: Option<String>,
    pub method: Option<Method>,
}

impl Playing {
    pub fn new(id: String, key: String) -> Self {
        Self {
            id,
            key,
            session_id: uuid::Uuid::new_v4().to_string(),
            settled: Settled::default(),
            slot: None,
            queue: Arc::from([]),
            picked: Picked::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_playback_gets_its_own_session_id() {
        let first = Playing::new("1".into(), "/library/metadata/1".into());
        let second = Playing::new("1".into(), "/library/metadata/1".into());

        assert_ne!(first.session_id, second.session_id);
        uuid::Uuid::parse_str(&first.session_id).expect("session id should be a uuid");
    }
}
