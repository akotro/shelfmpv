//! How far through something the viewer is, and telling the server about it.
//!
//! Neutral: a position in milliseconds and a state, which is all either server wants
//! said. How that reaches the wire - one parameterised call on Plex, three separate ones
//! on Jellyfin - is the backend's business.

/// What the player is doing, as far as the server needs to know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Playing,
    Paused,
    Stopped,
}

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
}

impl Playing {
    pub fn new(id: String, key: String) -> Self {
        Self {
            id,
            key,
            session_id: uuid::Uuid::new_v4().to_string(),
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
