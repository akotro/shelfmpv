use serde::Deserialize;

use super::de;

/// Every Plex response is `{"MediaContainer": {...}}`.
#[derive(Debug, Clone, Deserialize)]
pub struct Envelope {
    #[serde(rename = "MediaContainer")]
    pub media_container: MediaContainer,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaContainer {
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub size: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub total_size: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub offset: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub title1: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub title2: Option<String>,
    /// The server's own identity, from `/identity`. Play queues are built from a URI
    /// naming the server, and the wrong name there is not an error, only an empty queue.
    #[serde(default, deserialize_with = "de::opt_string")]
    pub machine_identifier: Option<String>,

    /// Plex writes these with a capital `ID`, which is not what `camelCase` produces
    /// from the field name. Named outright, because getting it wrong is not an error -
    /// the field simply never arrives.
    #[serde(default, rename = "playQueueID", deserialize_with = "de::opt_i64")]
    pub play_queue_id: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub play_queue_version: Option<i64>,
    /// How long the queue really is. The reply to creating one is only a window onto it.
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub play_queue_total_count: Option<i64>,
    #[serde(
        default,
        rename = "playQueueSelectedItemID",
        deserialize_with = "de::opt_i64"
    )]
    pub play_queue_selected_item_id: Option<i64>,

    /// What the server made of a request to play something. With `hasMDE=1` the answer
    /// arrives in the `mde` pair; without it, in the `general` pair. Neither is promised,
    /// so a container carrying no verdict at all is a server that did not object.
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub mde_decision_code: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub mde_decision_text: Option<String>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub general_decision_code: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub general_decision_text: Option<String>,

    #[serde(default, rename = "Directory")]
    pub directory: Vec<Directory>,
    #[serde(default, rename = "Metadata")]
    pub metadata: Vec<Metadata>,
    #[serde(default, rename = "Hub")]
    pub hub: Vec<Hub>,
}

impl MediaContainer {
    /// Total item count for pagination, falling back to `size` when the server omits
    /// `totalSize` (it only appears on paginated endpoints).
    pub fn total(&self) -> i64 {
        self.total_size.or(self.size).unwrap_or(0)
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Directory {
    #[serde(default, deserialize_with = "de::opt_string")]
    pub key: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub uuid: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub title: Option<String>,
    #[serde(default, rename = "type", deserialize_with = "de::opt_string")]
    pub kind: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub agent: Option<String>,
    /// On `/library/sections/{id}/filters`, the query parameter this facet narrows by.
    #[serde(default, deserialize_with = "de::opt_string")]
    pub filter: Option<String>,
    /// `string` and `integer` facets list their possible values at `key`. A `boolean` one
    /// has no list: there is only the one choice, so picking the facet is picking it.
    #[serde(default, deserialize_with = "de::opt_string")]
    pub filter_type: Option<String>,
    /// On `/library/sections/{id}/sorts`, the same ordering the other way round.
    #[serde(default, deserialize_with = "de::opt_string")]
    pub desc_key: Option<String>,
    /// Which way round a sort is normally wanted: newest first, but titles A to Z.
    #[serde(default, deserialize_with = "de::opt_string")]
    pub default_direction: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hub {
    #[serde(default, deserialize_with = "de::opt_string")]
    pub title: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub hub_identifier: Option<String>,
    /// What kind of shelf this is, without saying which library it came from.
    #[serde(default, deserialize_with = "de::opt_string")]
    pub context: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub hub_key: Option<String>,
    /// Where the shelf goes on in full. `hub_key` is only the handful of items already
    /// shown, listed again; this is the query they were taken from.
    #[serde(default, deserialize_with = "de::opt_string")]
    pub key: Option<String>,
    /// Whether the server has more than it put on the shelf.
    #[serde(default, deserialize_with = "de::opt_bool")]
    pub more: Option<bool>,
    #[serde(default, rename = "type", deserialize_with = "de::opt_string")]
    pub kind: Option<String>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub size: Option<i64>,
    #[serde(default, rename = "Metadata")]
    pub metadata: Vec<Metadata>,
    #[serde(default, rename = "Directory")]
    pub directory: Vec<Directory>,
}

impl Hub {
    /// Whether a name written down by a viewer points at this shelf.
    ///
    /// Two names are accepted because the obvious one is not writable. `hubIdentifier`
    /// carries the library's number for per-library shelves - `movie.recentlyadded.1` -
    /// which is no good in a config file, since it changes when libraries are added or
    /// removed. `context` says the same thing without the number, so its `hub.` prefix is
    /// dropped and `movie.recentlyadded` names that shelf on any server.
    pub fn is_called(&self, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() {
            return false;
        }
        let same = |value: &str| value.eq_ignore_ascii_case(name);

        self.hub_identifier.as_deref().is_some_and(same)
            || self.context.as_deref().is_some_and(|context| {
                same(context) || context.strip_prefix("hub.").is_some_and(same)
            })
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Metadata {
    #[serde(default, deserialize_with = "de::opt_string")]
    pub rating_key: Option<String>,
    /// A queue can hold the same item twice, so position is identified by this rather
    /// than by `rating_key`. Only present on items that came from a play queue.
    #[serde(default, rename = "playQueueItemID", deserialize_with = "de::opt_i64")]
    pub play_queue_item_id: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub key: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub guid: Option<String>,
    #[serde(default, rename = "type", deserialize_with = "de::opt_string")]
    pub kind: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub title: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub summary: Option<String>,

    #[serde(default, deserialize_with = "de::opt_string")]
    pub parent_rating_key: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub parent_title: Option<String>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub parent_index: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub grandparent_rating_key: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub grandparent_title: Option<String>,

    #[serde(default, deserialize_with = "de::opt_i64")]
    pub index: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub year: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub duration: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub view_offset: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub view_count: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub leaf_count: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub viewed_leaf_count: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub child_count: Option<i64>,
    /// Who put it out: a record label on an album, a network on a show.
    #[serde(default, deserialize_with = "de::opt_string")]
    pub studio: Option<String>,
    /// `audio` or `video`, on a playlist. What it holds, which decides what kind of queue
    /// playing out of it builds.
    #[serde(default, deserialize_with = "de::opt_string")]
    pub playlist_type: Option<String>,
    /// Set on a playlist the server maintains from a query rather than one built by hand.
    #[serde(default, deserialize_with = "de::opt_bool")]
    pub smart: Option<bool>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub last_viewed_at: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub added_at: Option<i64>,

    #[serde(default, deserialize_with = "de::opt_string")]
    pub thumb: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub art: Option<String>,
    /// A playlist's artwork, which is a mosaic the server builds out of what is on it. It
    /// has no `thumb` or `art` of its own, so this is the only picture there is.
    #[serde(default, deserialize_with = "de::opt_string")]
    pub composite: Option<String>,

    #[serde(default, rename = "Media")]
    pub media: Vec<Media>,
    /// Only present when the request asked for `includeMarkers`.
    #[serde(default, rename = "Marker")]
    pub marker: Vec<Marker>,

    /// Who is watching. Only sent by `/status/sessions`.
    #[serde(default, rename = "User")]
    pub user: Option<User>,
    /// What they are watching it on. Only sent by `/status/sessions`, and the thing that
    /// makes an item a session rather than a library row.
    #[serde(default, rename = "Player")]
    pub player: Option<Player>,
}

/// Whose session it is.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct User {
    #[serde(default, deserialize_with = "de::opt_string")]
    pub title: Option<String>,
}

/// The client a session is running on, as the server sees it.
///
/// The sibling `Session` element is deliberately not modelled: the only fields on it are
/// bandwidth and a wan/lan label, and its `id` is a token. Nothing here is worth reading a
/// credential next to.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Player {
    /// The name of the machine, as its owner set it - `keiko`, `Pixel 7`.
    #[serde(default, deserialize_with = "de::opt_string")]
    pub title: Option<String>,
    /// The application - `plexmpv`, `Plex for Android`.
    #[serde(default, deserialize_with = "de::opt_string")]
    pub product: Option<String>,
    /// `playing`, `paused` or `buffering`.
    #[serde(default, deserialize_with = "de::opt_string")]
    pub state: Option<String>,
}

/// A stretch of an episode the server has recognised as skippable.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Marker {
    #[serde(default, rename = "type", deserialize_with = "de::opt_string")]
    pub kind: Option<String>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub start_time_offset: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub end_time_offset: Option<i64>,
}

impl Metadata {
    /// Human-facing label: `Show - S01E02 - Episode` for episodes, `Movie (2001)` for
    /// movies, bare title otherwise.
    pub fn display_title(&self) -> String {
        let title = self.title.as_deref().unwrap_or("Untitled");
        match self.kind.as_deref() {
            Some("episode") => {
                let show = self.grandparent_title.as_deref().unwrap_or("Unknown");
                let season = self.parent_index.unwrap_or(0);
                let episode = self.index.unwrap_or(0);
                format!("{show} - S{season:02}E{episode:02} - {title}")
            }
            Some("movie") => match self.year {
                Some(year) => format!("{title} ({year})"),
                None => title.to_string(),
            },
            // "Season 6" says nothing on its own, and Recently Added lists seasons
            // alongside films and albums.
            Some("season") => match self.parent_title.as_deref() {
                Some(show) => format!("{show} - {title}"),
                None => title.to_string(),
            },
            // An album or track title on its own is ambiguous across a big library, so
            // lead with the artist - one level up for an album, two for a track.
            Some("album") => match self.parent_title.as_deref() {
                Some(artist) => format!("{artist} - {title}"),
                None => title.to_string(),
            },
            Some("track") => match self.grandparent_title.as_deref() {
                Some(artist) => format!("{artist} - {title}"),
                None => title.to_string(),
            },
            _ => title.to_string(),
        }
    }

    pub fn progress(&self) -> Option<f64> {
        let duration = self.duration.filter(|d| *d > 0)? as f64;
        let offset = self.view_offset? as f64;
        Some((offset / duration).clamp(0.0, 1.0))
    }

    pub fn is_watched(&self) -> bool {
        match self.kind.as_deref() {
            // Containers carry no viewCount of their own, only leaf tallies.
            Some("show" | "season" | "artist" | "album") => {
                matches!((self.viewed_leaf_count, self.leaf_count),
                    (Some(seen), Some(total)) if total > 0 && seen >= total)
            }
            _ => self.view_count.unwrap_or(0) > 0,
        }
    }

    /// Highest-resolution `Media` entry, which is what direct play should use.
    pub fn best_media(&self) -> Option<&Media> {
        self.media.get(self.best_media_index()?)
    }

    /// Where the chosen `Media` sits. Plex names a version by its position, so asking the
    /// server about the file we are about to open means naming the same index; deriving
    /// both from one rule is what keeps the two answers about the same version.
    pub fn best_media_index(&self) -> Option<usize> {
        self.media
            .iter()
            .enumerate()
            .max_by_key(|(_, m)| m.height.unwrap_or(0))
            .map(|(index, _)| index)
    }

    /// The playable `Part` of the best `Media`.
    pub fn best_part(&self) -> Option<&Part> {
        self.best_media()?.part.first()
    }

    /// Whether this is something playing right now rather than something sitting in a
    /// library.
    ///
    /// The distinction matters because the two describe different things. A session says
    /// who is watching, on what, and how far in they are; the library's copy of the same
    /// item knows none of that, and the offset it carries belongs to whoever is asking
    /// rather than to the person watching. So the library's copy must never stand in for a
    /// session, however much fuller it looks.
    pub fn is_session(&self) -> bool {
        self.player.is_some()
    }

    /// The picture to show for this item, in the order of how well it suits a poster
    /// frame. A playlist has neither `thumb` nor `art`, only the mosaic the server builds
    /// out of what is on it, so without `composite` every playlist row would be blank.
    pub fn artwork(&self) -> Option<&str> {
        self.thumb
            .as_deref()
            .or(self.art.as_deref())
            .or(self.composite.as_deref())
    }

    /// The video stream of the part that would actually be opened, so that what is
    /// described is what would play.
    pub fn video_stream(&self) -> Option<&Stream> {
        self.best_part()?
            .stream
            .iter()
            .find(|stream| stream.stream_type == Some(VIDEO))
    }

    /// The audio stream that would actually be heard: the one the server says is selected,
    /// or the first if it says nothing. A film carries several and only one of them plays.
    pub fn audio_stream(&self) -> Option<&Stream> {
        let streams = &self.best_part()?.stream;
        let audio = || streams.iter().filter(|s| s.stream_type == Some(AUDIO));
        audio()
            .find(|stream| stream.selected == Some(true))
            .or_else(|| audio().next())
    }
}

const VIDEO: i64 = 1;
const AUDIO: i64 = 2;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Media {
    #[serde(default, deserialize_with = "de::opt_string")]
    pub id: Option<String>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub duration: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub bitrate: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub width: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub height: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub video_codec: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub audio_codec: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub container: Option<String>,
    #[serde(default, deserialize_with = "de::opt_f64")]
    pub aspect_ratio: Option<f64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub audio_channels: Option<i64>,
    /// What the audio really is, past the codec: `dolby truehd + dolby atmos`, `ma + dts:x`,
    /// `ma`, `lc`. Present at this level, so the object formats can be named without
    /// asking for the streams.
    #[serde(default, deserialize_with = "de::opt_string")]
    pub audio_profile: Option<String>,
    /// Already a label rather than a number: `24p`, `60p`, `PAL`.
    #[serde(default, deserialize_with = "de::opt_string")]
    pub video_frame_rate: Option<String>,
    #[serde(default, rename = "Part")]
    pub part: Vec<Part>,
}

impl Media {
    /// The object audio format, which the codec alone does not tell you: a TrueHD track
    /// may or may not carry Atmos, and a DTS-HD MA track may or may not carry DTS:X.
    pub fn object_audio(&self) -> Option<&'static str> {
        let profile = self.audio_profile.as_deref()?.to_ascii_lowercase();
        match () {
            () if profile.contains("atmos") => Some("Atmos"),
            () if profile.contains("dts:x") => Some("DTS:X"),
            () => None,
        }
    }

    /// The speaker layout, named the way a viewer would say it.
    ///
    /// Counted from the channels rather than read from the stream's own
    /// `audioChannelLayout`, which is not sent with a library listing. The counts that do
    /// not have a household name are given as a count, which is at least not wrong.
    pub fn channels(&self) -> Option<String> {
        match self.audio_channels? {
            1 => Some("mono".into()),
            2 => Some("stereo".into()),
            6 => Some("5.1".into()),
            8 => Some("7.1".into()),
            other if other > 0 => Some(format!("{other}ch")),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Part {
    #[serde(default, deserialize_with = "de::opt_string")]
    pub id: Option<String>,
    /// Server-relative path to the raw file, e.g. `/library/parts/123/456/file.mkv`.
    #[serde(default, deserialize_with = "de::opt_string")]
    pub key: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub file: Option<String>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub size: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub duration: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub container: Option<String>,
    #[serde(default, rename = "Stream")]
    pub stream: Vec<Stream>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stream {
    #[serde(default, deserialize_with = "de::opt_string")]
    pub id: Option<String>,
    /// 1 = video, 2 = audio, 3 = subtitle.
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub stream_type: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub codec: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub language: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub language_tag: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub display_title: Option<String>,
    #[serde(default, deserialize_with = "de::opt_bool")]
    pub selected: Option<bool>,
    /// Present only on external subtitle streams.
    #[serde(default, deserialize_with = "de::opt_string")]
    pub key: Option<String>,

    /// Dolby Vision and HDR10+ are announced by flags whose names `camelCase` would never
    /// produce, so they are named outright. Getting one wrong is not an error - the field
    /// simply never arrives and everything quietly looks like plain HDR.
    #[serde(default, rename = "DOVIPresent", deserialize_with = "de::opt_bool")]
    pub dovi_present: Option<bool>,
    #[serde(
        default,
        rename = "HDR10PlusPresent",
        deserialize_with = "de::opt_bool"
    )]
    pub hdr10_plus_present: Option<bool>,
    /// The transfer characteristic, which is what says HDR at all: `smpte2084` is PQ and
    /// `arib-std-b67` is HLG. Anything else, `bt709` included, is ordinary range.
    #[serde(default, deserialize_with = "de::opt_string")]
    pub color_trc: Option<String>,
    /// Bits per sample. On a video stream this is the colour depth, on an audio stream the
    /// sample depth - the same word for two different things, which is why it is read off
    /// whichever stream is being described rather than off the file.
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub bit_depth: Option<i64>,
    /// Audio only, in Hz.
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub sampling_rate: Option<i64>,
    /// What the stream itself calls its layout: `stereo`, `5.1(side)`, `7.1`. More exact
    /// than counting the channels, but absent from every listing.
    #[serde(default, deserialize_with = "de::opt_string")]
    pub audio_channel_layout: Option<String>,
}

/// Transfer characteristics that mean high dynamic range.
const PQ: &str = "smpte2084";
const HLG: &str = "arib-std-b67";

impl Stream {
    /// How the dynamic range should be named, or `None` for ordinary range.
    ///
    /// Worked out from the flags rather than taken from the server's own `displayTitle`,
    /// which reads `4K DoVi/HDR10` - it leads with the resolution, which is already shown
    /// beside this and would read twice.
    ///
    /// Dolby Vision is carried over a base of HDR10 or HDR10+ rather than instead of one,
    /// and Plex's own apps name both, so these compose rather than choosing a winner.
    pub fn dynamic_range(&self) -> Option<String> {
        let dolby_vision = self.dovi_present.unwrap_or(false);
        let base = if self.hdr10_plus_present.unwrap_or(false) {
            Some("HDR10+")
        } else {
            match self.color_trc.as_deref() {
                Some(PQ) => Some("HDR10"),
                Some(HLG) => Some("HLG"),
                _ => None,
            }
        };

        match (dolby_vision, base) {
            (true, Some(base)) => Some(format!("DoVi/{base}")),
            // Profile 5 carries no HDR10 base layer to fall back on.
            (true, None) => Some("DoVi".into()),
            (false, Some(base)) => Some(base.to_string()),
            (false, None) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sessions are the one listing that carries `User` and `Player`, and they are what
    /// tells a session apart from a library row. The JSON is a cut-down copy of a real
    /// `/status/sessions` answer.
    #[test]
    fn a_session_carries_who_is_watching_and_what_they_are_watching_on() {
        let container: MediaContainer = serde_json::from_str(
            r#"{"MediaContainer":{"size":1,"Metadata":[
                {"type":"track","title":"Change","ratingKey":"9499","duration":295454,
                 "viewOffset":179434,"sessionKey":"4",
                 "User":{"id":"1","title":"kotro"},
                 "Player":{"address":"192.168.68.81","device":"linux","product":"plexmpv",
                           "platform":"linux","state":"playing","title":"keiko"},
                 "Session":{"id":"token=secret","bandwidth":3086,"location":"wan"}}
            ]}}"#,
        )
        .map(|envelope: Envelope| envelope.media_container)
        .expect("a session list");

        let session = container.metadata.first().expect("one session");
        assert!(session.is_session());
        assert_eq!(
            session.user.as_ref().and_then(|u| u.title.as_deref()),
            Some("kotro")
        );
        let player = session.player.as_ref().expect("a player");
        assert_eq!(player.title.as_deref(), Some("keiko"));
        assert_eq!(player.product.as_deref(), Some("plexmpv"));
        assert_eq!(player.state.as_deref(), Some("playing"));
    }

    /// Anything out of a library is not a session, however fully it is described.
    #[test]
    fn a_library_row_is_not_a_session() {
        assert!(!Metadata::default().is_session());
    }

    /// The codec does not say whether the object formats are there: a TrueHD track may or
    /// may not carry Atmos, and DTS-HD MA may or may not carry DTS:X. Every profile string
    /// here is one the library actually holds.
    #[test]
    fn object_audio_is_read_off_the_profile_rather_than_the_codec() {
        let media = |profile: &str| Media {
            audio_profile: Some(profile.into()),
            ..Media::default()
        };

        assert_eq!(
            media("dolby truehd + dolby atmos").object_audio(),
            Some("Atmos")
        );
        assert_eq!(
            media("dolby digital plus + dolby atmos").object_audio(),
            Some("Atmos"),
            "the carrying codec is not what decides it"
        );
        assert_eq!(media("ma + dts:x").object_audio(), Some("DTS:X"));
        assert_eq!(
            media("ma").object_audio(),
            None,
            "lossless is not the same as object audio"
        );
        assert_eq!(media("lc").object_audio(), None);
        assert_eq!(Media::default().object_audio(), None);
        assert_eq!(
            media("Dolby TrueHD + Dolby Atmos").object_audio(),
            Some("Atmos"),
            "the server's wording is not promised to stay lower case"
        );
    }

    /// A layout is what a viewer would say, and the counts without a household name are
    /// given as counts rather than guessed at.
    #[test]
    fn a_speaker_layout_is_named_where_it_has_a_name() {
        let media = |channels: i64| Media {
            audio_channels: Some(channels),
            ..Media::default()
        };

        assert_eq!(media(8).channels().as_deref(), Some("7.1"));
        assert_eq!(media(6).channels().as_deref(), Some("5.1"));
        assert_eq!(media(2).channels().as_deref(), Some("stereo"));
        assert_eq!(media(1).channels().as_deref(), Some("mono"));
        assert_eq!(
            media(3).channels().as_deref(),
            Some("3ch"),
            "no household name, so it is counted rather than invented"
        );
        assert_eq!(Media::default().channels(), None);
    }

    /// The flags Plex announces dynamic range with are not names `camelCase` produces, so
    /// a wrong guess is silent: the field never arrives and Dolby Vision quietly reads as
    /// plain HDR. Parsed from the server's own wording rather than built by hand.
    #[test]
    fn dolby_vision_is_named_alongside_the_base_layer_it_rides_on() {
        let stream = |json: &str| serde_json::from_str::<Stream>(json).expect("a stream parses");

        // Taken verbatim from a 4K disc rip; the server renders this "4K DoVi/HDR10+".
        assert_eq!(
            stream(
                r#"{"streamType":1,"codec":"hevc","DOVIPresent":true,
                    "HDR10PlusPresent":true,"colorTrc":"smpte2084"}"#
            )
            .dynamic_range()
            .as_deref(),
            Some("DoVi/HDR10+"),
            "both are named, because one is carried over the other"
        );

        assert_eq!(
            stream(r#"{"streamType":1,"DOVIPresent":true,"colorTrc":"smpte2084"}"#)
                .dynamic_range()
                .as_deref(),
            Some("DoVi/HDR10")
        );
        assert_eq!(
            stream(r#"{"streamType":1,"colorTrc":"smpte2084"}"#)
                .dynamic_range()
                .as_deref(),
            Some("HDR10")
        );
        assert_eq!(
            stream(r#"{"streamType":1,"colorTrc":"arib-std-b67"}"#)
                .dynamic_range()
                .as_deref(),
            Some("HLG")
        );
        assert_eq!(
            stream(r#"{"streamType":1,"DOVIPresent":true}"#)
                .dynamic_range()
                .as_deref(),
            Some("DoVi"),
            "profile 5 has no HDR10 base layer to fall back on"
        );
        assert_eq!(
            stream(r#"{"streamType":1,"codec":"h264","colorTrc":"bt709"}"#).dynamic_range(),
            None,
            "ordinary range is said by saying nothing"
        );
        assert_eq!(
            stream(r#"{"streamType":1,"codec":"h264"}"#).dynamic_range(),
            None,
            "a server that mentions no colour at all is not HDR"
        );
    }

    /// What is described has to be what would play, so the stream is taken from the part
    /// that would actually be opened rather than from whichever version came first.
    #[test]
    fn the_video_stream_described_is_the_one_that_would_play() {
        let item: Metadata = serde_json::from_str(
            r#"{"title":"Kassa","Media":[{"videoCodec":"hevc","Part":[{"Stream":[
                {"streamType":2,"codec":"truehd","DOVIPresent":true},
                {"streamType":1,"codec":"hevc","colorTrc":"smpte2084"}
            ]}]}]}"#,
        )
        .expect("an item parses");

        let video = item.video_stream().expect("there is a video stream");
        assert_eq!(video.codec.as_deref(), Some("hevc"));
        assert_eq!(
            video.dynamic_range().as_deref(),
            Some("HDR10"),
            "and not the audio stream, which is listed first and carries a stray flag"
        );

        let music: Metadata = serde_json::from_str(
            r#"{"title":"a track","Media":[{"Part":[{"Stream":[
                {"streamType":2,"codec":"flac"}
            ]}]}]}"#,
        )
        .expect("an item parses");
        assert!(
            music.video_stream().is_none(),
            "nothing to say about the picture when there is none"
        );
    }

    /// A name written into a config file has to survive libraries being added and removed,
    /// and the obvious name does not: `hubIdentifier` has the library's number in it.
    #[test]
    fn a_shelf_answers_to_its_context_as_well_as_to_its_numbered_identifier() {
        let hub: Hub = serde_json::from_str(
            r#"{"title":"Recently Added in Movies",
                "hubIdentifier":"movie.recentlyadded.1",
                "context":"hub.movie.recentlyadded"}"#,
        )
        .expect("a hub parses");

        assert!(hub.is_called("movie.recentlyadded.1"), "its own identifier");
        assert!(hub.is_called("hub.movie.recentlyadded"), "its context");
        assert!(
            hub.is_called("movie.recentlyadded"),
            "the context without its prefix, the only one of the three names with no library \
             number in it"
        );
        assert!(
            hub.is_called(" MOVIE.RecentlyAdded "),
            "trimmed and case folded"
        );
        assert!(!hub.is_called("music.recent.added"), "a different shelf");
        assert!(!hub.is_called(""), "an empty name names nothing");
    }

    fn episode() -> Metadata {
        Metadata {
            kind: Some("episode".into()),
            title: Some("Kassa".into()),
            grandparent_title: Some("Andor".into()),
            parent_index: Some(1),
            index: Some(2),
            ..Default::default()
        }
    }

    #[test]
    fn episodes_render_show_and_numbering() {
        assert_eq!(episode().display_title(), "Andor - S01E02 - Kassa");
    }

    #[test]
    fn episodes_fall_back_when_parentage_is_missing() {
        let orphan = Metadata {
            kind: Some("episode".into()),
            title: Some("Kassa".into()),
            ..Default::default()
        };
        assert_eq!(orphan.display_title(), "Unknown - S00E00 - Kassa");
    }

    #[test]
    fn movies_render_with_year_when_known() {
        let mut movie = Metadata {
            kind: Some("movie".into()),
            title: Some("Fitzcarraldo".into()),
            year: Some(1982),
            ..Default::default()
        };
        assert_eq!(movie.display_title(), "Fitzcarraldo (1982)");

        movie.year = None;
        assert_eq!(movie.display_title(), "Fitzcarraldo");
    }

    /// Recently Added lists seasons next to films and albums, where a bare "Season 6"
    /// names nothing at all.
    #[test]
    fn a_season_is_named_after_the_show_it_belongs_to() {
        let season = Metadata {
            kind: Some("season".into()),
            title: Some("Season 6".into()),
            index: Some(6),
            parent_title: Some("Slow Horses".into()),
            ..Default::default()
        };
        assert_eq!(season.display_title(), "Slow Horses - Season 6");
    }

    #[test]
    fn a_season_without_a_show_keeps_what_it_has() {
        let orphan = Metadata {
            kind: Some("season".into()),
            title: Some("Specials".into()),
            ..Default::default()
        };
        assert_eq!(orphan.display_title(), "Specials");
    }

    /// An artist is already its own full name, and Plex's Recently Played Music shelf is
    /// a list of them, so there is nothing to prefix it with.
    #[test]
    fn an_artist_is_shown_under_its_own_name() {
        let artist = Metadata {
            kind: Some("artist".into()),
            title: Some("Phoebe Bridgers".into()),
            ..Default::default()
        };
        assert_eq!(artist.display_title(), "Phoebe Bridgers");
    }

    #[test]
    fn other_kinds_and_missing_titles_degrade_gracefully() {
        let show = Metadata {
            kind: Some("show".into()),
            title: Some("The Bear".into()),
            year: Some(2022),
            ..Default::default()
        };
        assert_eq!(show.display_title(), "The Bear");
        assert_eq!(Metadata::default().display_title(), "Untitled");
    }

    #[test]
    fn music_leads_with_the_artist() {
        let album = Metadata {
            kind: Some("album".into()),
            title: Some("Spiderland".into()),
            parent_title: Some("Slint".into()),
            ..Default::default()
        };
        assert_eq!(album.display_title(), "Slint - Spiderland");

        // A track's artist is two levels up, since its parent is the album.
        let track = Metadata {
            kind: Some("track".into()),
            title: Some("Good Morning, Captain".into()),
            parent_title: Some("Spiderland".into()),
            grandparent_title: Some("Slint".into()),
            ..Default::default()
        };
        assert_eq!(track.display_title(), "Slint - Good Morning, Captain");

        let orphan = Metadata {
            kind: Some("album".into()),
            title: Some("Untitled Bootleg".into()),
            ..Default::default()
        };
        assert_eq!(orphan.display_title(), "Untitled Bootleg");
    }

    #[test]
    fn progress_is_a_fraction_of_duration() {
        let item = Metadata {
            duration: Some(1000),
            view_offset: Some(250),
            ..Default::default()
        };
        assert_eq!(item.progress(), Some(0.25));
    }

    #[test]
    fn progress_needs_both_halves_and_never_escapes_zero_to_one() {
        let no_offset = Metadata {
            duration: Some(1000),
            ..Default::default()
        };
        assert_eq!(no_offset.progress(), None);

        let zero_duration = Metadata {
            duration: Some(0),
            view_offset: Some(250),
            ..Default::default()
        };
        assert_eq!(zero_duration.progress(), None);

        // Plex sometimes reports an offset past the end of the file.
        let overshoot = Metadata {
            duration: Some(1000),
            view_offset: Some(5000),
            ..Default::default()
        };
        assert_eq!(overshoot.progress(), Some(1.0));
    }

    #[test]
    fn leaves_decide_watched_state_for_containers() {
        let mut show = Metadata {
            kind: Some("show".into()),
            leaf_count: Some(24),
            viewed_leaf_count: Some(24),
            ..Default::default()
        };
        assert!(show.is_watched());

        show.viewed_leaf_count = Some(23);
        assert!(!show.is_watched());

        // A viewCount on a container is meaningless and must not count.
        show.view_count = Some(5);
        assert!(!show.is_watched());
    }

    /// A playlist has neither `thumb` nor `art`, only the mosaic the server builds out of
    /// what is on it, so a poster that looks no further leaves every playlist row blank.
    #[test]
    fn a_playlist_is_pictured_by_its_composite() {
        let mut playlist = Metadata {
            kind: Some("playlist".into()),
            composite: Some("/playlists/10681/composite/1790118065".into()),
            ..Metadata::default()
        };
        assert_eq!(
            playlist.artwork(),
            Some("/playlists/10681/composite/1790118065")
        );

        // Where there is a real poster it still wins, so nothing else changes picture.
        playlist.art = Some("/art".into());
        assert_eq!(playlist.artwork(), Some("/art"));
        playlist.thumb = Some("/thumb".into());
        assert_eq!(playlist.artwork(), Some("/thumb"));

        assert_eq!(Metadata::default().artwork(), None);
    }

    #[test]
    fn containers_without_leaf_counts_are_unwatched() {
        let empty = Metadata {
            kind: Some("season".into()),
            leaf_count: Some(0),
            viewed_leaf_count: Some(0),
            ..Default::default()
        };
        assert!(!empty.is_watched());

        let unknown = Metadata {
            kind: Some("show".into()),
            ..Default::default()
        };
        assert!(!unknown.is_watched());
    }

    #[test]
    fn view_count_decides_watched_state_for_leaves() {
        let mut ep = episode();
        assert!(!ep.is_watched());
        ep.view_count = Some(1);
        assert!(ep.is_watched());
    }

    #[test]
    fn best_media_prefers_the_tallest_and_takes_its_first_part() {
        let item = Metadata {
            media: vec![
                Media {
                    height: Some(480),
                    part: vec![Part {
                        key: Some("/sd".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                Media {
                    height: Some(2160),
                    part: vec![
                        Part {
                            key: Some("/uhd-1".into()),
                            ..Default::default()
                        },
                        Part {
                            key: Some("/uhd-2".into()),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        assert_eq!(item.best_media().unwrap().height, Some(2160));
        assert_eq!(item.best_part().unwrap().key.as_deref(), Some("/uhd-1"));
    }

    #[test]
    fn best_media_is_absent_when_there_is_nothing_to_play() {
        let item = Metadata::default();
        assert!(item.best_media().is_none());
        assert!(item.best_part().is_none());

        let no_parts = Metadata {
            media: vec![Media::default()],
            ..Default::default()
        };
        assert!(no_parts.best_part().is_none());
    }

    #[test]
    fn total_prefers_total_size_and_falls_back_to_size() {
        let paginated = MediaContainer {
            size: Some(50),
            total_size: Some(168),
            ..Default::default()
        };
        assert_eq!(paginated.total(), 168);

        let unpaginated = MediaContainer {
            size: Some(3),
            ..Default::default()
        };
        assert_eq!(unpaginated.total(), 3);
        assert_eq!(MediaContainer::default().total(), 0);
    }

    #[test]
    fn a_realistic_envelope_round_trips() {
        let json = r#"{
          "MediaContainer": {
            "size": "1",
            "totalSize": 168,
            "Metadata": [{
              "ratingKey": 20841,
              "type": "episode",
              "title": "Junk Jungle",
              "grandparentTitle": "THE GHOST IN THE SHELL",
              "parentIndex": "1",
              "index": 3,
              "duration": 1470000,
              "viewOffset": "1176000",
              "Media": [{
                "height": "1080",
                "videoCodec": "h264",
                "Part": [{
                  "key": "/library/parts/1/2/file.mkv",
                  "Stream": [{"streamType": "3", "selected": "1", "language": "日本語"}]
                }]
              }]
            }]
          }
        }"#;

        let container = serde_json::from_str::<Envelope>(json)
            .expect("envelope should parse")
            .media_container;

        assert_eq!(container.total(), 168);
        let item = &container.metadata[0];
        assert_eq!(item.rating_key.as_deref(), Some("20841"));
        assert_eq!(
            item.display_title(),
            "THE GHOST IN THE SHELL - S01E03 - Junk Jungle"
        );
        assert_eq!(item.progress(), Some(0.8));
        assert_eq!(
            item.best_part().unwrap().key.as_deref(),
            Some("/library/parts/1/2/file.mkv")
        );
        let stream = &item.best_part().unwrap().stream[0];
        assert_eq!(stream.stream_type, Some(3));
        assert_eq!(stream.selected, Some(true));
        assert_eq!(stream.language.as_deref(), Some("日本語"));
    }

    #[test]
    fn unknown_fields_and_absent_collections_are_ignored() {
        let json = r#"{"MediaContainer":{"someFutureField":{"nested":true}}}"#;
        let container = serde_json::from_str::<Envelope>(json)
            .expect("unknown fields should not break parsing")
            .media_container;
        assert!(container.metadata.is_empty());
        assert!(container.directory.is_empty());
        assert!(container.hub.is_empty());
    }
}
