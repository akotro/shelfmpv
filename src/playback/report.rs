//! Turning mpv's event stream into progress pings, at the pace the server expects.

use std::time::{Duration, Instant};

use crate::media::progress::{Report, State};
use crate::mpv;

/// How often the server is told about an unchanged, still-playing session, unless it
/// asks for another pace.
const HEARTBEAT: Duration = Duration::from_secs(10);

/// Turns a stream of mpv events into progress pings. Pure, so the pacing rules can be
/// tested without a player or a server.
pub struct Reporter {
    position_ms: i64,
    duration_ms: i64,
    paused: bool,
    last_post: Option<Instant>,
    heartbeat: Duration,
}

impl Reporter {
    pub fn new(position_ms: i64, duration_ms: i64) -> Self {
        Self {
            position_ms,
            duration_ms,
            paused: false,
            last_post: None,
            heartbeat: HEARTBEAT,
        }
    }

    /// Report an unchanged session this often instead.
    pub fn every(mut self, heartbeat: Duration) -> Self {
        self.heartbeat = heartbeat;
        self
    }

    pub fn position_ms(&self) -> i64 {
        self.position_ms
    }

    pub fn duration_ms(&self) -> i64 {
        self.duration_ms
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    /// The ping this event calls for, if any.
    pub fn on_event(&mut self, event: mpv::Event, now: Instant) -> Option<Report> {
        match event {
            mpv::Event::Duration(secs) => {
                self.duration_ms = to_ms(secs);
                None
            }
            mpv::Event::TimePos(secs) => {
                self.position_ms = to_ms(secs);
                let due = match self.last_post {
                    Some(last) => now.duration_since(last) >= self.heartbeat,
                    None => true,
                };
                (!self.paused && due).then(|| self.post(State::Playing, now))
            }
            // mpv repeats the current pause state on observe, so only edges report.
            mpv::Event::Pause(paused) if paused != self.paused => {
                self.paused = paused;
                let state = if paused {
                    State::Paused
                } else {
                    State::Playing
                };
                Some(self.post(state, now))
            }
            // The session deals with these; none of them move the clock.
            mpv::Event::Pause(_)
            | mpv::Event::PlaylistPos(_)
            | mpv::Event::Aid(_)
            | mpv::Event::Sid(_)
            | mpv::Event::Loaded
            | mpv::Event::Failed(_)
            | mpv::Event::Ended => None,
            mpv::Event::Seek => Some(self.post(self.state(), now)),
        }
    }

    /// The ping a quiet stretch calls for, if any. mpv says nothing while paused, but
    /// the server takes a play it has not heard from in a while to be over, so a paused
    /// play still reports on the heartbeat, as Jellyfin's and Plex's own players do.
    /// Nothing is said before the first report, since until then no play has started.
    pub fn tick(&mut self, now: Instant) -> Option<Report> {
        let last = self.last_post?;
        (now.duration_since(last) >= self.heartbeat).then(|| self.post(self.state(), now))
    }

    pub fn stopped(&self) -> Report {
        Report {
            state: State::Stopped,
            time_ms: self.position_ms,
            duration_ms: self.duration_ms,
        }
    }

    fn state(&self) -> State {
        if self.paused {
            State::Paused
        } else {
            State::Playing
        }
    }

    /// The first report about a file says it started, whatever prompted it. That is not
    /// always a position: mpv seeks by itself as a file opens, before it has played any of
    /// it, and that seek is reported too.
    fn post(&mut self, state: State, now: Instant) -> Report {
        let state = match (self.last_post.replace(now), state) {
            (None, State::Playing) => State::Started,
            (_, state) => state,
        };
        Report {
            state,
            time_ms: self.position_ms,
            duration_ms: self.duration_ms,
        }
    }
}

pub(super) fn to_ms(secs: f64) -> i64 {
    if secs.is_finite() && secs > 0.0 {
        (secs * 1000.0) as i64
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::playback::fixtures::*;

    #[test]
    fn the_seek_a_file_opens_with_is_what_says_it_started() {
        let now = Instant::now();
        let mut reporter = Reporter::new(0, 0);

        let first = reporter.on_event(mpv::Event::Seek, now);
        let then = reporter.on_event(mpv::Event::TimePos(0.04), now);

        assert_eq!(first.map(|r| r.state), Some(State::Started));
        assert_eq!(then, None, "not due yet");
    }

    #[test]
    fn the_first_position_reports_immediately_so_plex_knows_playback_started() {
        let now = Instant::now();
        let mut reporter = Reporter::new(0, 0);

        let report = reporter.on_event(mpv::Event::TimePos(1.0), now);

        assert_eq!(
            report,
            Some(Report {
                state: State::Started,
                time_ms: 1000,
                duration_ms: 0
            })
        );
    }

    #[test]
    fn positions_report_on_a_heartbeat_not_on_every_tick() {
        let base = Instant::now();
        let mut reporter = Reporter::new(0, 0);

        reporter.on_event(mpv::Event::TimePos(0.0), base);
        assert_eq!(
            reporter.on_event(mpv::Event::TimePos(1.0), at(base, 1)),
            None
        );
        assert_eq!(
            reporter.on_event(mpv::Event::TimePos(5.0), at(base, 5)),
            None
        );

        let report = reporter.on_event(mpv::Event::TimePos(10.0), at(base, 10));
        assert_eq!(report.map(|r| r.time_ms), Some(10_000));

        assert_eq!(
            reporter.on_event(mpv::Event::TimePos(11.0), at(base, 11)),
            None,
            "the heartbeat should restart after a post"
        );
    }

    #[test]
    fn pausing_and_resuming_report_immediately() {
        let base = Instant::now();
        let mut reporter = Reporter::new(0, 0);
        reporter.on_event(mpv::Event::TimePos(30.0), base);

        let paused = reporter.on_event(mpv::Event::Pause(true), at(base, 1));
        assert_eq!(paused.map(|r| r.state), Some(State::Paused));

        let resumed = reporter.on_event(mpv::Event::Pause(false), at(base, 2));
        assert_eq!(resumed.map(|r| r.state), Some(State::Playing));
    }

    #[test]
    fn a_repeated_pause_state_is_not_reported_twice() {
        let base = Instant::now();
        let mut reporter = Reporter::new(0, 0);

        // mpv sends the current value as soon as the property is observed.
        assert_eq!(reporter.on_event(mpv::Event::Pause(false), base), None);

        reporter.on_event(mpv::Event::Pause(true), base);
        assert_eq!(reporter.on_event(mpv::Event::Pause(true), base), None);
    }

    #[test]
    fn nothing_is_reported_while_paused_even_as_time_arrives() {
        let base = Instant::now();
        let mut reporter = Reporter::new(0, 0);
        reporter.on_event(mpv::Event::TimePos(0.0), base);
        reporter.on_event(mpv::Event::Pause(true), base);

        assert_eq!(
            reporter.on_event(mpv::Event::TimePos(60.0), at(base, 60)),
            None
        );
        assert_eq!(reporter.position_ms(), 60_000, "position still tracks");
    }

    #[test]
    fn a_paused_play_is_still_reported_on_the_heartbeat() {
        let base = Instant::now();
        let mut reporter = Reporter::new(0, 0);
        reporter.on_event(mpv::Event::TimePos(30.0), base);
        reporter.on_event(mpv::Event::Pause(true), at(base, 1));

        assert_eq!(reporter.tick(at(base, 5)), None, "not due yet");
        assert_eq!(
            reporter.tick(at(base, 11)),
            Some(Report {
                state: State::Paused,
                time_ms: 30_000,
                duration_ms: 0
            })
        );
        assert_eq!(
            reporter.tick(at(base, 12)),
            None,
            "the heartbeat should restart after a post"
        );
    }

    #[test]
    fn a_quiet_clock_says_nothing_before_the_play_has_started() {
        let base = Instant::now();
        let mut reporter = Reporter::new(0, 0);

        assert_eq!(reporter.tick(at(base, 600)), None);
    }

    #[test]
    fn a_seek_reports_at_once_and_keeps_the_current_state() {
        let base = Instant::now();
        let mut reporter = Reporter::new(0, 0);
        reporter.on_event(mpv::Event::TimePos(5.0), base);

        let seeked = reporter.on_event(mpv::Event::TimePos(600.0), at(base, 1));
        assert_eq!(seeked, None, "a bare position update is still throttled");

        let report = reporter.on_event(mpv::Event::Seek, at(base, 1));
        assert_eq!(report.map(|r| r.time_ms), Some(600_000));

        reporter.on_event(mpv::Event::Pause(true), at(base, 2));
        let while_paused = reporter.on_event(mpv::Event::Seek, at(base, 3));
        assert_eq!(while_paused.map(|r| r.state), Some(State::Paused));
    }

    #[test]
    fn duration_is_learned_from_mpv_without_reporting() {
        let now = Instant::now();
        let mut reporter = Reporter::new(0, 0);

        assert_eq!(reporter.on_event(mpv::Event::Duration(2700.0), now), None);
        assert_eq!(reporter.duration_ms(), 2_700_000);

        let report = reporter.on_event(mpv::Event::TimePos(10.0), now);
        assert_eq!(report.map(|r| r.duration_ms), Some(2_700_000));
    }

    #[test]
    fn resuming_starts_from_the_saved_offset_rather_than_zero() {
        let reporter = Reporter::new(1_350_000, 2_700_000);

        assert_eq!(
            reporter.stopped(),
            Report {
                state: State::Stopped,
                time_ms: 1_350_000,
                duration_ms: 2_700_000
            },
            "quitting before mpv reports anything must not rewind the item"
        );
    }

    #[test]
    fn nonsense_times_from_mpv_become_zero_rather_than_garbage() {
        assert_eq!(to_ms(-1.0), 0);
        assert_eq!(to_ms(f64::NAN), 0);
        assert_eq!(to_ms(f64::INFINITY), 0);
        assert_eq!(to_ms(1.5), 1500);
    }
}
