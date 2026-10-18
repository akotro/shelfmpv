use std::time::Duration;

use tokio::time::Instant;

pub const QUIET: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum News {
    Settled,
    Playing,
}

#[derive(Default)]
pub struct Debounce {
    settled: Option<Instant>,
    playing: Option<Instant>,
}

impl Debounce {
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

    #[test]
    fn a_heartbeat_does_not_swallow_the_stop_that_follows_it() {
        let mut debounce = Debounce::default();
        let now = Instant::now();

        assert_eq!(debounce.admit(News::Playing, now), Some(News::Playing));
        assert_eq!(debounce.admit(News::Settled, now), Some(News::Settled));
    }

    #[test]
    fn news_of_a_kind_already_sent_waits_for_the_quiet_window_to_pass() {
        let mut debounce = Debounce::default();
        let now = Instant::now();

        assert!(debounce.admit(News::Playing, now).is_some());
        assert!(debounce.admit(News::Playing, now + QUIET / 2).is_none());
        assert!(debounce.admit(News::Playing, now + QUIET).is_some());
    }
}
