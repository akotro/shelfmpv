use std::time::{Duration, Instant};

use crate::media::{Item, Marker};

pub const OFFER: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stretch {
    Intro,
    Credits,
    Recap,
    Preview,
    Commercial,
}

impl Stretch {
    pub fn noun(self) -> &'static str {
        match self {
            Stretch::Intro => "intro",
            Stretch::Credits => "credits",
            Stretch::Recap => "recap",
            Stretch::Preview => "preview",
            Stretch::Commercial => "commercial",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segment {
    pub stretch: Stretch,
    pub start_ms: i64,
    pub end_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Skip {
    pub intro: bool,
    pub intro_always: bool,
    pub credits: bool,
}

impl Default for Skip {
    fn default() -> Self {
        Self {
            intro: true,
            intro_always: false,
            credits: true,
        }
    }
}

impl Skip {
    fn offers(self, stretch: Stretch) -> bool {
        match stretch {
            Stretch::Intro | Stretch::Recap | Stretch::Commercial => self.intro,
            Stretch::Credits | Stretch::Preview => self.credits,
        }
    }

    fn always(self, stretch: Stretch) -> bool {
        matches!(stretch, Stretch::Intro | Stretch::Recap) && self.intro_always
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Offer { stretch: Stretch, left: Duration },
    Withdraw,
    Skip { stretch: Stretch, to_ms: i64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moved {
    Onward,
    Forward,
}

/// mpv seeks by itself as each file opens, and the position then runs on from there;
/// taken as the viewer's, that seek would step over a stretch at the very start unasked.
/// So the seek after `loaded` is mpv's own, and the first position ends that window.
#[derive(Debug, Default)]
pub struct Sought {
    from: Option<i64>,
    loading: bool,
}

impl Sought {
    pub fn loaded(&mut self) {
        self.from = None;
        self.loading = true;
    }

    pub fn from(&mut self, position_ms: i64) {
        if std::mem::take(&mut self.loading) {
            return;
        }
        self.from = Some(position_ms);
    }

    pub fn moved(&mut self, position_ms: i64) -> Moved {
        self.loading = false;
        match self.from {
            // mpv can repeat the position it was already at before the seek lands, so
            // an unchanged position is not yet an answer.
            Some(from) if position_ms == from => Moved::Onward,
            Some(from) => {
                self.from = None;
                if position_ms > from {
                    Moved::Forward
                } else {
                    Moved::Onward
                }
            }
            None => Moved::Onward,
        }
    }
}

struct Reached {
    segment: Segment,
    spent: bool,
    offer: Offer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Offer {
    Unmade,
    Standing { until: Instant, said: u64 },
    Lapsed,
}

impl Offer {
    fn stands(self, now: Instant) -> bool {
        matches!(self, Offer::Standing { until, .. } if now < until)
    }
}

fn seconds(left: Duration) -> u64 {
    left.as_millis().div_ceil(1000) as u64
}

pub struct Skipper {
    parts: Vec<Reached>,
    skip: Skip,
}

impl Skipper {
    pub fn new(segments: Vec<Segment>, skip: Skip) -> Self {
        let parts = segments
            .into_iter()
            .map(|segment| Reached {
                segment,
                spent: false,
                offer: Offer::Unmade,
            })
            .collect();
        Self { parts, skip }
    }

    pub fn segments_of(item: &Item) -> Vec<Segment> {
        Self::segments(&item.markers)
    }

    /// In order, and one of a kind at a time: markers of the same kind that overlap are one
    /// stretch marked twice. Different kinds may overlap, and are kept apart.
    pub fn segments(markers: &[Marker]) -> Vec<Segment> {
        let mut marked: Vec<Segment> = markers
            .iter()
            .filter_map(|marker| {
                let stretch = match marker.kind.as_deref()? {
                    "intro" => Stretch::Intro,
                    "credits" => Stretch::Credits,
                    "recap" => Stretch::Recap,
                    "preview" => Stretch::Preview,
                    "commercial" => Stretch::Commercial,
                    _ => return None,
                };
                Some(Segment {
                    stretch,
                    start_ms: marker.start_ms?,
                    end_ms: marker.end_ms?,
                })
            })
            .filter(|segment| 0 <= segment.start_ms && segment.start_ms < segment.end_ms)
            .collect();
        marked.sort_by_key(|segment| segment.start_ms);

        let mut segments: Vec<Segment> = Vec::new();
        for segment in marked {
            let twice = segments
                .iter_mut()
                .rfind(|before| before.stretch == segment.stretch)
                .filter(|before| segment.start_ms < before.end_ms);
            match twice {
                Some(before) => before.end_ms = before.end_ms.max(segment.end_ms),
                None => segments.push(segment),
            }
        }
        segments
    }

    pub fn at(&mut self, position_ms: i64, moved: Moved, now: Instant) -> Option<Action> {
        let skip = self.skip;
        for part in &mut self.parts {
            let Segment {
                stretch,
                start_ms,
                end_ms,
            } = part.segment;

            if position_ms >= end_ms || position_ms < start_ms {
                let stood = std::mem::replace(&mut part.offer, Offer::Unmade).stands(now);
                if stood {
                    return Some(Action::Withdraw);
                }
                continue;
            }
            if part.spent || !skip.offers(stretch) {
                continue;
            }
            if skip.always(stretch) {
                part.spent = true;
                return Some(Action::Skip {
                    stretch,
                    to_ms: end_ms,
                });
            }
            match part.offer {
                Offer::Unmade => {
                    part.offer = Offer::Standing {
                        until: now + OFFER,
                        said: seconds(OFFER),
                    };
                    return Some(Action::Offer {
                        stretch,
                        left: OFFER,
                    });
                }
                Offer::Standing { until, said } if now < until => {
                    if moved == Moved::Forward {
                        part.spent = true;
                        part.offer = Offer::Unmade;
                        return Some(Action::Skip {
                            stretch,
                            to_ms: end_ms,
                        });
                    }
                    let left = until - now;
                    if seconds(left) != said {
                        part.offer = Offer::Standing {
                            until,
                            said: seconds(left),
                        };
                        return Some(Action::Offer { stretch, left });
                    }
                    return None;
                }
                // Turned down, so another stretch under it gets its turn.
                Offer::Standing { .. } => part.offer = Offer::Lapsed,
                Offer::Lapsed => {}
            }
        }
        None
    }

    pub fn offering(&self, now: Instant) -> bool {
        self.parts.iter().any(|part| part.offer.stands(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTRO: Segment = Segment {
        stretch: Stretch::Intro,
        start_ms: 5_000,
        end_ms: 30_000,
    };
    const CREDITS: Segment = Segment {
        stretch: Stretch::Credits,
        start_ms: 2_145_000,
        end_ms: 2_352_000,
    };

    fn skipper(always: bool) -> Skipper {
        Skipper::new(
            vec![INTRO, CREDITS],
            Skip {
                intro_always: always,
                ..Skip::default()
            },
        )
    }

    fn now() -> Instant {
        static START: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);
        *START
    }

    fn offer(stretch: Stretch) -> Option<Action> {
        Some(Action::Offer {
            stretch,
            left: OFFER,
        })
    }

    fn skip(stretch: Stretch, to_ms: i64) -> Option<Action> {
        Some(Action::Skip { stretch, to_ms })
    }

    #[test]
    fn nothing_happens_between_the_markers() {
        let mut skipper = skipper(false);
        assert_eq!(skipper.at(1_000, Moved::Onward, now()), None);
        assert_eq!(skipper.at(40_000, Moved::Onward, now()), None);
        assert_eq!(skipper.at(40_000, Moved::Forward, now()), None);
    }

    #[test]
    fn an_episode_without_markers_never_says_anything() {
        let mut skipper = Skipper::new(vec![], Skip::default());
        assert_eq!(skipper.at(10_000, Moved::Onward, now()), None);
        assert_eq!(skipper.at(10_000, Moved::Forward, now()), None);
    }

    #[test]
    fn reaching_the_intro_offers_once_and_then_keeps_quiet() {
        let mut skipper = skipper(false);
        assert_eq!(
            skipper.at(6_000, Moved::Onward, now()),
            offer(Stretch::Intro)
        );
        assert_eq!(skipper.at(7_000, Moved::Onward, now()), None);
        assert_eq!(skipper.at(8_000, Moved::Onward, now()), None);
    }

    #[test]
    fn seeking_forward_inside_the_intro_steps_over_it() {
        let mut skipper = skipper(false);
        assert_eq!(
            skipper.at(6_000, Moved::Onward, now()),
            offer(Stretch::Intro)
        );
        assert_eq!(
            skipper.at(9_000, Moved::Forward, now()),
            skip(Stretch::Intro, 30_000)
        );
    }

    #[test]
    fn going_to_the_chapter_at_either_end_does_not_jump_again() {
        let mut skipper = skipper(false);
        assert_eq!(skipper.at(1_000, Moved::Onward, now()), None);
        assert_eq!(
            skipper.at(INTRO.start_ms, Moved::Forward, now()),
            offer(Stretch::Intro)
        );
        assert_eq!(
            skipper.at(INTRO.end_ms, Moved::Forward, now()),
            Some(Action::Withdraw)
        );
    }

    #[test]
    fn reaching_the_credits_offers_them_by_their_own_name() {
        let mut skipper = skipper(false);
        assert_eq!(
            skipper.at(2_200_000, Moved::Onward, now()),
            offer(Stretch::Credits)
        );
        assert_eq!(skipper.at(2_201_000, Moved::Onward, now()), None);
    }

    #[test]
    fn seeking_forward_inside_the_credits_steps_over_them() {
        let mut skipper = skipper(false);
        assert_eq!(
            skipper.at(2_200_000, Moved::Onward, now()),
            offer(Stretch::Credits)
        );
        assert_eq!(
            skipper.at(2_250_000, Moved::Forward, now()),
            skip(Stretch::Credits, 2_352_000)
        );
    }

    #[test]
    fn credits_are_never_stepped_over_unasked() {
        let mut skipper = skipper(true);
        assert_eq!(
            skipper.at(6_000, Moved::Onward, now()),
            skip(Stretch::Intro, 30_000)
        );
        assert_eq!(
            skipper.at(2_200_000, Moved::Onward, now()),
            offer(Stretch::Credits)
        );
    }

    #[test]
    fn turning_one_off_leaves_the_other_alone() {
        let mut skipper = Skipper::new(
            vec![INTRO, CREDITS],
            Skip {
                intro: false,
                intro_always: false,
                credits: true,
            },
        );
        assert_eq!(skipper.at(6_000, Moved::Onward, now()), None);
        assert_eq!(skipper.at(9_000, Moved::Forward, now()), None);
        assert_eq!(
            skipper.at(2_200_000, Moved::Onward, now()),
            offer(Stretch::Credits)
        );
    }

    #[test]
    fn always_steps_over_the_intro_without_being_asked() {
        let mut skipper = skipper(true);
        assert_eq!(
            skipper.at(6_000, Moved::Onward, now()),
            skip(Stretch::Intro, 30_000)
        );
    }

    #[test]
    fn once_stepped_over_it_stays_stepped_over() {
        let mut skipper = skipper(true);
        assert_eq!(
            skipper.at(6_000, Moved::Onward, now()),
            skip(Stretch::Intro, 30_000)
        );
        assert_eq!(skipper.at(7_000, Moved::Onward, now()), None);
        assert_eq!(skipper.at(7_000, Moved::Forward, now()), None);
    }

    #[test]
    fn the_edges_belong_to_the_marker_at_the_start_and_not_at_the_end() {
        let mut skipper = skipper(true);
        assert_eq!(skipper.at(4_999, Moved::Onward, now()), None);
        assert_eq!(skipper.at(30_000, Moved::Onward, now()), None);
        assert_eq!(
            skipper.at(5_000, Moved::Onward, now()),
            skip(Stretch::Intro, 30_000)
        );
    }

    #[test]
    fn resuming_inside_the_intro_still_offers() {
        let mut skipper = skipper(false);
        assert_eq!(
            skipper.at(20_000, Moved::Onward, now()),
            offer(Stretch::Intro)
        );
    }

    #[test]
    fn leaving_and_coming_back_offers_again() {
        let mut skipper = skipper(false);
        assert_eq!(
            skipper.at(6_000, Moved::Onward, now()),
            offer(Stretch::Intro)
        );
        assert_eq!(
            skipper.at(35_000, Moved::Onward, now()),
            Some(Action::Withdraw)
        );
        assert_eq!(
            skipper.at(6_000, Moved::Onward, now()),
            offer(Stretch::Intro)
        );
    }

    #[test]
    fn the_offer_counts_its_seconds_down() {
        let mut skipper = skipper(false);
        assert_eq!(
            skipper.at(6_000, Moved::Onward, now()),
            offer(Stretch::Intro)
        );
        let later = now() + Duration::from_millis(400);
        assert_eq!(skipper.at(6_400, Moved::Onward, later), None, "still 10");
        let later = now() + Duration::from_millis(1_000);
        assert_eq!(
            skipper.at(7_000, Moved::Onward, later),
            Some(Action::Offer {
                stretch: Stretch::Intro,
                left: Duration::from_secs(9)
            })
        );
    }

    #[test]
    fn a_seek_after_the_offer_has_run_out_is_only_a_seek() {
        let mut skipper = skipper(false);
        assert_eq!(
            skipper.at(6_000, Moved::Onward, now()),
            offer(Stretch::Intro)
        );
        let lapsed = now() + OFFER;
        assert_eq!(skipper.at(16_000, Moved::Onward, lapsed), None);
        assert_eq!(skipper.at(20_000, Moved::Forward, lapsed), None);
        assert_eq!(skipper.at(21_000, Moved::Onward, lapsed), None);
        assert_eq!(skipper.at(35_000, Moved::Onward, lapsed), None);
        assert_eq!(
            skipper.at(6_000, Moved::Onward, lapsed),
            offer(Stretch::Intro)
        );
    }

    #[test]
    fn seeking_into_a_stretch_offers_rather_than_skips() {
        let mut skipper = skipper(false);
        assert_eq!(skipper.at(1_000, Moved::Onward, now()), None);
        assert_eq!(
            skipper.at(9_000, Moved::Forward, now()),
            offer(Stretch::Intro)
        );
        assert_eq!(
            skipper.at(12_000, Moved::Forward, now()),
            skip(Stretch::Intro, 30_000)
        );
    }

    #[test]
    fn a_standing_offer_is_known_to_be_standing() {
        let mut skipper = skipper(false);
        assert!(!skipper.offering(now()));
        skipper.at(6_000, Moved::Onward, now());
        assert!(skipper.offering(now()));
        assert!(!skipper.offering(now() + OFFER));
    }

    #[test]
    fn the_seek_a_file_opens_with_is_not_the_viewer_s() {
        let mut sought = Sought::default();
        sought.loaded();
        sought.from(0);
        assert_eq!(sought.moved(0), Moved::Onward);
        assert_eq!(sought.moved(40), Moved::Onward);
        sought.from(40);
        assert_eq!(sought.moved(10_040), Moved::Forward);

        sought.loaded();
        assert_eq!(sought.moved(0), Moved::Onward);
        sought.from(40);
        assert_eq!(sought.moved(10_040), Moved::Forward);
    }

    #[test]
    fn a_position_nobody_asked_for_is_playback_running_on() {
        let mut sought = Sought::default();
        assert_eq!(sought.moved(6_000), Moved::Onward);
        assert_eq!(sought.moved(7_000), Moved::Onward);
    }

    #[test]
    fn a_seek_that_lands_later_is_a_request_to_get_past_something() {
        let mut sought = Sought::default();
        sought.from(6_000);
        assert_eq!(sought.moved(11_000), Moved::Forward);
        assert_eq!(sought.moved(12_000), Moved::Onward);
    }

    #[test]
    fn a_seek_backwards_is_not_a_request_to_get_past_anything() {
        let mut sought = Sought::default();
        sought.from(20_000);
        assert_eq!(sought.moved(2_000), Moved::Onward);
        assert_eq!(sought.moved(3_000), Moved::Onward);
    }

    #[test]
    fn a_repeated_position_is_not_an_answer_and_the_real_one_still_counts() {
        let mut sought = Sought::default();
        sought.from(5_589);
        assert_eq!(sought.moved(5_589), Moved::Onward);
        assert_eq!(sought.moved(10_600), Moved::Forward);
    }

    #[test]
    fn both_kinds_are_read_off_the_markers_and_anything_else_ignored() {
        let mut item = Item::default();
        assert_eq!(Skipper::segments_of(&item), vec![]);

        item.markers = vec![
            crate::media::Marker {
                kind: Some("credits".into()),
                start_ms: Some(2_145_000),
                end_ms: Some(2_352_000),
            },
            crate::media::Marker {
                kind: Some("chapter".into()),
                start_ms: Some(1),
                end_ms: Some(2),
            },
            crate::media::Marker {
                kind: Some("intro".into()),
                start_ms: Some(5_000),
                end_ms: Some(30_000),
            },
        ];
        assert_eq!(Skipper::segments_of(&item), vec![INTRO, CREDITS]);
    }

    fn segments(marked: &[(&str, i64, i64)]) -> Vec<(Stretch, i64, i64)> {
        let markers: Vec<Marker> = marked
            .iter()
            .map(|&(kind, start_ms, end_ms)| Marker {
                kind: Some(kind.into()),
                start_ms: Some(start_ms),
                end_ms: Some(end_ms),
            })
            .collect();
        Skipper::segments(&markers)
            .into_iter()
            .map(|s| (s.stretch, s.start_ms, s.end_ms))
            .collect()
    }

    #[test]
    fn a_range_that_is_no_range_is_dropped() {
        let broken = [("intro", -5, 10), ("intro", 10, 10), ("intro", 20, 10)];
        assert_eq!(segments(&broken), []);
    }

    #[test]
    fn a_stretch_marked_twice_is_one_and_neighbours_stay_apart() {
        use Stretch::{Commercial, Intro, Recap};
        assert_eq!(
            segments(&[
                ("intro", 25, 40),
                ("commercial", 60, 70),
                ("intro", 10, 30),
                ("recap", 0, 20),
                ("intro", 10, 30),
                ("commercial", 50, 60),
            ]),
            [
                (Recap, 0, 20),
                (Intro, 10, 40),
                (Commercial, 50, 60),
                (Commercial, 60, 70)
            ]
        );
    }

    #[test]
    fn a_stretch_turned_down_gives_way_to_the_one_under_it() {
        let recap = Segment {
            stretch: Stretch::Recap,
            start_ms: 0,
            end_ms: 60_000,
        };
        let mut skipper = Skipper::new(vec![recap, INTRO], Skip::default());
        assert_eq!(
            skipper.at(6_000, Moved::Onward, now()),
            offer(Stretch::Recap)
        );
        let lapsed = now() + OFFER;
        assert_eq!(
            skipper.at(16_000, Moved::Onward, lapsed),
            offer(Stretch::Intro)
        );
        assert_eq!(
            skipper.at(18_000, Moved::Forward, lapsed),
            skip(Stretch::Intro, 30_000)
        );
        assert_eq!(skipper.at(30_000, Moved::Onward, lapsed), None);
    }

    #[test]
    fn jellyfin_s_extra_kinds_follow_the_setting_they_sit_like() {
        let skip = Skip {
            intro: true,
            intro_always: true,
            credits: false,
        };
        assert!(skip.offers(Stretch::Recap) && skip.always(Stretch::Recap));
        assert!(skip.offers(Stretch::Commercial) && !skip.always(Stretch::Commercial));
        assert!(!skip.offers(Stretch::Preview));

        let item = Item {
            markers: ["recap", "preview", "commercial"]
                .map(|kind| crate::media::Marker {
                    kind: Some(kind.into()),
                    start_ms: Some(0),
                    end_ms: Some(1),
                })
                .to_vec(),
            ..Item::default()
        };
        let stretches: Vec<Stretch> = Skipper::segments_of(&item)
            .into_iter()
            .map(|segment| segment.stretch)
            .collect();
        assert_eq!(
            stretches,
            [Stretch::Recap, Stretch::Preview, Stretch::Commercial]
        );
    }

    #[test]
    fn a_marker_missing_its_times_is_dropped() {
        let item = Item {
            markers: vec![crate::media::Marker {
                kind: Some("intro".into()),
                start_ms: None,
                end_ms: None,
            }],
            ..Item::default()
        };
        assert_eq!(Skipper::segments_of(&item), vec![]);
    }
}
