//! How far through something the viewer is, and telling the server about it.
//!
//! Neutral: a position in milliseconds and a state, which is all either server wants
//! said. How that reaches the wire - one parameterised call on Plex, three separate ones
//! on Jellyfin - is the backend's business.

/// What the player is doing, as far as the server needs to know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// The first word about a file: it has begun. Jellyfin keeps this apart from the
    /// ticks that follow, since it is what puts a play on everybody's Now Playing.
    Started,
    Playing,
    Paused,
    Stopped,
}

use std::sync::Arc;

use super::{Method, Pick};

/// One progress ping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    pub state: State,
    pub time_ms: i64,
    pub duration_ms: i64,
}

/// What is being watched. `session_id` is fresh per *item*, not per playback: it is made
/// with the `Entry`, so a season loaded into mpv's playlist has one each. That is what the
/// server wants - it tells two plays of the same episode apart - but it makes this the
/// wrong thing to identify a playback by, which is what `Epoch` is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Playing {
    pub id: String,
    pub key: String,
    pub session_id: String,
    /// How the server settled the file, for a server that wants reminding of it in every
    /// report. Empty until the file is settled.
    pub settled: Settled,
    /// This play's slot in the queue it is part of, and the whole of that queue, for a
    /// server that wants it repeated back so a controller can show what is up next.
    /// Shared, since every entry in the queue holds the same one and it is sent with
    /// every report.
    pub slot: Option<String>,
    pub queue: Arc<[Placed]>,
    /// The tracks this play is on, for a server that learns from the reports which ones
    /// the viewer likes. Filled in as each report is made, since mpv can change them.
    pub picked: Picked,
}

/// Tracks by the server's own ids. `None` where it is not known which, which tells the
/// server nothing rather than that there is no such track.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Picked {
    pub audio: Option<String>,
    pub subtitle: Option<Pick>,
}

/// One slot of a queue: which item, and the slot's own name, since an item can be in a
/// queue twice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placed {
    pub id: String,
    pub slot: String,
}

/// What Jellyfin wants repeated back about a file each time it is told how it is going:
/// the play it handed out, which version, and whether it is converting. Plex keeps all
/// of this itself and reads none of it.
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
