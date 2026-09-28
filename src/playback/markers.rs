//! Markers, and deciding what to do when playback reaches one.

use crate::media::{Item, Marker};

/// Which stretch of an episode this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stretch {
    Intro,
    Credits,
    /// "Previously on". Only Jellyfin marks these.
    Recap,
    /// Scenes from the next episode, after the credits. Only Jellyfin marks these.
    Preview,
    /// An advertisement cut into a recording. Only Jellyfin marks these.
    Commercial,
}

impl Stretch {
    /// What to call it on mpv's OSD.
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

/// A stretch worth stepping over, in milliseconds from the start of the episode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segment {
    pub stretch: Stretch,
    pub start_ms: i64,
    pub end_ms: i64,
}

/// Which stretches to say anything about, and which to step over unasked.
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
    /// Whether this stretch is handled at all. Off means an ordinary seek stays one.
    ///
    /// The kinds only Jellyfin marks have no settings of their own; each goes with the
    /// one it sits like. A recap is the same kind of thing to be past as an intro, and a
    /// preview comes after the credits.
    fn offers(self, stretch: Stretch) -> bool {
        match stretch {
            Stretch::Intro | Stretch::Recap | Stretch::Commercial => self.intro,
            Stretch::Credits | Stretch::Preview => self.credits,
        }
    }

    /// Credits and previews are never stepped over unasked. They run to the end of the
    /// file, so doing it without being asked would cut off anything after them. Nor is an
    /// advertisement: marking one is a guess, and a wrong guess would skip the programme.
    fn always(self, stretch: Stretch) -> bool {
        matches!(stretch, Stretch::Intro | Stretch::Recap) && self.intro_always
    }
}

/// What reaching a marker calls for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Say it can be skipped, and leave it to the viewer.
    Offer(Stretch),
    /// Step over it, to this position in milliseconds.
    Skip { stretch: Stretch, to_ms: i64 },
}

/// How the position we are being told about came about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moved {
    /// Playback simply ran on.
    Onward,
    /// The viewer asked to go forward. Inside a marker that is taken as "get past this",
    /// which is how the same gesture behaves in other Plex players.
    Forward,
}

/// Pairs mpv's `seek` event with the position that follows it. The event says a seek
/// happened but not where to, and only the direction tells a request to get past
/// something from ordinary playback running on.
///
/// Not every seek is the viewer's. mpv seeks by itself as each file opens, to where the
/// file starts, and the position then runs on from there - which, taken as a seek forward,
/// stepped over any stretch that begins at the very start of a file without asking. A
/// recap usually does.
#[derive(Debug, Default)]
pub struct Sought {
    from: Option<i64>,
    /// A file has just opened, so the seek that comes next is mpv's own.
    loading: bool,
}

impl Sought {
    /// A file was opened.
    pub fn loaded(&mut self) {
        self.from = None;
        self.loading = true;
    }

    /// A seek was asked for, from this position.
    pub fn from(&mut self, position_ms: i64) {
        if std::mem::take(&mut self.loading) {
            return;
        }
        self.from = Some(position_ms);
    }

    /// How playback arrived at this position.
    pub fn moved(&mut self, position_ms: i64) -> Moved {
        // mpv's own seek comes before the first position of a file, if it comes at all.
        // By now it has either been and gone or is not coming, and the next seek is the
        // viewer's.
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

/// One marker and what has already been done about it.
struct Reached {
    segment: Segment,
    /// A marker is stepped over once. Seeking back into one is a deliberate act, and
    /// dragging the viewer out again would make it impossible to watch.
    spent: bool,
    offered: bool,
}

/// Watches the play position against an episode's markers. One per entry, because the
/// playlist moves on to episodes with markers of their own.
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
                offered: false,
            })
            .collect();
        Self { parts, skip }
    }

    /// The stretches of this episode the server found, in the order it listed them.
    pub fn segments_of(item: &Item) -> Vec<Segment> {
        Self::segments(&item.markers)
    }

    /// The same, for markers asked for on their own.
    pub fn segments(markers: &[Marker]) -> Vec<Segment> {
        markers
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
            .collect()
    }

    /// What this position calls for, if anything.
    pub fn at(&mut self, position_ms: i64, moved: Moved) -> Option<Action> {
        let skip = self.skip;
        for part in &mut self.parts {
            let Segment {
                stretch,
                start_ms,
                end_ms,
            } = part.segment;

            if position_ms >= end_ms {
                // Leaving it arms the offer again, so seeking back in says so afresh.
                part.offered = false;
                continue;
            }
            if part.spent || position_ms < start_ms || !skip.offers(stretch) {
                continue;
            }
            if skip.always(stretch) || moved == Moved::Forward {
                part.spent = true;
                return Some(Action::Skip {
                    stretch,
                    to_ms: end_ms,
                });
            }
            // Only on the way in. mpv reports a position every frame, and repeating the
            // notice over it would sit on screen for the whole stretch.
            return (!std::mem::replace(&mut part.offered, true)).then_some(Action::Offer(stretch));
        }
        None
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
    /// Credits run to the end of the file, which is what the server reports for them.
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

    fn offer(stretch: Stretch) -> Option<Action> {
        Some(Action::Offer(stretch))
    }

    fn skip(stretch: Stretch, to_ms: i64) -> Option<Action> {
        Some(Action::Skip { stretch, to_ms })
    }

    #[test]
    fn nothing_happens_between_the_markers() {
        let mut skipper = skipper(false);
        assert_eq!(skipper.at(1_000, Moved::Onward), None);
        assert_eq!(skipper.at(40_000, Moved::Onward), None);
        assert_eq!(skipper.at(40_000, Moved::Forward), None);
    }

    #[test]
    fn an_episode_without_markers_never_says_anything() {
        let mut skipper = Skipper::new(vec![], Skip::default());
        assert_eq!(skipper.at(10_000, Moved::Onward), None);
        assert_eq!(skipper.at(10_000, Moved::Forward), None);
    }

    #[test]
    fn reaching_the_intro_offers_once_and_then_keeps_quiet() {
        let mut skipper = skipper(false);
        assert_eq!(skipper.at(6_000, Moved::Onward), offer(Stretch::Intro));
        assert_eq!(skipper.at(7_000, Moved::Onward), None);
        assert_eq!(skipper.at(8_000, Moved::Onward), None);
    }

    #[test]
    fn seeking_forward_inside_the_intro_steps_over_it() {
        let mut skipper = skipper(false);
        assert_eq!(skipper.at(6_000, Moved::Onward), offer(Stretch::Intro));
        assert_eq!(
            skipper.at(9_000, Moved::Forward),
            skip(Stretch::Intro, 30_000)
        );
    }

    #[test]
    fn reaching_the_credits_offers_them_by_their_own_name() {
        let mut skipper = skipper(false);
        assert_eq!(
            skipper.at(2_200_000, Moved::Onward),
            offer(Stretch::Credits)
        );
        assert_eq!(skipper.at(2_201_000, Moved::Onward), None);
    }

    #[test]
    fn seeking_forward_inside_the_credits_steps_over_them() {
        let mut skipper = skipper(false);
        assert_eq!(
            skipper.at(2_200_000, Moved::Onward),
            offer(Stretch::Credits)
        );
        assert_eq!(
            skipper.at(2_250_000, Moved::Forward),
            skip(Stretch::Credits, 2_352_000)
        );
    }

    /// Credits run to the end of the file, so stepping over them unasked would cut off
    /// whatever follows. Asking for intros to go automatically must not take credits
    /// with them.
    #[test]
    fn credits_are_never_stepped_over_unasked() {
        let mut skipper = skipper(true);
        assert_eq!(
            skipper.at(6_000, Moved::Onward),
            skip(Stretch::Intro, 30_000)
        );
        assert_eq!(
            skipper.at(2_200_000, Moved::Onward),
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
        assert_eq!(skipper.at(6_000, Moved::Onward), None);
        assert_eq!(skipper.at(9_000, Moved::Forward), None);
        assert_eq!(
            skipper.at(2_200_000, Moved::Onward),
            offer(Stretch::Credits)
        );
    }

    #[test]
    fn always_steps_over_the_intro_without_being_asked() {
        let mut skipper = skipper(true);
        assert_eq!(
            skipper.at(6_000, Moved::Onward),
            skip(Stretch::Intro, 30_000)
        );
    }

    /// Otherwise a marker could never be watched: every attempt to seek back into it
    /// would be undone by the next position report.
    #[test]
    fn once_stepped_over_it_stays_stepped_over() {
        let mut skipper = skipper(true);
        assert_eq!(
            skipper.at(6_000, Moved::Onward),
            skip(Stretch::Intro, 30_000)
        );
        assert_eq!(skipper.at(7_000, Moved::Onward), None);
        assert_eq!(skipper.at(7_000, Moved::Forward), None);
    }

    #[test]
    fn the_edges_belong_to_the_marker_at_the_start_and_not_at_the_end() {
        let mut skipper = skipper(true);
        assert_eq!(skipper.at(4_999, Moved::Onward), None);
        assert_eq!(skipper.at(30_000, Moved::Onward), None);
        assert_eq!(
            skipper.at(5_000, Moved::Onward),
            skip(Stretch::Intro, 30_000)
        );
    }

    /// Resuming lands us mid-intro without anyone having seeked, so the offer still has
    /// to appear rather than being treated as already made.
    #[test]
    fn resuming_inside_the_intro_still_offers() {
        let mut skipper = skipper(false);
        assert_eq!(skipper.at(20_000, Moved::Onward), offer(Stretch::Intro));
    }

    #[test]
    fn leaving_and_coming_back_offers_again() {
        let mut skipper = skipper(false);
        assert_eq!(skipper.at(6_000, Moved::Onward), offer(Stretch::Intro));
        assert_eq!(skipper.at(35_000, Moved::Onward), None);
        assert_eq!(skipper.at(6_000, Moved::Onward), offer(Stretch::Intro));
    }

    /// Every file opens with a seek of mpv's own, to where it starts, and the position runs
    /// on from there. Taken as the viewer's, it stepped over a recap at the very start.
    #[test]
    fn the_seek_a_file_opens_with_is_not_the_viewer_s() {
        let mut sought = Sought::default();
        sought.loaded();
        sought.from(0);
        assert_eq!(sought.moved(0), Moved::Onward);
        assert_eq!(sought.moved(40), Moved::Onward);
        // The next one is.
        sought.from(40);
        assert_eq!(sought.moved(10_040), Moved::Forward);

        // A file opened without that seek does not swallow the viewer's first one.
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
        // Spent: the positions that follow are ordinary playback again.
        assert_eq!(sought.moved(12_000), Moved::Onward);
    }

    #[test]
    fn a_seek_backwards_is_not_a_request_to_get_past_anything() {
        let mut sought = Sought::default();
        sought.from(20_000);
        assert_eq!(sought.moved(2_000), Moved::Onward);
        assert_eq!(sought.moved(3_000), Moved::Onward);
    }

    /// The bug this pairing was written for: reading the position before it had been
    /// updated made every seek look like it had gone nowhere, so nothing was ever
    /// skipped in prompt mode.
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
        assert_eq!(Skipper::segments_of(&item), vec![CREDITS, INTRO]);
    }

    /// The kinds only Jellyfin marks each go with the setting of the one they sit like, and
    /// only a recap is ever stepped over unasked.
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

    /// A marker with no times at all must not become a stretch from 0 to 0.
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
