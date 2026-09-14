//! Which tracks mpv actually settled on, and what of that is worth telling Plex.

use crate::mpv;

use super::{Entry, StreamIds, Subtitle};

/// A track the viewer picked in mpv, in the form Plex wants it back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub part_id: String,
    pub audio_stream_id: Option<String>,
    pub subtitle_stream_id: Option<String>,
}

/// Follows the tracks mpv actually has selected, so a change made in the player can be
/// remembered against the file the way the Plex apps do.
pub struct Selection {
    part_id: Option<String>,
    ids: StreamIds,
    audio: Slot,
    subtitle: Slot,
}

/// One track kind. mpv reports the current value as soon as the property is observed
/// and again on every new file, so the first report is only ever confirmation: it is
/// recorded but never written back. That also keeps a disagreement between Plex's
/// numbering and mpv's from overwriting a choice nobody made.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Slot {
    current: Option<i64>,
    settled: bool,
}

impl Slot {
    fn asked(current: Option<i64>) -> Self {
        Self {
            current,
            settled: false,
        }
    }

    fn changed(&mut self, n: i64) -> bool {
        let settled = std::mem::replace(&mut self.settled, true);
        settled && self.current.replace(n) != Some(n)
    }
}

impl Selection {
    pub fn new(entry: &Entry) -> Self {
        let tracks = entry.tracks.as_ref();
        Self {
            part_id: entry.part_id.clone(),
            ids: tracks.map(|t| t.ids.clone()).unwrap_or_default(),
            audio: Slot::asked(tracks.and_then(|t| t.audio)),
            subtitle: Slot::asked(tracks.and_then(|t| match t.subtitle {
                Subtitle::Off => Some(0),
                Subtitle::Embedded(n) => Some(n),
                // mpv numbers a sidecar after the embedded tracks, so we cannot say
                // which number it will land on.
                Subtitle::External(_) => None,
            })),
        }
    }

    pub fn on_event(&mut self, event: mpv::Event) -> Option<Change> {
        let (audio, track) = match event {
            mpv::Event::Aid(track) => (true, track),
            mpv::Event::Sid(track) => (false, track),
            _ => return None,
        };

        let n = track.number();
        let slot = if audio {
            &mut self.audio
        } else {
            &mut self.subtitle
        };
        if !slot.changed(n) {
            return None;
        }

        let part_id = self.part_id.clone()?;
        let ids = if audio {
            &self.ids.audio
        } else {
            &self.ids.subtitle
        };
        let Some(stream_id) = stream_id(ids, n) else {
            tracing::debug!(audio, track = n, "no plex stream matches that mpv track");
            return None;
        };

        Some(if audio {
            Change {
                part_id,
                audio_stream_id: Some(stream_id),
                subtitle_stream_id: None,
            }
        } else {
            Change {
                part_id,
                audio_stream_id: None,
                subtitle_stream_id: Some(stream_id),
            }
        })
    }
}

fn stream_id(ids: &[String], n: i64) -> Option<String> {
    if n == 0 {
        // Plex spells "no track" as stream id zero as well.
        return Some("0".into());
    }
    let index = usize::try_from(n).ok()?.checked_sub(1)?;
    ids.get(index).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playback::fixtures::*;

    #[test]
    fn the_track_mpv_opens_on_is_not_written_back() {
        let entry = playing(Some(tracks(Some(1), Subtitle::Embedded(2))));
        let mut selection = Selection::new(&entry);

        settled(&mut selection);
        assert_eq!(
            selection.on_event(mpv::Event::Aid(mpv::Track::Number(1))),
            None,
            "and neither is mpv repeating itself"
        );
    }

    #[test]
    fn changing_the_audio_track_names_its_plex_stream() {
        let entry = playing(Some(tracks(Some(1), Subtitle::Embedded(2))));
        let mut selection = Selection::new(&entry);
        settled(&mut selection);

        assert_eq!(
            selection.on_event(mpv::Event::Aid(mpv::Track::Number(2))),
            Some(Change {
                part_id: "77".into(),
                audio_stream_id: Some("102".into()),
                subtitle_stream_id: None,
            }),
            "one kind at a time: the subtitle is not being changed here"
        );
    }

    #[test]
    fn turning_subtitles_off_is_stream_id_zero() {
        let entry = playing(Some(tracks(Some(1), Subtitle::Embedded(2))));
        let mut selection = Selection::new(&entry);
        settled(&mut selection);

        assert_eq!(
            selection.on_event(mpv::Event::Sid(mpv::Track::Off)),
            Some(Change {
                part_id: "77".into(),
                audio_stream_id: None,
                subtitle_stream_id: Some("0".into()),
            })
        );
    }

    #[test]
    fn a_track_numbered_past_the_file_is_left_alone() {
        let entry = playing(Some(tracks(Some(1), Subtitle::Embedded(2))));
        let mut selection = Selection::new(&entry);
        settled(&mut selection);

        assert_eq!(
            selection.on_event(mpv::Event::Sid(mpv::Track::Number(3))),
            None,
            "mpv numbers a sidecar after the embedded tracks, and we cannot name it"
        );
    }

    #[test]
    fn an_item_whose_streams_never_loaded_is_left_alone() {
        let entry = playing(None);
        let mut selection = Selection::new(&entry);

        assert_eq!(
            selection.on_event(mpv::Event::Aid(mpv::Track::Number(1))),
            None
        );
        assert_eq!(
            selection.on_event(mpv::Event::Aid(mpv::Track::Number(2))),
            None,
            "nothing was asked for, so there is nothing to compare against"
        );
    }

    #[test]
    fn nothing_is_written_back_without_a_part_to_write_it_to() {
        let mut entry = playing(Some(tracks(Some(1), Subtitle::Embedded(2))));
        entry.part_id = None;
        let mut selection = Selection::new(&entry);
        settled(&mut selection);

        assert_eq!(
            selection.on_event(mpv::Event::Aid(mpv::Track::Number(2))),
            None
        );
    }

    #[test]
    fn a_sidecar_subtitle_settles_on_whatever_mpv_picked() {
        let entry = playing(Some(tracks(
            Some(1),
            Subtitle::External("http://s/sub".into()),
        )));
        let mut selection = Selection::new(&entry);

        // We never said which number the sidecar would land on, so the first report
        // teaches us rather than counting as a change.
        assert_eq!(
            selection.on_event(mpv::Event::Sid(mpv::Track::Number(3))),
            None
        );
        assert_eq!(
            selection.on_event(mpv::Event::Sid(mpv::Track::Number(1))),
            Some(Change {
                part_id: "77".into(),
                audio_stream_id: None,
                subtitle_stream_id: Some("201".into()),
            }),
            "moving off it onto an embedded track is a real choice"
        );
    }
}
