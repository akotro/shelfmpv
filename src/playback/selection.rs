//! Which tracks mpv actually settled on, and what of that is worth telling the server.

use crate::media::progress::Picked;
use crate::media::{Change, Method, Pick};
use crate::mpv;

use super::{Entry, StreamIds, Subtitle, Tracks};

/// Follows the tracks mpv actually has selected, so a change made in the player reaches
/// the server: Plex is told to remember it against the file, the way its own apps do
/// (`on_event`), and Jellyfin reads it from the progress reports (`picked`).
pub struct Selection {
    part_id: Option<String>,
    ids: StreamIds,
    audio: Slot,
    subtitle: Slot,
    /// What was asked for, standing in for what mpv says when what it plays is a
    /// conversion: that has only the tracks the server put in it, numbered afresh.
    converted: Option<Picked>,
}

/// One track kind. mpv reports the current value as soon as the property is observed
/// and again on every new file, so the first report is only ever confirmation: it is
/// recorded but never written back. That also keeps a disagreement between the server's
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
        let before = self.current.replace(n);
        settled && before != Some(n)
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
            converted: entry
                .playable
                .as_ref()
                .filter(|playable| playable.method != Method::Direct)
                .map(|_| tracks.map(Tracks::asked).unwrap_or_default()),
        }
    }

    /// The tracks playing, by the server's ids, as far as they can be named.
    pub fn picked(&self) -> Picked {
        if let Some(asked) = &self.converted {
            return asked.clone();
        }
        let subtitle = |n: i64| match n {
            0 => Some(Pick::Off),
            n if n == self.ids.subtitle.len() as i64 + 1 => {
                self.ids.sidecar.clone().map(Pick::Stream)
            }
            n => stream_id(&self.ids.subtitle, n).map(Pick::Stream),
        };
        Picked {
            audio: self
                .audio
                .current
                .filter(|&n| n != 0)
                .and_then(|n| stream_id(&self.ids.audio, n)),
            subtitle: self.subtitle.current.and_then(subtitle),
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
        // mpv counts a conversion's tracks, not the file's, so its number names no stream
        // of the server's. The way to other tracks there is to ask for another conversion.
        if self.converted.is_some() {
            tracing::debug!(audio, track = n, "not the file's numbering: a conversion");
            return None;
        }

        let part_id = self.part_id.clone()?;
        let ids = if audio {
            &self.ids.audio
        } else {
            &self.ids.subtitle
        };
        let Some(stream_id) = stream_id(ids, n) else {
            tracing::debug!(audio, track = n, "no server stream matches that mpv track");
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

    fn picked(audio: &str, subtitle: Pick) -> Picked {
        Picked {
            audio: Some(audio.into()),
            subtitle: Some(subtitle),
        }
    }

    #[test]
    fn the_tracks_playing_are_named_by_the_servers_ids_as_they_change() {
        let entry = playing(Some(tracks(Some(1), Subtitle::Embedded(2))));
        let mut selection = Selection::new(&entry);
        assert_eq!(
            selection.picked(),
            picked("101", Pick::Stream("202".into())),
            "what was asked for, before mpv has said anything"
        );

        settled(&mut selection);
        selection.on_event(mpv::Event::Aid(mpv::Track::Number(2)));
        selection.on_event(mpv::Event::Sid(mpv::Track::Off));

        assert_eq!(selection.picked(), picked("102", Pick::Off));
    }

    #[test]
    fn what_mpv_opens_on_is_what_is_playing_even_where_it_was_not_asked_for() {
        let entry = playing(Some(tracks(Some(1), Subtitle::Off)));
        let mut selection = Selection::new(&entry);

        let written = selection.on_event(mpv::Event::Aid(mpv::Track::Number(2)));

        assert_eq!(written, None, "a choice nobody made is not written back");
        assert_eq!(selection.picked().audio.as_deref(), Some("102"));
    }

    #[test]
    fn the_sidecar_is_the_subtitle_straight_after_the_files_own() {
        let url = "http://server/subs.srt".to_string();
        let entry = playing(Some(tracks(Some(1), Subtitle::External(url))));
        let mut selection = Selection::new(&entry);

        selection.on_event(mpv::Event::Sid(mpv::Track::Number(3)));
        assert_eq!(
            selection.picked().subtitle,
            Some(Pick::Stream("900".into()))
        );

        selection.on_event(mpv::Event::Sid(mpv::Track::Number(4)));
        assert_eq!(selection.picked().subtitle, None, "nothing mpv was handed");
    }

    #[test]
    fn a_conversion_is_on_the_tracks_asked_for_whatever_mpv_numbers_them() {
        let mut entry = playing(Some(tracks(Some(2), Subtitle::Embedded(1))));
        entry.playable = Some(conversion("abc"));
        let mut selection = Selection::new(&entry);

        // The server put one sound track in the stream, which mpv calls the first.
        selection.on_event(mpv::Event::Aid(mpv::Track::Number(1)));
        selection.on_event(mpv::Event::Sid(mpv::Track::Off));

        assert_eq!(
            selection.picked(),
            picked("102", Pick::Stream("201".into()))
        );
    }

    /// mpv's second sound track in a conversion is no track of the file's; written back,
    /// it would name the file's second one to the server.
    #[test]
    fn nothing_mpv_changes_in_a_conversion_is_written_back() {
        let mut entry = playing(Some(tracks(Some(1), Subtitle::Off)));
        entry.playable = Some(conversion("abc"));
        let mut selection = Selection::new(&entry);

        settled(&mut selection);
        assert_eq!(
            selection.on_event(mpv::Event::Aid(mpv::Track::Number(2))),
            None
        );
        assert_eq!(selection.picked().audio.as_deref(), Some("101"));
    }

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
