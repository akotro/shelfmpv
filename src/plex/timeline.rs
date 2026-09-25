//! Progress reporting. This is what makes a watch on plexmpv show up everywhere else
//! Plex is signed in.

use anyhow::Result;

use super::Server;

const LIBRARY_IDENTIFIER: &str = "com.plexapp.plugins.library";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Playing,
    Paused,
    Stopped,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Playing => "playing",
            State::Paused => "paused",
            State::Stopped => "stopped",
        }
    }
}

/// One progress ping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    pub state: State,
    pub time_ms: i64,
    pub duration_ms: i64,
}

/// Where an item sits in the server's play queue. Controllers are told this so the
/// "up next" list they show is the one the player is actually working through, rather
/// than a guess assembled from the item alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Queued {
    pub queue_id: i64,
    pub version: i64,
    pub item_id: i64,
}

/// What is being watched. `session_id` is fresh per *item*, not per playback: it is made
/// with the `Entry`, so a season loaded into mpv's playlist has one each. That is what the
/// server wants - it tells two plays of the same episode apart - but it makes this the
/// wrong thing to identify a playback by, which is what `Epoch` is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub rating_key: String,
    pub key: String,
    pub session_id: String,
}

impl Item {
    pub fn new(rating_key: String, key: String) -> Self {
        Self {
            rating_key,
            key,
            session_id: uuid::Uuid::new_v4().to_string(),
        }
    }
}

pub async fn post(server: &Server, item: &Item, report: Report) -> Result<()> {
    tracing::debug!(
        rating_key = %item.rating_key,
        state = report.state.as_str(),
        time_ms = report.time_ms,
        "timeline"
    );
    server
        .get("/:/timeline")
        .header("X-Plex-Session-Identifier", &item.session_id)
        .query(&[
            ("ratingKey", item.rating_key.as_str()),
            ("key", item.key.as_str()),
            ("identifier", LIBRARY_IDENTIFIER),
            ("state", report.state.as_str()),
            ("time", &report.time_ms.to_string()),
            ("duration", &report.duration_ms.to_string()),
        ])
        .send()
        .await?
        .error_for_status()?;
    Ok(())
}

/// Mark watched (`watched = true`) or unwatched.
pub async fn scrobble(server: &Server, rating_key: &str, watched: bool) -> Result<()> {
    let path = if watched {
        "/:/scrobble"
    } else {
        "/:/unscrobble"
    };
    tracing::debug!(rating_key = %rating_key, path, "scrobble");
    server
        .get(path)
        .query(&[("key", rating_key), ("identifier", LIBRARY_IDENTIFIER)])
        .send()
        .await?
        .error_for_status()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_use_the_names_plex_expects() {
        assert_eq!(State::Playing.as_str(), "playing");
        assert_eq!(State::Paused.as_str(), "paused");
        assert_eq!(State::Stopped.as_str(), "stopped");
    }

    #[test]
    fn every_playback_gets_its_own_session_id() {
        let first = Item::new("1".into(), "/library/metadata/1".into());
        let second = Item::new("1".into(), "/library/metadata/1".into());

        assert_ne!(first.session_id, second.session_id);
        uuid::Uuid::parse_str(&first.session_id).expect("session id should be a uuid");
    }
}
