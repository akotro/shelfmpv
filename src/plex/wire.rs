//! Plex's own shapes, and how they become the neutral model.
//!
//! Everything in here is named the way Plex names it - `ratingKey`, `viewOffset`, a
//! stream type that is the number 3 - so that the spelling stops at this module. Nothing
//! outside `src/plex/` sees these structs; they are parsed and then turned into
//! `crate::media` types on the way past.
//!
//! The exceptions are `Container`, `Directory` and `Hub`, which are still handed out
//! whole because nothing has been built yet to replace them. They are the list of what
//! is left to do.

use serde::{Deserialize, Deserializer};

use super::de;
use crate::media;

/// Every Plex response is `{"MediaContainer": {...}}`.
#[derive(Debug, Clone, Deserialize)]
pub struct Envelope {
    #[serde(rename = "MediaContainer")]
    pub media_container: Container,
}

/// One Plex response, whatever was asked for.
///
/// Plex answers every question with the same envelope, so most of these are empty most
/// of the time: a library listing fills `items`, a sorts menu fills `directories`, a
/// playback decision fills nothing but the verdict.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Container {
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
    /// What the server's owner named it, from the root. `/identity` does not say.
    #[serde(default, deserialize_with = "de::opt_string")]
    pub friendly_name: Option<String>,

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
    pub directories: Vec<Directory>,
    #[serde(default, rename = "Metadata", deserialize_with = "items")]
    pub items: Vec<media::Item>,
    #[serde(default, rename = "Hub")]
    pub hubs: Vec<Hub>,
}

impl Container {
    /// Parse a whole Plex answer. Fixtures and tests reach for this; the client has its
    /// own path through `read`, which adds the context of what was being asked for.
    pub fn parse(json: &str) -> serde_json::Result<Self> {
        serde_json::from_str::<Envelope>(json).map(|envelope| envelope.media_container)
    }

    /// The page of items, in the words the rest of the program uses.
    pub fn page(self) -> media::PageItems {
        media::PageItems {
            items: self.items,
            size: self.size,
            total_size: self.total_size,
            offset: self.offset,
            title: self.title2,
            parent_title: self.title1,
        }
    }

    /// Total item count for pagination, falling back to `size` when the server omits
    /// `totalSize` (it only appears on paginated endpoints).
    pub fn total(&self) -> i64 {
        self.total_size.or(self.size).unwrap_or(0)
    }

    /// The orderings from `/library/sections/{id}/sorts`.
    ///
    /// Plex describes an ordering as a pair of keys, one for each direction, plus which of
    /// the two it is normally wanted in. The descending one of the pair is always the
    /// other with `:desc` on the end, so the pair collapses to a single key and a
    /// direction here and `refined` spells the suffix back on.
    pub fn sorts(self) -> Vec<media::Sort> {
        self.directories
            .into_iter()
            .filter_map(|dir| {
                Some(media::Sort {
                    key: dir.key?,
                    label: dir.title?,
                    descending_by_default: dir.default_direction.as_deref() == Some("desc"),
                })
            })
            .collect()
    }

    /// What a section can be narrowed by, from `/library/sections/{id}/filters`.
    ///
    /// A `boolean` facet has no list of values behind it: there is only the one choice, so
    /// picking the facet is picking it. Everything else lists its values at its own key.
    pub fn facets(self) -> Vec<media::Facet> {
        self.directories
            .into_iter()
            .filter_map(|dir| {
                let values = match dir.filter_type.as_deref() {
                    Some("boolean") => None,
                    _ => Some(media::Listing::new(dir.key?)),
                };
                Some(media::Facet {
                    param: dir.filter?,
                    label: dir.title?,
                    values,
                })
            })
            .collect()
    }

    /// The letters from `/library/sections/{id}/firstCharacter`. The server's key is
    /// already escaped for a path segment, so it is carried as given rather than rebuilt
    /// from the label.
    pub fn letters(self) -> Vec<media::Letter> {
        self.directories
            .into_iter()
            .filter_map(|dir| {
                Some(media::Letter {
                    key: dir.key?,
                    label: dir.title?,
                })
            })
            .collect()
    }

    /// The libraries, from `/library/sections`.
    ///
    /// A library with no key is dropped rather than shown: there would be nothing to open
    /// when the row was picked, and a row that does nothing is worse than no row.
    pub fn sections(self) -> Vec<media::Section> {
        self.directories
            .into_iter()
            .filter_map(|dir| {
                Some(media::Section {
                    id: dir.key?,
                    title: dir.title.unwrap_or_else(|| "Untitled".into()),
                    kind: dir.kind.unwrap_or_default(),
                })
            })
            .collect()
    }

    /// The shelves, from wherever shelves were asked for - home, a library, or a search.
    pub fn shelves(self) -> Vec<media::Shelf> {
        self.hubs.into_iter().map(media::Shelf::from).collect()
    }

    /// One facet's values, from wherever the facet said they were listed.
    pub fn choices(self) -> Vec<media::Choice> {
        self.directories
            .into_iter()
            .filter_map(|dir| {
                Some(media::Choice {
                    value: dir.key?,
                    label: dir.title?,
                })
            })
            .collect()
    }
}

/// Items arrive as Plex writes them and leave as the program says them, so no caller
/// ever holds a `Metadata`.
fn items<'de, D>(deserializer: D) -> Result<Vec<media::Item>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Vec::<Metadata>::deserialize(deserializer)?
        .into_iter()
        .map(media::Item::from)
        .collect())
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
    #[serde(default, rename = "Metadata", deserialize_with = "items")]
    pub items: Vec<media::Item>,
    #[serde(default, rename = "Directory")]
    pub directories: Vec<Directory>,
}

impl From<Hub> for media::Shelf {
    /// A shelf carries three names, because the obvious one is not writable.
    /// `hubIdentifier` carries the library's number for per-library shelves -
    /// `movie.recentlyadded.1` - which is no good in a config file, since it changes when
    /// libraries are added or removed. `context` says the same thing without the number,
    /// and again without its `hub.` prefix, so `movie.recentlyadded` names that shelf on
    /// any server.
    ///
    /// The `Directory` entries a search hub can carry - the people and the genres it
    /// matched - are dropped here. They are not items, there is nothing behind one to
    /// open, and the browser never drew them; only `shelfmpv search` printed their names.
    fn from(hub: Hub) -> Self {
        let mut names = Vec::new();
        names.extend(hub.hub_identifier);
        if let Some(context) = hub.context {
            names.extend(context.strip_prefix("hub.").map(str::to_owned));
            names.push(context);
        }

        Self {
            title: hub.title,
            key: hub.key.map(media::Listing::new),
            more: hub.more.unwrap_or(false),
            items: hub.items,
            names,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Metadata {
    #[serde(default, deserialize_with = "de::opt_string")]
    rating_key: Option<String>,
    /// A queue can hold the same item twice, so position is identified by this rather
    /// than by `rating_key`. Only present on items that came from a play queue.
    #[serde(default, rename = "playQueueItemID", deserialize_with = "de::opt_i64")]
    play_queue_item_id: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_string")]
    key: Option<String>,
    #[serde(default, rename = "type", deserialize_with = "de::opt_string")]
    kind: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    title: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    summary: Option<String>,

    #[serde(default, deserialize_with = "de::opt_string")]
    parent_rating_key: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    parent_title: Option<String>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    parent_index: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_string")]
    grandparent_rating_key: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    grandparent_title: Option<String>,

    #[serde(default, deserialize_with = "de::opt_i64")]
    index: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    year: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    duration: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    view_offset: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    view_count: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    leaf_count: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    viewed_leaf_count: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    child_count: Option<i64>,
    /// Who put it out: a record label on an album, a network on a show.
    #[serde(default, deserialize_with = "de::opt_string")]
    studio: Option<String>,
    /// `audio` or `video`, on a playlist. What it holds, which decides what kind of queue
    /// playing out of it builds.
    #[serde(default, deserialize_with = "de::opt_string")]
    playlist_type: Option<String>,
    /// Set on a playlist the server maintains from a query rather than one built by hand.
    #[serde(default, deserialize_with = "de::opt_bool")]
    smart: Option<bool>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    last_viewed_at: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    added_at: Option<i64>,

    #[serde(default, deserialize_with = "de::opt_string")]
    thumb: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    art: Option<String>,
    /// A playlist's artwork, which is a mosaic the server builds out of what is on it. It
    /// has no `thumb` or `art` of its own, so this is the only picture there is.
    #[serde(default, deserialize_with = "de::opt_string")]
    composite: Option<String>,

    #[serde(default, rename = "Media")]
    media: Vec<Media>,
    /// Only present when the request asked for `includeMarkers`.
    #[serde(default, rename = "Marker")]
    marker: Vec<Marker>,

    /// Who is watching. Only sent by `/status/sessions`.
    #[serde(default, rename = "User")]
    user: Option<User>,
    /// What they are watching it on. Only sent by `/status/sessions`, and the thing that
    /// makes an item a session rather than a library row.
    #[serde(default, rename = "Player")]
    player: Option<Player>,
}

impl From<Metadata> for media::Item {
    fn from(wire: Metadata) -> Self {
        Self {
            id: wire.rating_key,
            queue_id: wire.play_queue_item_id.map(|id| id.to_string()),
            path: wire.key,
            kind: wire.kind,
            title: wire.title,
            summary: wire.summary,
            parent_id: wire.parent_rating_key,
            parent_title: wire.parent_title,
            parent_index: wire.parent_index,
            grandparent_id: wire.grandparent_rating_key,
            grandparent_title: wire.grandparent_title,
            index: wire.index,
            year: wire.year,
            duration_ms: wire.duration,
            offset_ms: wire.view_offset,
            play_count: wire.view_count,
            leaves: wire.leaf_count,
            played_leaves: wire.viewed_leaf_count,
            children: wire.child_count,
            studio: wire.studio,
            playlist_kind: wire.playlist_type,
            smart: wire.smart,
            last_played_at: wire.last_viewed_at,
            added_at: wire.added_at,
            // Plex addresses artwork by path, so the path is the whole handle.
            poster: wire.thumb.map(media::Art::new),
            backdrop: wire.art.map(media::Art::new),
            mosaic: wire.composite.map(media::Art::new),
            media: wire.media.into_iter().map(media::Media::from).collect(),
            // Plex lists files with every item, so none listed is none there.
            files_unknown: false,
            markers: wire.marker.into_iter().map(media::Marker::from).collect(),
            user: wire.user.map(media::User::from),
            player: wire.player.map(media::Player::from),
        }
    }
}

/// Whose session it is.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct User {
    #[serde(default, deserialize_with = "de::opt_string")]
    title: Option<String>,
}

impl From<User> for media::User {
    fn from(wire: User) -> Self {
        Self { name: wire.title }
    }
}

/// The client a session is running on, as the server sees it.
///
/// The sibling `Session` element is deliberately not modelled: the only fields on it are
/// bandwidth and a wan/lan label, and its `id` is a token. Nothing here is worth reading a
/// credential next to.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Player {
    /// The name of the machine, as its owner set it - `keiko`, `Pixel 7`.
    #[serde(default, deserialize_with = "de::opt_string")]
    title: Option<String>,
    /// The application - `shelfmpv`, `Plex for Android`.
    #[serde(default, deserialize_with = "de::opt_string")]
    product: Option<String>,
    /// `playing`, `paused` or `buffering`.
    #[serde(default, deserialize_with = "de::opt_string")]
    state: Option<String>,
}

impl From<Player> for media::Player {
    fn from(wire: Player) -> Self {
        Self {
            title: wire.title,
            product: wire.product,
            state: wire.state,
        }
    }
}

/// A stretch of an episode the server has recognised as skippable.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Marker {
    #[serde(default, rename = "type", deserialize_with = "de::opt_string")]
    kind: Option<String>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    start_time_offset: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    end_time_offset: Option<i64>,
}

impl From<Marker> for media::Marker {
    fn from(wire: Marker) -> Self {
        Self {
            kind: wire.kind,
            start_ms: wire.start_time_offset,
            end_ms: wire.end_time_offset,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Media {
    #[serde(default, deserialize_with = "de::opt_string")]
    id: Option<String>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    duration: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    bitrate: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    width: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    height: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_string")]
    video_codec: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    audio_codec: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    container: Option<String>,
    #[serde(default, deserialize_with = "de::opt_f64")]
    aspect_ratio: Option<f64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    audio_channels: Option<i64>,
    /// What the audio really is, past the codec: `dolby truehd + dolby atmos`, `ma + dts:x`,
    /// `ma`, `lc`. Present at this level, so the object formats can be named without
    /// asking for the streams.
    #[serde(default, deserialize_with = "de::opt_string")]
    audio_profile: Option<String>,
    /// Already a label rather than a number: `24p`, `60p`, `PAL`.
    #[serde(default, deserialize_with = "de::opt_string")]
    video_frame_rate: Option<String>,
    #[serde(default, rename = "Part")]
    part: Vec<Part>,
}

impl From<Media> for media::Media {
    fn from(wire: Media) -> Self {
        Self {
            id: wire.id,
            duration_ms: wire.duration,
            bitrate: wire.bitrate,
            width: wire.width,
            height: wire.height,
            video_codec: wire.video_codec,
            audio_codec: wire.audio_codec,
            container: wire.container,
            aspect_ratio: wire.aspect_ratio,
            audio_channels: wire.audio_channels,
            audio_profile: wire.audio_profile,
            frame_rate: wire.video_frame_rate,
            parts: wire.part.into_iter().map(media::Part::from).collect(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Part {
    #[serde(default, deserialize_with = "de::opt_string")]
    id: Option<String>,
    /// Server-relative path to the raw file, e.g. `/library/parts/123/456/file.mkv`.
    #[serde(default, deserialize_with = "de::opt_string")]
    key: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    file: Option<String>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    size: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    duration: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_string")]
    container: Option<String>,
    #[serde(default, rename = "Stream")]
    stream: Vec<Stream>,
}

impl From<Part> for media::Part {
    fn from(wire: Part) -> Self {
        Self {
            id: wire.id,
            path: wire.key,
            file: wire.file,
            size: wire.size,
            duration_ms: wire.duration,
            container: wire.container,
            streams: wire.stream.into_iter().map(media::Stream::from).collect(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stream {
    #[serde(default, deserialize_with = "de::opt_string")]
    id: Option<String>,
    /// 1 = video, 2 = audio, 3 = subtitle.
    #[serde(default, deserialize_with = "de::opt_i64")]
    stream_type: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_string")]
    codec: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    language: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    language_tag: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    display_title: Option<String>,
    #[serde(default, deserialize_with = "de::opt_bool")]
    selected: Option<bool>,
    /// Present only on external subtitle streams.
    #[serde(default, deserialize_with = "de::opt_string")]
    key: Option<String>,

    /// Dolby Vision and HDR10+ are announced by flags whose names `camelCase` would never
    /// produce, so they are named outright. Getting one wrong is not an error - the field
    /// simply never arrives and everything quietly looks like plain HDR.
    #[serde(default, rename = "DOVIPresent", deserialize_with = "de::opt_bool")]
    dovi_present: Option<bool>,
    #[serde(
        default,
        rename = "HDR10PlusPresent",
        deserialize_with = "de::opt_bool"
    )]
    hdr10_plus_present: Option<bool>,
    /// The transfer characteristic, which is what says HDR at all: `smpte2084` is PQ and
    /// `arib-std-b67` is HLG. Anything else, `bt709` included, is ordinary range.
    #[serde(default, deserialize_with = "de::opt_string")]
    color_trc: Option<String>,
    /// Bits per sample. On a video stream this is the colour depth, on an audio stream the
    /// sample depth - the same word for two different things, which is why it is read off
    /// whichever stream is being described rather than off the file.
    #[serde(default, deserialize_with = "de::opt_i64")]
    bit_depth: Option<i64>,
    /// Audio only, in Hz.
    #[serde(default, deserialize_with = "de::opt_i64")]
    sampling_rate: Option<i64>,
    /// What the stream itself calls its layout: `stereo`, `5.1(side)`, `7.1`. More exact
    /// than counting the channels, but absent from every listing.
    #[serde(default, deserialize_with = "de::opt_string")]
    audio_channel_layout: Option<String>,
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
    ///
    /// This is Plex's alone: every other server hands back a name and has nothing to work
    /// out, which is why the answer rather than the flags is what travels onwards.
    fn dynamic_range(&self) -> Option<String> {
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

impl From<Stream> for media::Stream {
    fn from(wire: Stream) -> Self {
        Self {
            range: wire.dynamic_range(),
            kind: match wire.stream_type {
                Some(1) => Some(media::Track::Video),
                Some(2) => Some(media::Track::Audio),
                Some(3) => Some(media::Track::Subtitle),
                _ => None,
            },
            id: wire.id,
            codec: wire.codec,
            language: wire.language,
            language_tag: wire.language_tag,
            title: wire.display_title,
            selected: wire.selected,
            external: wire.key,
            bit_depth: wire.bit_depth,
            sample_rate: wire.sampling_rate,
            layout: wire.audio_channel_layout,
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
        let container = Container::parse(
            r#"{"MediaContainer":{"size":1,"Metadata":[
                {"type":"track","title":"Change","ratingKey":"9499","duration":295454,
                 "viewOffset":179434,"sessionKey":"4",
                 "User":{"id":"1","title":"kotro"},
                 "Player":{"address":"192.168.68.81","device":"linux","product":"shelfmpv",
                           "platform":"linux","state":"playing","title":"keiko"},
                 "Session":{"id":"token=secret","bandwidth":3086,"location":"wan"}}
            ]}}"#,
        )
        .expect("a session list");

        let session = container.items.first().expect("one session");
        assert!(session.is_session());
        assert_eq!(
            session.user.as_ref().and_then(|u| u.name.as_deref()),
            Some("kotro")
        );
        let player = session.player.as_ref().expect("a player");
        assert_eq!(player.title.as_deref(), Some("keiko"));
        assert_eq!(player.product.as_deref(), Some("shelfmpv"));
        assert_eq!(player.state.as_deref(), Some("playing"));
    }

    /// The flags Plex announces dynamic range with are not names `camelCase` produces, so
    /// a wrong guess is silent: the field never arrives and Dolby Vision quietly reads as
    /// plain HDR. Parsed from the server's own wording rather than built by hand.
    #[test]
    fn dolby_vision_is_named_alongside_the_base_layer_it_rides_on() {
        let range = |json: &str| {
            serde_json::from_str::<Stream>(json)
                .expect("a stream parses")
                .dynamic_range()
        };

        // Taken verbatim from a 4K disc rip; the server renders this "4K DoVi/HDR10+".
        assert_eq!(
            range(
                r#"{"streamType":1,"codec":"hevc","DOVIPresent":true,
                    "HDR10PlusPresent":true,"colorTrc":"smpte2084"}"#
            )
            .as_deref(),
            Some("DoVi/HDR10+"),
            "both are named, because one is carried over the other"
        );

        assert_eq!(
            range(r#"{"streamType":1,"DOVIPresent":true,"colorTrc":"smpte2084"}"#).as_deref(),
            Some("DoVi/HDR10")
        );
        assert_eq!(
            range(r#"{"streamType":1,"colorTrc":"smpte2084"}"#).as_deref(),
            Some("HDR10")
        );
        assert_eq!(
            range(r#"{"streamType":1,"colorTrc":"arib-std-b67"}"#).as_deref(),
            Some("HLG")
        );
        assert_eq!(
            range(r#"{"streamType":1,"DOVIPresent":true}"#).as_deref(),
            Some("DoVi"),
            "profile 5 has no HDR10 base layer to fall back on"
        );
        assert_eq!(
            range(r#"{"streamType":1,"codec":"h264","colorTrc":"bt709"}"#),
            None,
            "ordinary range is said by saying nothing"
        );
        assert_eq!(
            range(r#"{"streamType":1,"codec":"h264"}"#),
            None,
            "a server that mentions no colour at all is not HDR"
        );
    }

    /// What is described has to be what would play, so the stream is taken from the part
    /// that would actually be opened rather than from whichever version came first.
    #[test]
    fn the_video_stream_described_is_the_one_that_would_play() {
        let container = Container::parse(
            r#"{"MediaContainer":{"Metadata":[
                {"title":"Kassa","Media":[{"videoCodec":"hevc","Part":[{"Stream":[
                    {"streamType":2,"codec":"truehd","DOVIPresent":true},
                    {"streamType":1,"codec":"hevc","colorTrc":"smpte2084"}
                ]}]}]}
            ]}}"#,
        )
        .expect("an item parses");
        let item = &container.items[0];

        let video = item.video_stream().expect("there is a video stream");
        assert_eq!(video.codec.as_deref(), Some("hevc"));
        assert_eq!(
            video.range.as_deref(),
            Some("HDR10"),
            "and not the audio stream, which is listed first and carries a stray flag"
        );

        let music = Container::parse(
            r#"{"MediaContainer":{"Metadata":[
                {"title":"a track","Media":[{"Part":[{"Stream":[
                    {"streamType":2,"codec":"flac"}
                ]}]}]}
            ]}}"#,
        )
        .expect("an item parses");
        assert!(
            music.items[0].video_stream().is_none(),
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
        let shelf = media::Shelf::from(hub);

        assert!(
            shelf.is_called("movie.recentlyadded.1"),
            "its own identifier"
        );
        assert!(shelf.is_called("hub.movie.recentlyadded"), "its context");
        assert!(
            shelf.is_called("movie.recentlyadded"),
            "the context without its prefix, the only one of the three names with no library \
             number in it"
        );
        assert!(
            shelf.is_called(" MOVIE.RecentlyAdded "),
            "trimmed and case folded"
        );
        assert!(!shelf.is_called("music.recent.added"), "a different shelf");
        assert!(!shelf.is_called(""), "an empty name names nothing");
    }

    #[test]
    fn total_prefers_total_size_and_falls_back_to_size() {
        let paginated = Container {
            size: Some(50),
            total_size: Some(168),
            ..Default::default()
        };
        assert_eq!(paginated.total(), 168);
        assert_eq!(paginated.page().total(), 168);

        let unpaginated = Container {
            size: Some(3),
            ..Default::default()
        };
        assert_eq!(unpaginated.total(), 3);
        assert_eq!(Container::default().total(), 0);
    }

    /// Every rename in this module is one that `camelCase` would not have produced, and
    /// every one of them fails silently. This is the one test that opens a whole answer
    /// and checks what came out the far side of the conversion.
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

        let listing = Container::parse(json)
            .expect("envelope should parse")
            .page();

        assert_eq!(listing.total(), 168);
        let item = &listing.items[0];
        assert_eq!(item.id.as_deref(), Some("20841"));
        assert_eq!(
            item.display_title(),
            "THE GHOST IN THE SHELL - S01E03 - Junk Jungle"
        );
        assert_eq!(item.progress(), Some(0.8));
        assert_eq!(
            item.best_part().unwrap().path.as_deref(),
            Some("/library/parts/1/2/file.mkv")
        );
        let stream = &item.best_part().unwrap().streams[0];
        assert_eq!(stream.kind, Some(media::Track::Subtitle));
        assert_eq!(stream.selected, Some(true));
        assert_eq!(stream.language.as_deref(), Some("日本語"));
    }

    #[test]
    fn unknown_fields_and_absent_collections_are_ignored() {
        let container =
            Container::parse(r#"{"MediaContainer":{"someFutureField":{"nested":true}}}"#)
                .expect("unknown fields should not break parsing");
        assert!(container.items.is_empty());
        assert!(container.directories.is_empty());
        assert!(container.hubs.is_empty());
    }
}
