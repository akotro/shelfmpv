//! What a server's change feed amounts to, once the shape of the frames is off it.
//!
//! Plex publishes server-sent events and Jellyfin a WebSocket, and the two say almost the
//! same handful of things in entirely different words. Reading the frames is each
//! backend's own business; deciding what is worth waking the app for is not, so the news
//! and the quiet window that rations it live here.

use std::time::Duration;

use tokio::time::Instant;

/// A scan finishes in a burst, and one refresh covers the lot of it.
pub const QUIET: Duration = Duration::from_secs(2);

/// What a frame says has moved on, where it says anything at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum News {
    /// Something we show has settled on a new value - a stop, or a finished scan.
    Settled,
    /// A session is part way through. It arrives for as long as anybody is watching
    /// anything, which is why it is told apart from news that settles something.
    Playing,
}

/// The quiet window, kept per kind of news rather than shared.
///
/// A session reports itself every few seconds, so one shared window would let heartbeats
/// swallow the stop that follows them - and the stop is the one every other screen is
/// waiting for, because it is what settles a view offset.
#[derive(Default)]
pub struct Debounce {
    settled: Option<Instant>,
    playing: Option<Instant>,
}

impl Debounce {
    /// The news worth passing on, or nothing where news of the same kind went out too
    /// recently to be worth repeating. `now` is passed in so the rule can be tested
    /// without waiting for it.
    pub fn admit(&mut self, news: News, now: Instant) -> Option<News> {
        let last = match news {
            News::Settled => &mut self.settled,
            News::Playing => &mut self.playing,
        };
        if last.is_some_and(|at| now.duration_since(at) < QUIET) {
            return None;
        }
        *last = Some(now);
        Some(news)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The two quiet windows are separate. A session reports itself every few seconds, and
    /// with one shared window the heartbeat arriving just before a stop would swallow it -
    /// losing the only notification that tells every other screen its offsets have moved.
    #[test]
    fn a_heartbeat_does_not_swallow_the_stop_that_follows_it() {
        let mut debounce = Debounce::default();
        let now = Instant::now();

        assert_eq!(debounce.admit(News::Playing, now), Some(News::Playing));
        // Well inside the quiet window, and still admitted, because it is other news.
        assert_eq!(debounce.admit(News::Settled, now), Some(News::Settled));
    }

    /// Within its own window, news of a kind already sent is dropped - that is what keeps a
    /// session's few-second heartbeat from redrawing the screen at that rate.
    #[test]
    fn news_of_a_kind_already_sent_waits_for_the_quiet_window_to_pass() {
        let mut debounce = Debounce::default();
        let now = Instant::now();

        assert!(debounce.admit(News::Playing, now).is_some());
        assert!(debounce.admit(News::Playing, now + QUIET / 2).is_none());
        assert!(debounce.admit(News::Playing, now + QUIET).is_some());
    }
}
