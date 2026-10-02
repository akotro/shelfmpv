//! Progress reporting. This is what makes a watch on shelfmpv show up everywhere else
//! Plex is signed in.
//!
//! The two verbs are `Server`'s own rather than free functions, because every backend has
//! to offer them and a caller should not have to know whose progress it is reporting. They
//! live here instead of beside the rest of `Server` so that everything Plex spells for
//! itself - the identifier, the state names, the queue coordinates it wants handed back -
//! stays in one place.

use anyhow::Result;

use crate::media::progress::{Playing, Report, State};

use super::Server;

const LIBRARY_IDENTIFIER: &str = "com.plexapp.plugins.library";

/// Where an item sits in the server's play queue. Controllers are told this so the
/// "up next" list they show is the one the player is actually working through, rather
/// than a guess assembled from the item alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot {
    pub queue_id: i64,
    pub version: i64,
    pub item_id: i64,
}

impl Server {
    /// Tell the server where the viewer has got to.
    ///
    /// How the file was settled is not needed: Plex knows its own conversions by the
    /// session identifier, and the rest from the item.
    pub async fn report(&self, item: &Playing, report: Report) -> Result<()> {
        tracing::debug!(
            rating_key = %item.id,
            state = state_name(report.state),
            time_ms = report.time_ms,
            "timeline"
        );
        self.get("/:/timeline")
            .header("X-Plex-Session-Identifier", &item.session_id)
            .query(&[
                ("ratingKey", item.id.as_str()),
                ("key", item.key.as_str()),
                ("identifier", LIBRARY_IDENTIFIER),
                ("state", state_name(report.state)),
                ("time", &report.time_ms.to_string()),
                ("duration", &report.duration_ms.to_string()),
            ])
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    /// Mark watched (`watched = true`) or unwatched.
    pub async fn mark(&self, id: &str, watched: bool) -> Result<()> {
        let path = if watched {
            "/:/scrobble"
        } else {
            "/:/unscrobble"
        };
        tracing::debug!(rating_key = %id, path, "scrobble");
        self.get(path)
            .query(&[("key", id), ("identifier", LIBRARY_IDENTIFIER)])
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }
}

/// Plex's own words for what the player is doing.
fn state_name(state: State) -> &'static str {
    match state {
        // Plex tells a start from a tick by the session id being new to it.
        State::Started | State::Playing => "playing",
        State::Paused => "paused",
        State::Stopped => "stopped",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_use_the_names_plex_expects() {
        assert_eq!(state_name(State::Started), "playing");
        assert_eq!(state_name(State::Playing), "playing");
        assert_eq!(state_name(State::Paused), "paused");
        assert_eq!(state_name(State::Stopped), "stopped");
    }
}
