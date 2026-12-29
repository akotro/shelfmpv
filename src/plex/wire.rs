use serde::{Deserialize, Deserializer};

use super::de;
use crate::media;

#[derive(Debug, Clone, Deserialize)]
pub struct Envelope {
    #[serde(rename = "MediaContainer")]
    pub media_container: Container,
}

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
    #[serde(default, deserialize_with = "de::opt_string")]
    pub machine_identifier: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub friendly_name: Option<String>,
    /// Of all its items, where they do not say themselves.
    #[serde(
        default,
        rename = "librarySectionID",
        deserialize_with = "de::opt_string"
    )]
    pub library_section_id: Option<String>,

    // `camelCase` would not produce `playQueueID`; a wrong rename is silently absent.
    #[serde(default, rename = "playQueueID", deserialize_with = "de::opt_i64")]
    pub play_queue_id: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub play_queue_version: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    pub play_queue_total_count: Option<i64>,
    #[serde(
        default,
        rename = "playQueueSelectedItemID",
        deserialize_with = "de::opt_i64"
    )]
    pub play_queue_selected_item_id: Option<i64>,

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
    pub fn parse(json: &str) -> serde_json::Result<Self> {
        serde_json::from_str::<Envelope>(json).map(|envelope| envelope.media_container)
    }

    pub fn page(self) -> media::PageItems {
        let library = self.library_section_id;
        let of_library = |item: media::Item| media::Item {
            library: item.library.or_else(|| library.clone()),
            ..item
        };
        media::PageItems {
            items: self.items.into_iter().map(of_library).collect(),
            size: self.size,
            total_size: self.total_size,
            offset: self.offset,
            title: self.title2,
            parent_title: self.title1,
        }
    }

    pub fn total(&self) -> i64 {
        self.total_size.or(self.size).unwrap_or(0)
    }

    /// Plex hands out each ordering as a key pair, the descending one being the other
    /// with `:desc` on the end.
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

    /// The server's key is already escaped as a path segment; carried as given.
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

    pub fn sections(self) -> Vec<media::Section> {
        self.directories
            .into_iter()
            .filter_map(|dir| {
                Some(media::Section {
                    id: dir.key?,
                    title: dir.title.unwrap_or_else(|| "Untitled".into()),
                    kind: dir.kind.unwrap_or_default(),
                    home_videos: dir.agent.as_deref() == Some("tv.plex.agents.none"),
                })
            })
            .collect()
    }

    pub fn shelves(self) -> Vec<media::Shelf> {
        self.hubs.into_iter().map(media::Shelf::from).collect()
    }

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
    #[serde(default, deserialize_with = "de::opt_string")]
    pub filter: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub filter_type: Option<String>,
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
    #[serde(default, deserialize_with = "de::opt_string")]
    pub context: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub hub_key: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    pub key: Option<String>,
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
    // `hubIdentifier` carries the library's number, which changes when libraries are
    // added or removed; `context` (`movie.recentlyadded`) names the shelf on any server.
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
    #[serde(default, deserialize_with = "de::opt_string")]
    guid: Option<String>,
    #[serde(default, rename = "playQueueItemID", deserialize_with = "de::opt_i64")]
    play_queue_item_id: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_string")]
    key: Option<String>,
    #[serde(default, rename = "type", deserialize_with = "de::opt_string")]
    kind: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    title: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    title_sort: Option<String>,
    #[serde(
        default,
        rename = "librarySectionID",
        deserialize_with = "de::opt_string"
    )]
    library_section_id: Option<String>,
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
    #[serde(default, deserialize_with = "de::opt_string")]
    studio: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    playlist_type: Option<String>,
    #[serde(default, deserialize_with = "de::opt_bool")]
    smart: Option<bool>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    last_viewed_at: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    added_at: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_f64")]
    score: Option<f64>,

    #[serde(default, rename = "Genre")]
    genre: Vec<Tag>,
    #[serde(default, rename = "Director")]
    director: Vec<Tag>,
    #[serde(default, rename = "Writer")]
    writer: Vec<Tag>,
    #[serde(default, rename = "Role")]
    role: Vec<Tag>,
    #[serde(default, deserialize_with = "de::opt_string")]
    content_rating: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    tagline: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    originally_available_at: Option<String>,
    #[serde(default, rename = "Rating")]
    rating: Vec<Rating>,

    #[serde(default, deserialize_with = "de::opt_string")]
    thumb: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    art: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    composite: Option<String>,

    #[serde(default, rename = "Media")]
    media: Vec<Media>,
    #[serde(default, rename = "Marker")]
    marker: Vec<Marker>,

    #[serde(default, rename = "User")]
    user: Option<User>,
    #[serde(default, rename = "Player")]
    player: Option<Player>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct Tag {
    #[serde(default, deserialize_with = "de::opt_string")]
    tag: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    role: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct Rating {
    #[serde(default, deserialize_with = "de::opt_string")]
    image: Option<String>,
    #[serde(default, deserialize_with = "de::opt_f64")]
    value: Option<f64>,
    #[serde(default, rename = "type", deserialize_with = "de::opt_string")]
    kind: Option<String>,
}

impl Rating {
    // Every source is out of ten; the image names the source, not `type`.
    fn shown(&self) -> Option<String> {
        let value = self.value?;
        let source = self.image.as_deref()?.split("://").next()?;
        Some(match (source, self.kind.as_deref()) {
            ("imdb", _) => format!("IMDb {value:.1}"),
            ("themoviedb", _) => format!("TMDB {value:.1}"),
            ("rottentomatoes", Some("audience")) => format!("RT audience {:.0}%", value * 10.0),
            ("rottentomatoes", _) => format!("RT {:.0}%", value * 10.0),
            _ => return None,
        })
    }
}

fn names(tags: Vec<Tag>) -> Vec<String> {
    tags.into_iter().filter_map(|tag| tag.tag).collect()
}

impl From<Metadata> for media::Item {
    fn from(wire: Metadata) -> Self {
        Self {
            server: media::ServerId::default(),
            id: wire.rating_key,
            guid: wire.guid,
            copies: Vec::new(),
            library: wire.library_section_id,
            queue_id: wire.play_queue_item_id.map(|id| id.to_string()),
            path: wire.key,
            kind: wire.kind,
            title: wire.title,
            sort_title: wire.title_sort,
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
            score: wire.score,
            genres: names(wire.genre),
            directors: names(wire.director),
            writers: names(wire.writer),
            cast: wire
                .role
                .into_iter()
                .filter_map(|tag| {
                    Some(media::Credit {
                        name: tag.tag?,
                        role: tag.role,
                    })
                })
                .collect(),
            content_rating: wire.content_rating,
            tagline: wire.tagline,
            released: wire.originally_available_at,
            ratings: wire.rating.iter().filter_map(Rating::shown).collect(),
            poster: wire.thumb.map(media::Art::new),
            backdrop: wire.art.map(media::Art::new),
            mosaic: wire.composite.map(media::Art::new),
            media: wire.media.into_iter().map(media::Media::from).collect(),
            version: None,
            files_unknown: false,
            markers: wire.marker.into_iter().map(media::Marker::from).collect(),
            user: wire.user.map(media::User::from),
            player: wire.player.map(media::Player::from),
        }
    }
}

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

// The sibling `Session` element is deliberately not modelled: its `id` is a token.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Player {
    #[serde(default, deserialize_with = "de::opt_string")]
    title: Option<String>,
    #[serde(default, deserialize_with = "de::opt_string")]
    product: Option<String>,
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
    #[serde(default, deserialize_with = "de::opt_string")]
    audio_profile: Option<String>,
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
    #[serde(default, deserialize_with = "de::opt_string")]
    key: Option<String>,

    // Renamed outright - `camelCase` would never produce these names; a wrong rename
    // is silently absent.
    #[serde(default, rename = "DOVIPresent", deserialize_with = "de::opt_bool")]
    dovi_present: Option<bool>,
    #[serde(
        default,
        rename = "HDR10PlusPresent",
        deserialize_with = "de::opt_bool"
    )]
    hdr10_plus_present: Option<bool>,
    #[serde(default, deserialize_with = "de::opt_string")]
    color_trc: Option<String>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    bit_depth: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_i64")]
    sampling_rate: Option<i64>,
    #[serde(default, deserialize_with = "de::opt_string")]
    audio_channel_layout: Option<String>,
}

const PQ: &str = "smpte2084";
const HLG: &str = "arib-std-b67";

impl Stream {
    // Dolby Vision rides over an HDR10/HDR10+ base rather than replacing it, so both
    // are named.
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

    #[test]
    fn dolby_vision_is_named_alongside_the_base_layer_it_rides_on() {
        let range = |json: &str| {
            serde_json::from_str::<Stream>(json)
                .expect("a stream parses")
                .dynamic_range()
        };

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

    #[test]
    fn a_movie_carries_its_credits_and_every_rating_source() {
        let container = Container::parse(
            r#"{"MediaContainer":{"size":1,"Metadata":[
                {"type":"movie","title":"Aladdin","ratingKey":"65547","contentRating":"G",
                 "tagline":"Imagine if you had three wishes.","originallyAvailableAt":"1992-11-25",
                 "Genre":[{"tag":"Animation"}],
                 "Director":[{"tag":"Ron Clements"}],
                 "Writer":[{"tag":"Ted Elliott"}],
                 "Role":[{"tag":"Scott Weinger","role":"Aladdin (voice)"},{"tag":"Linda Larkin"}],
                 "Rating":[
                    {"image":"imdb://image.rating","value":"8.0","type":"audience"},
                    {"image":"rottentomatoes://image.rating.ripe","value":9.5,"type":"critic"},
                    {"image":"rottentomatoes://image.rating.upright","value":9.2,"type":"audience"},
                    {"image":"themoviedb://image.rating","value":7.7,"type":"audience"},
                    {"image":"someone://image.rating","value":5,"type":"audience"}]}
            ]}}"#,
        )
        .expect("a movie");

        let movie = container.items.first().expect("one movie");
        assert_eq!(movie.genres, ["Animation"]);
        assert_eq!(movie.directors, ["Ron Clements"]);
        assert_eq!(movie.writers, ["Ted Elliott"]);
        assert_eq!(
            movie.cast,
            [
                media::Credit {
                    name: "Scott Weinger".into(),
                    role: Some("Aladdin (voice)".into())
                },
                media::Credit {
                    name: "Linda Larkin".into(),
                    role: None
                },
            ]
        );
        assert_eq!(movie.content_rating.as_deref(), Some("G"));
        assert_eq!(
            movie.tagline.as_deref(),
            Some("Imagine if you had three wishes.")
        );
        assert_eq!(movie.released.as_deref(), Some("1992-11-25"));
        assert_eq!(
            movie.ratings,
            ["IMDb 8.0", "RT 95%", "RT audience 92%", "TMDB 7.7"]
        );
    }
}
