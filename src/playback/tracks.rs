//! What the server says a file contains, and which tracks to start it on.

use crate::media::progress::Picked;
use crate::media::{Part, Pick, Stream, Track};
use crate::server::Server;

/// The tracks the server would start an item on, in the form mpv wants them: `aid` and
/// `sid` are 1-based positions among the tracks of that type in the file, which is not
/// the same thing as the stream ids the server uses.
#[derive(Debug, Clone, PartialEq)]
pub struct Tracks {
    pub audio: Option<i64>,
    pub subtitle: Subtitle,
    pub ids: StreamIds,
}

/// The server's stream ids of the tracks inside the file, in the order mpv numbers them,
/// so a track mpv reports can be named back to the server. Sidecar subtitles are left out:
/// mpv puts those after the embedded ones, so their numbering depends on what we handed
/// it rather than on the file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamIds {
    pub audio: Vec<String>,
    pub subtitle: Vec<String>,
    /// The server's id for the sidecar handed to mpv, if one was. mpv numbers it straight
    /// after the subtitles in the file.
    pub sidecar: Option<String>,
    /// Where that sidecar is fetched from. Kept apart from the subtitle chosen, so that a
    /// conversion switched off the sidecar and onto a subtitle inside the file can be
    /// switched back again.
    pub sidecar_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Subtitle {
    Off,
    Embedded(i64),
    /// A sidecar file the server holds rather than a track inside the video.
    External(String),
}

impl Tracks {
    /// `None` when the part carries no streams at all, which is how a listing arrives:
    /// better to leave mpv to its own defaults than to assert subtitles are off.
    pub(super) fn from_part(server: &Server, part: &Part) -> Option<Self> {
        if part.streams.is_empty() {
            return None;
        }
        let subtitle = subtitle(server, &part.streams);
        Some(Self {
            audio: position(&part.streams, Track::Audio),
            ids: StreamIds {
                audio: ids(&part.streams, Track::Audio),
                subtitle: ids(&part.streams, Track::Subtitle),
                sidecar: part
                    .streams
                    .iter()
                    .find(|s| s.kind == Some(Track::Subtitle) && s.selected == Some(true))
                    .filter(|s| s.external.is_some())
                    .and_then(|s| s.id.clone()),
                sidecar_url: match &subtitle {
                    Subtitle::External(url) => Some(url.clone()),
                    _ => None,
                },
            },
            subtitle,
        })
    }

    /// The same tracks with a controller's picks made, by the server's ids. A pick that
    /// names nothing this file has is left unmade, and said so.
    ///
    /// The only sidecar that can be picked is the one handed to mpv at the start, since
    /// that is the only one whose url is known.
    pub fn picking(&self, audio: Option<&str>, subtitle: Option<&Pick>) -> Tracks {
        let mut tracks = self.clone();
        if let Some(id) = audio {
            match self.number(Track::Audio, id) {
                Some(n) => tracks.audio = Some(n),
                None => tracing::info!("no audio track {id} in this file"),
            }
        }
        match subtitle {
            None => {}
            Some(Pick::Off) => tracks.subtitle = Subtitle::Off,
            Some(Pick::Stream(id)) => match self.number(Track::Subtitle, id) {
                Some(n) => tracks.subtitle = Subtitle::Embedded(n),
                None => match (&self.ids.sidecar, &self.ids.sidecar_url) {
                    (Some(sidecar), Some(url)) if sidecar == id => {
                        tracks.subtitle = Subtitle::External(url.clone());
                    }
                    _ => tracing::info!("no subtitle track {id} in this file"),
                },
            },
        }
        tracks
    }

    /// What mpv is told to select, as `aid` and `sid`, for a file handed over with a
    /// subtitle file of its own or without.
    ///
    /// A conversion holds only the tracks the server put in it: the one sound track asked
    /// for, and no subtitle tracks at all. Numbered as in the file, the second sound track
    /// would be `aid=2` in a stream that has one - which mpv answers by selecting no sound
    /// at all. So there mpv takes what it is given, and shows a subtitle only where it
    /// was handed one to fetch - a sidecar, or one the server lifted out of the file for
    /// the conversion. Anything else asked for is burned into the picture, or is off.
    pub fn args(&self, converted: bool, sidecar: bool) -> [String; 2] {
        if !converted {
            return [self.audio_arg(), self.subtitle_arg()];
        }
        let subtitle = if sidecar { "auto" } else { "no" };
        ["auto".into(), subtitle.into()]
    }

    pub fn audio_arg(&self) -> String {
        self.audio.map_or("auto".into(), |n| n.to_string())
    }

    pub fn subtitle_arg(&self) -> String {
        match &self.subtitle {
            Subtitle::Off => "no".into(),
            Subtitle::Embedded(n) => n.to_string(),
            // mpv selects an added sidecar on its own.
            Subtitle::External(_) => "auto".into(),
        }
    }

    /// The server's id for the chosen subtitle, where it is a track inside the file.
    ///
    /// What the server has to be told to keep one through a conversion: `sid` counts
    /// tracks in the original file, and a converted stream does not have them. Plex burns
    /// it into the picture; Jellyfin burns in a picture subtitle and hands text back as a
    /// file of its own. A sidecar needs none of this - mpv fetches it itself and lays it
    /// over whatever it is playing.
    pub fn burned(&self) -> Option<&str> {
        match self.subtitle {
            Subtitle::Embedded(n) => self
                .ids
                .subtitle
                .get(usize::try_from(n).ok()?.checked_sub(1)?)
                .map(String::as_str),
            _ => None,
        }
    }

    /// The tracks as they were asked for, by the server's ids.
    pub fn asked(&self) -> Picked {
        Picked {
            audio: self.audio_id().map(str::to_owned),
            subtitle: match self.subtitle {
                Subtitle::Off => Some(Pick::Off),
                Subtitle::Embedded(_) => self.burned().map(|id| Pick::Stream(id.into())),
                Subtitle::External(_) => self.ids.sidecar.clone().map(Pick::Stream),
            },
        }
    }

    /// The sound track to play, by the server's id for it.
    pub fn audio_id(&self) -> Option<&str> {
        let position = usize::try_from(self.audio?).ok()?.checked_sub(1)?;
        self.ids.audio.get(position).map(String::as_str)
    }

    /// Where the server's stream sits among the file's tracks of its kind, in mpv's
    /// numbering.
    pub fn number(&self, kind: Track, id: &str) -> Option<i64> {
        let ids = match kind {
            Track::Audio => &self.ids.audio,
            Track::Subtitle => &self.ids.subtitle,
            _ => return None,
        };
        ids.iter()
            .position(|known| known == id)
            .map(|i| i as i64 + 1)
    }

    pub fn sub_file(&self) -> Option<&str> {
        match &self.subtitle {
            Subtitle::External(url) => Some(url),
            _ => None,
        }
    }
}

/// Where the selected stream of this type sits among its own kind, counting from one.
fn position(streams: &[Stream], kind: Track) -> Option<i64> {
    streams
        .iter()
        .filter(|s| s.kind == Some(kind))
        .position(|s| s.selected == Some(true))
        .map(|i| i as i64 + 1)
}

/// Empty when any id is missing, since a gap would shift every position after it and
/// quietly write the wrong track back.
fn ids(streams: &[Stream], kind: Track) -> Vec<String> {
    streams
        .iter()
        .filter(|s| s.kind == Some(kind))
        .filter(|s| kind != Track::Subtitle || s.external.is_none())
        .map(|s| s.id.clone())
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default()
}

fn subtitle(server: &Server, streams: &[Stream]) -> Subtitle {
    let selected = streams
        .iter()
        .find(|s| s.kind == Some(Track::Subtitle) && s.selected == Some(true));

    match selected {
        None => Subtitle::Off,
        Some(stream) => match stream.external.as_deref() {
            Some(key) => Subtitle::External(server.file_url(key)),
            // Sidecars are not tracks in the file, so they must not be counted here.
            None => streams
                .iter()
                .filter(|s| s.kind == Some(Track::Subtitle) && s.external.is_none())
                .position(|s| s.selected == Some(true))
                .map_or(Subtitle::Off, |i| Subtitle::Embedded(i as i64 + 1)),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playback::fixtures::*;

    #[test]
    fn only_the_tracks_inside_the_file_are_numbered() {
        let streams = vec![
            identified(Track::Video, Some("1"), None),
            identified(Track::Audio, Some("101"), None),
            identified(Track::Audio, Some("102"), None),
            identified(Track::Subtitle, Some("201"), None),
            identified(Track::Subtitle, Some("900"), Some("/library/streams/900")),
            identified(Track::Subtitle, Some("202"), None),
        ];

        assert_eq!(ids(&streams, Track::Audio), vec!["101", "102"]);
        assert_eq!(
            ids(&streams, Track::Subtitle),
            vec!["201", "202"],
            "the sidecar is not a track in the file"
        );
    }

    #[test]
    fn a_stream_with_no_id_drops_the_whole_numbering() {
        let streams = vec![
            identified(Track::Audio, Some("101"), None),
            identified(Track::Audio, None, None),
        ];

        assert!(
            ids(&streams, Track::Audio).is_empty(),
            "a gap would shift every position after it"
        );
    }

    #[test]
    fn plex_stream_ids_become_the_positions_mpv_counts_in() {
        // The layout of a real episode: one video, two audio, several subtitles, with
        // the second audio and the second subtitle chosen.
        let part = part(vec![
            stream(Track::Video, false, None),
            stream(Track::Audio, false, None),
            stream(Track::Audio, true, None),
            stream(Track::Subtitle, false, None),
            stream(Track::Subtitle, true, None),
            stream(Track::Subtitle, false, None),
        ]);

        let tracks = Tracks::from_part(&test_server(), &part).expect("streams are present");

        assert_eq!(tracks.audio, Some(2), "counted among audio tracks alone");
        assert_eq!(tracks.subtitle, Subtitle::Embedded(2));
        assert_eq!(tracks.audio_arg(), "2");
        assert_eq!(tracks.subtitle_arg(), "2");
    }

    #[test]
    fn nothing_chosen_in_plex_means_subtitles_stay_off() {
        let part = part(vec![
            stream(Track::Audio, true, None),
            stream(Track::Subtitle, false, None),
        ]);

        let tracks = Tracks::from_part(&test_server(), &part).expect("streams are present");

        assert_eq!(tracks.subtitle, Subtitle::Off);
        assert_eq!(tracks.subtitle_arg(), "no");
        assert_eq!(tracks.sub_file(), None);
    }

    #[test]
    fn a_sidecar_subtitle_is_fetched_rather_than_counted() {
        let part = part(vec![
            stream(Track::Audio, true, None),
            stream(Track::Subtitle, false, None),
            stream(Track::Subtitle, true, Some("/library/streams/77")),
        ]);

        let tracks = Tracks::from_part(&test_server(), &part).expect("streams are present");

        // No token in the url: mpv carries it as a header, which covers the sidecar
        // fetch as much as it covers the media itself.
        assert_eq!(
            tracks.sub_file(),
            Some("http://server:32400/library/streams/77")
        );
        assert_eq!(
            tracks.subtitle_arg(),
            "auto",
            "mpv selects a sidecar it was handed, and it is not a track in the file"
        );
    }

    #[test]
    fn the_sidecar_handed_to_mpv_is_remembered_by_its_own_id() {
        let part = part(vec![
            identified(Track::Audio, Some("101"), None),
            identified(Track::Subtitle, Some("201"), None),
            identified(Track::Subtitle, Some("76"), Some("/library/streams/76")),
            Stream {
                selected: Some(true),
                ..identified(Track::Subtitle, Some("77"), Some("/library/streams/77"))
            },
        ]);

        let tracks = Tracks::from_part(&test_server(), &part).expect("streams are present");

        assert_eq!(tracks.ids.sidecar.as_deref(), Some("77"), "the one chosen");
        assert_eq!(tracks.asked().subtitle, Some(Pick::Stream("77".into())));
    }

    #[test]
    fn sidecars_do_not_shift_the_index_of_an_embedded_subtitle() {
        let part = part(vec![
            stream(Track::Audio, true, None),
            stream(Track::Subtitle, false, Some("/library/streams/77")),
            stream(Track::Subtitle, true, None),
        ]);

        let tracks = Tracks::from_part(&test_server(), &part).expect("streams are present");

        assert_eq!(
            tracks.subtitle,
            Subtitle::Embedded(1),
            "the sidecar is not in the file, so mpv does not count it"
        );
    }

    /// A conversion throws the original track numbering away, so the only way to keep a
    /// subtitle is to have the server paint it on - and that is asked for by the server's id,
    /// not by the position mpv would have counted.
    #[test]
    fn the_chosen_subtitle_is_named_to_plex_by_its_own_id_for_burning_in() {
        let part = part(vec![
            identified(Track::Audio, Some("101"), None),
            identified(Track::Subtitle, Some("201"), None),
            identified(Track::Subtitle, Some("202"), None),
        ]);
        let mut tracks = Tracks::from_part(&test_server(), &part).expect("streams are present");

        tracks.subtitle = Subtitle::Embedded(2);
        assert_eq!(tracks.burned(), Some("202"));
        tracks.subtitle = Subtitle::Embedded(1);
        assert_eq!(tracks.burned(), Some("201"));
    }

    /// A sidecar survives a conversion untouched because it never went through it, and
    /// asking the server to burn in a stream that is not in the file would be a lie.
    #[test]
    fn nothing_is_burned_in_for_a_sidecar_or_for_subtitles_that_are_off() {
        let sidecar = part(vec![
            stream(Track::Audio, true, None),
            stream(Track::Subtitle, true, Some("/library/streams/77")),
        ]);
        assert_eq!(
            Tracks::from_part(&test_server(), &sidecar)
                .expect("streams")
                .burned(),
            None
        );

        let off = part(vec![
            stream(Track::Audio, true, None),
            stream(Track::Subtitle, false, None),
        ]);
        assert_eq!(
            Tracks::from_part(&test_server(), &off)
                .expect("streams")
                .burned(),
            None
        );
    }

    /// The numbering is dropped whole when any id is missing, so there is nothing to name
    /// the chosen track by - and guessing would burn in the wrong one.
    #[test]
    fn a_subtitle_with_no_id_is_not_burned_in_by_guesswork() {
        let part = part(vec![
            identified(Track::Subtitle, Some("201"), None),
            identified(Track::Subtitle, None, None),
        ]);
        let mut tracks = Tracks::from_part(&test_server(), &part).expect("streams are present");

        tracks.subtitle = Subtitle::Embedded(1);
        assert_eq!(tracks.burned(), None);
    }

    #[test]
    fn a_listing_without_streams_leaves_mpv_to_its_own_defaults() {
        assert_eq!(Tracks::from_part(&test_server(), &part(vec![])), None);
    }

    #[test]
    fn a_controller_picks_tracks_by_the_servers_ids() {
        let tracks = tracks(Some(1), Subtitle::Off);

        let picked = tracks.picking(Some("102"), Some(&Pick::Stream("201".into())));

        assert_eq!(picked.audio, Some(2));
        assert_eq!(picked.subtitle, Subtitle::Embedded(1));
        assert_eq!(picked.ids, tracks.ids, "still the same file");
    }

    #[test]
    fn a_pick_of_nothing_in_the_file_is_left_unmade() {
        let tracks = tracks(Some(1), Subtitle::Embedded(2));

        let picked = tracks.picking(Some("999"), Some(&Pick::Stream("998".into())));

        assert_eq!(picked, tracks);
    }

    /// A conversion can be switched off the sidecar and onto something else, and then
    /// back, because where the sidecar comes from outlives its being chosen.
    #[test]
    fn the_sidecar_can_be_picked_again_once_it_was_left() {
        let url = "http://server/subs.srt".to_string();
        let tracks = tracks(Some(1), Subtitle::External(url.clone()));

        let off = tracks.picking(None, Some(&Pick::Off));
        assert_eq!(off.subtitle, Subtitle::Off);
        assert_eq!(off.sub_file(), None, "no stale sidecar left on");

        let back = off.picking(None, Some(&Pick::Stream("900".into())));
        assert_eq!(back.subtitle, Subtitle::External(url));
        assert_eq!(back.audio, Some(1), "the sound was not asked about");
    }

    /// A conversion carries one sound track and no subtitle tracks, so the file's numbers
    /// would point mpv at tracks the stream does not have.
    #[test]
    fn mpv_takes_what_a_conversion_holds_rather_than_the_files_numbering() {
        let embedded = tracks(Some(2), Subtitle::Embedded(2));
        assert_eq!(
            embedded.args(false, false),
            ["2".to_string(), "2".to_string()]
        );
        assert_eq!(
            embedded.args(true, false),
            ["auto".to_string(), "no".to_string()],
            "burned into the picture"
        );
        assert_eq!(
            embedded.args(true, true),
            ["auto".to_string(), "auto".to_string()],
            "lifted out of the file, and fetched and selected by mpv"
        );
    }
}
