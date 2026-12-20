use anyhow::Result;

use crate::media::progress::{Playing, Report, State};

use super::Server;

const LIBRARY_IDENTIFIER: &str = "com.plexapp.plugins.library";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot {
    pub queue_id: i64,
    pub version: i64,
    pub item_id: i64,
}

impl Server {
    pub async fn report(&self, item: &Playing, report: Report) -> Result<()> {
        tracing::debug!(
            rating_key = %item.id,
            state = state_name(report.state),
            time_ms = report.time_ms,
            "timeline"
        );
        self.get("/:/timeline")?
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

    pub async fn mark(&self, id: &str, watched: bool) -> Result<()> {
        let path = if watched {
            "/:/scrobble"
        } else {
            "/:/unscrobble"
        };
        tracing::debug!(rating_key = %id, path, "scrobble");
        self.get(path)?
            .query(&[("key", id), ("identifier", LIBRARY_IDENTIFIER)])
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }
}

fn state_name(state: State) -> &'static str {
    match state {
        // Plex distinguishes a start from a tick by the session id being new to it.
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
