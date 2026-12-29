pub mod events;
pub mod progress;

use crate::quality::Quality;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Art(String);

impl Art {
    pub fn new(inner: impl Into<String>) -> Self {
        Self(inner.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Listing(String);

impl Listing {
    pub fn new(inner: impl Into<String>) -> Self {
        Self(inner.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    id: String,
    kind: String,
}

impl Session {
    pub fn new(id: impl Into<String>, kind: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind: kind.into(),
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn kind(&self) -> &str {
        &self.kind
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Direct,
    Remux,
    DirectStream,
    Transcode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Video,
    Music,
}

impl Kind {
    pub fn of(item: &Item) -> Self {
        match item.kind.as_deref() {
            Some("track" | "album" | "artist") => Self::Music,
            _ => Self::Video,
        }
    }

    pub fn as_plex(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Music => "music",
        }
    }
}

pub struct Wanted<'a> {
    pub kind: Kind,
    pub id: &'a str,
    pub media_index: usize,
    pub part_index: usize,
    pub source: Option<&'a str>,
    /// The server may not play another version instead.
    pub chosen: bool,
    pub quality: Quality,
    pub file: Option<&'a str>,
    pub start_ms: i64,
    pub tracks_known: bool,
    pub audio: Option<String>,
    pub subtitle: Option<String>,
    pub sidecar: Option<&'a str>,
}

#[derive(Debug, Clone)]
pub enum Sidecar {
    Url(String),
    Local(std::sync::Arc<tempfile::TempPath>),
}

impl Sidecar {
    pub fn location(&self) -> Option<&str> {
        match self {
            Self::Url(url) => Some(url),
            Self::Local(path) => path.to_str(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Playable {
    pub url: String,
    pub headers: Vec<String>,
    pub session: Option<Session>,
    pub method: Method,
    pub source: Option<String>,
    pub sidecar: Option<Sidecar>,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sort {
    pub key: String,
    pub label: String,
    pub descending_by_default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facet {
    pub param: String,
    pub label: String,
    pub values: Option<Listing>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Letter {
    pub key: String,
    pub label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Queue {
    Audio,
    Video,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Follow {
    Siblings { id: String, queue: Queue },
    Playlist { id: String, queue: Queue },
    Given { ids: Vec<String>, at: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Built {
    pub id: i64,
    pub version: i64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Queued {
    pub items: Vec<Item>,
    pub named: Option<Built>,
    pub chosen: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub part_id: String,
    pub audio_stream_id: Option<String>,
    pub subtitle_stream_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    Off,
    Stream(String),
}

#[derive(Debug, Clone, Copy)]
pub struct Page {
    pub start: i64,
    pub size: i64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PageItems {
    pub items: Vec<Item>,
    pub size: Option<i64>,
    pub total_size: Option<i64>,
    pub offset: Option<i64>,
    pub title: Option<String>,
    pub parent_title: Option<String>,
}

impl PageItems {
    pub fn total(&self) -> i64 {
        self.total_size.or(self.size).unwrap_or(0)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Section {
    pub id: String,
    pub title: String,
    pub kind: String,
    /// Its titles are the owner's own, not ones that other servers could have.
    pub home_videos: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Shelf {
    pub title: Option<String>,
    pub key: Option<Listing>,
    pub more: bool,
    pub items: Vec<Item>,
    /// The first is no other shelf's on the same server.
    pub names: Vec<String>,
}

impl Shelf {
    pub fn is_called(&self, name: &str) -> bool {
        let name = name.trim();
        !name.is_empty()
            && self
                .names
                .iter()
                .any(|known| known.eq_ignore_ascii_case(name))
    }
}

/// Which of the servers in use, as a place in `App`'s list of them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ServerId(pub(crate) usize);

/// Tells items apart: Plex numbers them from one, so servers share ids.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Key {
    pub server: ServerId,
    pub id: String,
}

#[cfg(test)]
impl Key {
    pub(crate) fn on_first(id: &str) -> Self {
        Self {
            server: ServerId::default(),
            id: id.into(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Item {
    /// Set by `App` when the item arrives, not by the backend it came from.
    pub server: ServerId,
    pub id: Option<String>,
    /// The same on every server that has this title.
    pub guid: Option<String>,
    /// Where else a folded row's title is, set by `fold`.
    pub copies: Vec<Key>,
    /// The id of its library, where the listing says.
    pub library: Option<String>,
    pub queue_id: Option<String>,
    pub path: Option<String>,
    pub kind: Option<String>,
    pub title: Option<String>,
    /// What to sort by, where that is not the title.
    pub sort_title: Option<String>,
    pub summary: Option<String>,

    pub parent_id: Option<String>,
    pub parent_title: Option<String>,
    pub parent_index: Option<i64>,
    pub grandparent_id: Option<String>,
    pub grandparent_title: Option<String>,

    pub index: Option<i64>,
    pub year: Option<i64>,
    pub duration_ms: Option<i64>,
    pub offset_ms: Option<i64>,
    pub play_count: Option<i64>,
    pub leaves: Option<i64>,
    pub played_leaves: Option<i64>,
    pub children: Option<i64>,
    pub studio: Option<String>,
    pub playlist_kind: Option<String>,
    pub smart: Option<bool>,
    pub last_played_at: Option<i64>,
    pub added_at: Option<i64>,
    /// How well a search matched it.
    pub score: Option<f64>,

    pub genres: Vec<String>,
    pub directors: Vec<String>,
    pub writers: Vec<String>,
    pub cast: Vec<Credit>,
    pub content_rating: Option<String>,
    pub tagline: Option<String>,
    /// `YYYY-MM-DD`.
    pub released: Option<String>,
    /// Ready to show, e.g. `IMDb 8.0`, `RT 95%`.
    pub ratings: Vec<String>,

    pub poster: Option<Art>,
    pub backdrop: Option<Art>,
    pub mosaic: Option<Art>,

    pub media: Vec<Media>,
    /// The place in `media` of the version to play, if one was chosen.
    pub version: Option<usize>,
    pub files_unknown: bool,
    pub markers: Vec<Marker>,

    pub user: Option<User>,
    pub player: Option<Player>,
}

/// Each title once, as the first copy of it. Not by name: a wrong match hides a film, a
/// missed one only shows it twice.
pub fn fold(items: impl IntoIterator<Item = Item>) -> Vec<Item> {
    let mut folded: Vec<Item> = Vec::new();
    for item in items {
        match folded.iter_mut().find(|first| first.is_copy_of(&item)) {
            Some(first) => first.copies.extend(item.key()),
            None => folded.push(item),
        }
    }
    folded
}

impl Item {
    pub fn key(&self) -> Option<Key> {
        let id = self.id.clone()?;
        Some(Key {
            server: self.server,
            id,
        })
    }

    /// Every copy a row stands for, its own first.
    pub fn keys(&self) -> impl Iterator<Item = Key> + '_ {
        self.key().into_iter().chain(self.copies.iter().cloned())
    }

    pub fn is(&self, key: &Key) -> bool {
        self.server == key.server && self.id.as_ref() == Some(&key.id)
    }

    pub fn stands_for(&self, key: &Key) -> bool {
        self.is(key) || self.copies.contains(key)
    }

    fn is_copy_of(&self, other: &Item) -> bool {
        // A server makes these up itself, so they say nothing about another's titles.
        let shared = |guid: &str| {
            !(guid.is_empty() || guid.starts_with("local://") || guid.contains("agents.none://"))
        };
        self.guid.as_deref().is_some_and(shared) && self.guid == other.guid
    }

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
            Some("season") => match self.parent_title.as_deref() {
                Some(show) => format!("{show} - {title}"),
                None => title.to_string(),
            },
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
        let duration = self.duration_ms.filter(|d| *d > 0)? as f64;
        let offset = self.offset_ms? as f64;
        Some((offset / duration).clamp(0.0, 1.0))
    }

    pub fn is_watched(&self) -> bool {
        match self.kind.as_deref() {
            Some("show" | "season" | "artist" | "album") => {
                matches!((self.played_leaves, self.leaves),
                    (Some(seen), Some(total)) if total > 0 && seen >= total)
            }
            _ => self.play_count.unwrap_or(0) > 0,
        }
    }

    pub fn best_media(&self) -> Option<&Media> {
        self.media.get(self.best_media_index()?)
    }

    /// The version that was chosen, or else the tallest.
    pub fn best_media_index(&self) -> Option<usize> {
        let tallest = || {
            (self.media.iter().enumerate())
                .max_by_key(|(_, m)| m.height.unwrap_or(0))
                .map(|(index, _)| index)
        };
        self.version.or_else(tallest)
    }

    pub fn version_with(&self, part: &str) -> Option<usize> {
        let has = |media: &Media| media.parts.iter().any(|p| p.id.as_deref() == Some(part));
        self.media.iter().position(has)
    }

    pub fn best_part(&self) -> Option<&Part> {
        self.best_media()?.parts.first()
    }

    pub fn is_session(&self) -> bool {
        self.player.is_some()
    }

    pub fn artwork(&self) -> Option<&Art> {
        self.poster
            .as_ref()
            .or(self.backdrop.as_ref())
            .or(self.mosaic.as_ref())
    }

    pub fn video_stream(&self) -> Option<&Stream> {
        self.best_part()?
            .streams
            .iter()
            .find(|stream| stream.kind == Some(Track::Video))
    }

    pub fn audio_stream(&self) -> Option<&Stream> {
        let streams = &self.best_part()?.streams;
        let audio = || streams.iter().filter(|s| s.kind == Some(Track::Audio));
        audio()
            .find(|stream| stream.selected == Some(true))
            .or_else(|| audio().next())
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Credit {
    pub name: String,
    pub role: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct User {
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Player {
    pub title: Option<String>,
    pub product: Option<String>,
    pub state: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Marker {
    pub kind: Option<String>,
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Media {
    pub id: Option<String>,
    pub duration_ms: Option<i64>,
    pub bitrate: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub container: Option<String>,
    pub aspect_ratio: Option<f64>,
    pub audio_channels: Option<i64>,
    pub audio_profile: Option<String>,
    pub frame_rate: Option<String>,
    pub parts: Vec<Part>,
}

impl Media {
    pub fn object_audio(&self) -> Option<&'static str> {
        let profile = self.audio_profile.as_deref()?.to_ascii_lowercase();
        match () {
            () if profile.contains("atmos") => Some("Atmos"),
            () if profile.contains("dts:x") => Some("DTS:X"),
            () => None,
        }
    }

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

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Part {
    pub id: Option<String>,
    pub path: Option<String>,
    pub file: Option<String>,
    pub size: Option<i64>,
    pub duration_ms: Option<i64>,
    pub container: Option<String>,
    pub streams: Vec<Stream>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Track {
    Video,
    Audio,
    Subtitle,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stream {
    pub id: Option<String>,
    pub kind: Option<Track>,
    pub codec: Option<String>,
    pub language: Option<String>,
    pub language_tag: Option<String>,
    pub title: Option<String>,
    pub selected: Option<bool>,
    pub external: Option<String>,

    pub range: Option<String>,
    pub bit_depth: Option<i64>,
    pub sample_rate: Option<i64>,
    pub layout: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_fold_only_on_a_guid_that_servers_share() {
        let copy = |server, guid: Option<&str>| Item {
            server: ServerId(server),
            id: Some("1".into()),
            guid: guid.map(String::from),
            title: Some("Solaris".into()),
            ..Item::default()
        };
        for (guid, rows) in [
            (Some("plex://movie/5d776825"), 1),
            (Some("com.plexapp.agents.imdb://tt0069293?lang=en"), 1),
            (Some("local://1"), 2),
            (Some("com.plexapp.agents.none://1?lang=xn"), 2),
            (Some(""), 2),
            (None, 2),
        ] {
            let folded = fold([copy(1, guid), copy(0, guid)]);
            assert_eq!(folded.len(), rows, "{guid:?}");
            assert_eq!(folded[0].server, ServerId(1), "the first one leads");
            let copies = folded.iter().map(|item| item.keys().count());
            assert_eq!(copies.sum::<usize>(), 2, "none is lost");
        }
        let other = copy(1, Some("plex://movie/5d776826"));
        assert_eq!(
            fold([copy(0, Some("plex://movie/5d776825")), other]).len(),
            2
        );
    }

    #[test]
    fn a_library_row_is_not_a_session() {
        assert!(!Item::default().is_session());
    }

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

    fn episode() -> Item {
        Item {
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
        let orphan = Item {
            kind: Some("episode".into()),
            title: Some("Kassa".into()),
            ..Default::default()
        };
        assert_eq!(orphan.display_title(), "Unknown - S00E00 - Kassa");
    }

    #[test]
    fn movies_render_with_year_when_known() {
        let mut movie = Item {
            kind: Some("movie".into()),
            title: Some("Fitzcarraldo".into()),
            year: Some(1982),
            ..Default::default()
        };
        assert_eq!(movie.display_title(), "Fitzcarraldo (1982)");

        movie.year = None;
        assert_eq!(movie.display_title(), "Fitzcarraldo");
    }

    #[test]
    fn a_season_is_named_after_the_show_it_belongs_to() {
        let season = Item {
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
        let orphan = Item {
            kind: Some("season".into()),
            title: Some("Specials".into()),
            ..Default::default()
        };
        assert_eq!(orphan.display_title(), "Specials");
    }

    #[test]
    fn an_artist_is_shown_under_its_own_name() {
        let artist = Item {
            kind: Some("artist".into()),
            title: Some("Phoebe Bridgers".into()),
            ..Default::default()
        };
        assert_eq!(artist.display_title(), "Phoebe Bridgers");
    }

    #[test]
    fn other_kinds_and_missing_titles_degrade_gracefully() {
        let show = Item {
            kind: Some("show".into()),
            title: Some("The Bear".into()),
            year: Some(2022),
            ..Default::default()
        };
        assert_eq!(show.display_title(), "The Bear");
        assert_eq!(Item::default().display_title(), "Untitled");
    }

    #[test]
    fn music_leads_with_the_artist() {
        let album = Item {
            kind: Some("album".into()),
            title: Some("Spiderland".into()),
            parent_title: Some("Slint".into()),
            ..Default::default()
        };
        assert_eq!(album.display_title(), "Slint - Spiderland");

        let track = Item {
            kind: Some("track".into()),
            title: Some("Good Morning, Captain".into()),
            parent_title: Some("Spiderland".into()),
            grandparent_title: Some("Slint".into()),
            ..Default::default()
        };
        assert_eq!(track.display_title(), "Slint - Good Morning, Captain");

        let orphan = Item {
            kind: Some("album".into()),
            title: Some("Untitled Bootleg".into()),
            ..Default::default()
        };
        assert_eq!(orphan.display_title(), "Untitled Bootleg");
    }

    #[test]
    fn progress_is_a_fraction_of_duration() {
        let item = Item {
            duration_ms: Some(1000),
            offset_ms: Some(250),
            ..Default::default()
        };
        assert_eq!(item.progress(), Some(0.25));
    }

    #[test]
    fn progress_needs_both_halves_and_never_escapes_zero_to_one() {
        let no_offset = Item {
            duration_ms: Some(1000),
            ..Default::default()
        };
        assert_eq!(no_offset.progress(), None);

        let zero_duration = Item {
            duration_ms: Some(0),
            offset_ms: Some(250),
            ..Default::default()
        };
        assert_eq!(zero_duration.progress(), None);

        let overshoot = Item {
            duration_ms: Some(1000),
            offset_ms: Some(5000),
            ..Default::default()
        };
        assert_eq!(overshoot.progress(), Some(1.0));
    }

    #[test]
    fn leaves_decide_watched_state_for_containers() {
        let mut show = Item {
            kind: Some("show".into()),
            leaves: Some(24),
            played_leaves: Some(24),
            ..Default::default()
        };
        assert!(show.is_watched());

        show.played_leaves = Some(23);
        assert!(!show.is_watched());

        show.play_count = Some(5);
        assert!(!show.is_watched());
    }

    #[test]
    fn a_playlist_is_pictured_by_its_mosaic() {
        let mut playlist = Item {
            kind: Some("playlist".into()),
            mosaic: Some(Art::new("/playlists/10681/composite/1790118065")),
            ..Item::default()
        };
        let shown = |item: &Item| item.artwork().map(Art::as_str).map(str::to_owned);
        assert_eq!(
            shown(&playlist).as_deref(),
            Some("/playlists/10681/composite/1790118065")
        );

        playlist.backdrop = Some(Art::new("/art"));
        assert_eq!(shown(&playlist).as_deref(), Some("/art"));
        playlist.poster = Some(Art::new("/thumb"));
        assert_eq!(shown(&playlist).as_deref(), Some("/thumb"));

        assert_eq!(shown(&Item::default()), None);
    }

    #[test]
    fn containers_without_leaf_counts_are_unwatched() {
        let empty = Item {
            kind: Some("season".into()),
            leaves: Some(0),
            played_leaves: Some(0),
            ..Default::default()
        };
        assert!(!empty.is_watched());

        let unknown = Item {
            kind: Some("show".into()),
            ..Default::default()
        };
        assert!(!unknown.is_watched());
    }

    #[test]
    fn play_count_decides_watched_state_for_leaves() {
        let mut ep = episode();
        assert!(!ep.is_watched());
        ep.play_count = Some(1);
        assert!(ep.is_watched());
    }

    #[test]
    fn best_media_prefers_the_tallest_and_takes_its_first_part() {
        let item = Item {
            media: vec![
                Media {
                    height: Some(480),
                    parts: vec![Part {
                        path: Some("/sd".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                Media {
                    height: Some(2160),
                    parts: vec![
                        Part {
                            path: Some("/uhd-1".into()),
                            ..Default::default()
                        },
                        Part {
                            path: Some("/uhd-2".into()),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        assert_eq!(item.best_media().unwrap().height, Some(2160));
        assert_eq!(item.best_part().unwrap().path.as_deref(), Some("/uhd-1"));
    }

    #[test]
    fn best_media_is_absent_when_there_is_nothing_to_play() {
        let item = Item::default();
        assert!(item.best_media().is_none());
        assert!(item.best_part().is_none());

        let no_parts = Item {
            media: vec![Media::default()],
            ..Default::default()
        };
        assert!(no_parts.best_part().is_none());
    }

    #[test]
    fn total_prefers_total_size_and_falls_back_to_size() {
        let paginated = PageItems {
            size: Some(50),
            total_size: Some(168),
            ..Default::default()
        };
        assert_eq!(paginated.total(), 168);

        let unpaginated = PageItems {
            size: Some(3),
            ..Default::default()
        };
        assert_eq!(unpaginated.total(), 3);
        assert_eq!(PageItems::default().total(), 0);
    }
}
