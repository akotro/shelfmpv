//! What the program knows about what it is browsing, said in words that belong to no
//! one server.
//!
//! Nothing here derives `Deserialize`. A backend parses its own wire shapes in its own
//! module and hands these over, which is what keeps one server's spelling - `ratingKey`,
//! `viewOffset`, a stream type that is the number 3 - out of every screen that draws an
//! item. The rule is that a field is named for what it means, and carries the unit it is
//! measured in where that is not obvious.

pub mod events;
pub mod progress;

use crate::quality::Quality;

/// Which picture, in enough detail for the backend that issued it to fetch it again.
///
/// Opaque on purpose. Plex addresses artwork by path and Jellyfin by item, image type and
/// tag, and there is nothing useful to be said about a picture that is true of both - so
/// the only thing anyone outside a backend does with one of these is hand it back.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Art(String);

impl Art {
    /// Made by the backend that will be asked to fetch it, while it parses.
    pub fn new(inner: impl Into<String>) -> Self {
        Self(inner.into())
    }

    /// For the backend that made it, and for tests that want to see what it said.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Where a longer list lives. Only the backend that issued it knows what it says.
///
/// A shelf on the home screen carries one of these, and opening the shelf hands it
/// straight back - which is what lets the server decide what home contains without the
/// client ever learning what a shelf means. Plex puts a query path in it; Jellyfin puts a
/// scheme of its own, since it hands out no paths.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Listing(String);

impl Listing {
    /// Made by the backend that will be asked to open it.
    pub fn new(inner: impl Into<String>) -> Self {
        Self(inner.into())
    }

    /// For the backend that made it, and for tests that want to see what it said.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A play the server keeps track of, which this playback owns and must end afterwards.
///
/// What names one differs by backend - Plex a conversion it was told to call by a name we
/// made up and which of its two transcoders that was, Jellyfin a play session it hands out
/// for every play, converted or not - so the handle is the backend's own and travels back
/// to it unread.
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

/// What the server settled on doing with a file, for the screen to say.
///
/// These are Jellyfin's distinctions, which are finer than Plex's: Plex can say whether it
/// is converting but not which parts of the file survive, so it collapses into the two
/// ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// The file is being served as it stands.
    Direct,
    /// Same picture and same sound, repackaged.
    Remux,
    /// Same picture, sound re-encoded.
    DirectStream,
    /// Picture re-encoded.
    Transcode,
}

/// What is being played. Music is not video with a different icon: an album is meant to
/// be heard end to end, so it is handed to mpv whole and decoded across track boundaries.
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

    /// What Plex calls this in a timeline. Its vocabulary is narrower than ours.
    pub fn as_plex(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Music => "music",
        }
    }
}

/// Which file is wanted and how, as the question of how to play it is put to a backend.
///
/// An item can hold more than one version of the same thing, so "this item" is not
/// specific enough: the version travels too, by position for Plex, which names versions
/// that way, and by id for Jellyfin, which does not. The quality rides along because
/// whether a file can be played and how it should be sent are the same question.
pub struct Wanted<'a> {
    pub kind: Kind,
    pub id: &'a str,
    pub media_index: usize,
    pub part_index: usize,
    /// The version by the server's own id for it, where it has one.
    pub source: Option<&'a str>,
    pub quality: Quality,
    /// Where the file itself is, for playing it as it stands, where the server named it.
    /// Plex names a file by a path of its own that nothing derives from the indices, so
    /// the caller carries it rather than the backend working it back out.
    pub file: Option<&'a str>,
    /// Where to start, so a conversion can begin there rather than at the top.
    pub start_ms: i64,
    /// Whether the tracks below are known at all. Without it, no subtitle to keep would
    /// read the same as nobody having said.
    pub tracks_known: bool,
    /// The sound track to play, by the server's id for it.
    pub audio: Option<String>,
    /// A subtitle to keep through a conversion, which the server either burns into the
    /// picture or hands back as a file of its own. Only ever a stream of the file being
    /// converted.
    pub subtitle: Option<String>,
    /// A subtitle file to fetch alongside, already a url.
    pub sidecar: Option<&'a str>,
}

/// Everything needed to open one file, as the backend settled it.
///
/// Built by the backend rather than by the caller, because whether a file can be sent as
/// it stands and where to fetch it from are the same question - which is how Jellyfin asks
/// it, and how Plex is made to look from out here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Playable {
    pub url: String,
    /// Headers mpv must send for itself, already `Name: value`. It fetches the file and
    /// every segment of a conversion, so whatever the server answers those by has to
    /// travel with mpv and not only with the question we asked ourselves.
    pub headers: Vec<String>,
    /// A play this playback owns, where the server started one.
    pub session: Option<Session>,
    pub method: Method,
    /// Which version the server settled on, by its own id for it, where it chose one.
    pub source: Option<String>,
    /// A subtitle file for mpv to fetch alongside, as a url it can be let in at.
    pub sidecar: Option<String>,
    /// Why the file is not being sent as it stands, in the server's words, where it said.
    pub reasons: Vec<String>,
}

/// One line on a section's sort menu.
///
/// The direction travels with the ordering rather than as a second key, because that is
/// the part both servers agree on: Plex hands out a `key`/`descKey` pair and collapses it
/// into this while parsing, Jellyfin has a `sortOrder` parameter already.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sort {
    /// What the server is told to order by: `addedAt`, or `DateCreated`.
    pub key: String,
    /// What to call it on screen: `Date Added`.
    pub label: String,
    /// Which way round this ordering is normally wanted: newest first, but titles A to Z.
    pub descending_by_default: bool,
}

/// One way a section can be narrowed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facet {
    /// The query parameter it sets: `genre`.
    pub param: String,
    /// What to call it on screen: `Genre`.
    pub label: String,
    /// Where its values are listed, for a facet that has more than one. A yes-or-no facet
    /// has none: there is only the one choice, so picking the facet is picking it.
    pub values: Option<Listing>,
}

/// One value a facet can take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// What the server is told: `13201`, or `1` for a yes-or-no facet.
    pub value: String,
    /// What to show: `Action`.
    pub label: String,
}

/// One letter of a section's index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Letter {
    /// What the server calls it, already escaped where that matters: `%23` for the
    /// numerals bucket.
    pub key: String,
    /// What to show: `#`.
    pub label: String,
}

/// What kind of thing a play queue holds. Never known without knowing which list it is a
/// queue of, which is why it travels inside `Follow` rather than being read off an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Queue {
    Audio,
    Video,
}

/// What to queue up behind the chosen item. Both kinds name a list rather than the item,
/// because that is the only question a server can answer: asked to queue one file it
/// builds a queue of one file, having no way to know the point was everything around it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Follow {
    /// The rest of what the item sits among, named by what they all belong to - the show
    /// for an episode, the album for a track.
    Siblings { id: String, queue: Queue },
    /// The rest of the playlist it was picked out of, which is a different list. A track
    /// in a mix is followed by the mix, not by its album.
    Playlist { id: String, queue: Queue },
    /// A list a controller sent, in its own order, with the chosen item at `at`. Only
    /// Jellyfin's controllers send one; Plex's hand over a queue the server already
    /// holds, and that is followed as the item's siblings instead.
    Given { ids: Vec<String>, at: usize },
}

/// Names a play queue the server built for itself, as opposed to a position in it. Both
/// halves are needed together or not at all, so they travel as one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Built {
    pub id: i64,
    pub version: i64,
}

/// Everything that follows the chosen item, the item itself included and in place.
///
/// Splitting the list around the playing item is the caller's job and is the same
/// whoever built the list, which is why this is items in order rather than a before and
/// an after.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Queued {
    pub items: Vec<Item>,
    /// The server's own name for this queue, where it made one and can be told about it
    /// again. Absent on a backend where the queue is only ever the client's own idea, and
    /// then there is nothing for a remote control to be shown.
    pub named: Option<Built>,
    /// Which slot is the chosen item's, where the queue can say. A list holding the same
    /// thing twice has two slots with its id, and only one of them was chosen.
    pub chosen: Option<String>,
}

/// A track the viewer picked in the player, in the form a server can be told it.
///
/// The ids are the server's own and are only ever handed back, so what they look like is
/// its business.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub part_id: String,
    pub audio_stream_id: Option<String>,
    pub subtitle_stream_id: Option<String>,
}

/// A subtitle, by the server's id for it, or none at all: what a controller asks for and
/// what a server is told is showing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    Off,
    Stream(String),
}

/// Which slice of a long list to ask for. How it travels is the backend's business -
/// Plex takes it in headers, Jellyfin in the query.
#[derive(Debug, Clone, Copy)]
pub struct Page {
    pub start: i64,
    pub size: i64,
}

/// A page of items, as a listing screen wants it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PageItems {
    pub items: Vec<Item>,
    /// How many arrived in this page.
    pub size: Option<i64>,
    /// How many there are altogether, where the server paginates. Absent on endpoints
    /// that answer with everything they have.
    pub total_size: Option<i64>,
    /// Where this page starts.
    pub offset: Option<i64>,
    /// What the page is called - the library name, the show name.
    pub title: Option<String>,
    /// What it sits inside, where the server says so.
    pub parent_title: Option<String>,
}

impl PageItems {
    /// Total item count for pagination, falling back to `size` when the server omits a
    /// total (it only appears on paginated endpoints).
    pub fn total(&self) -> i64 {
        self.total_size.or(self.size).unwrap_or(0)
    }
}

/// One library on a server, as the home screen lists them.
///
/// Only what it takes to put a row on screen and open it again. A server says a great deal
/// more about its libraries - which agent scans them, which language they are catalogued
/// in - and none of it survives the trip, because nothing outside the backend could do
/// anything with it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Section {
    pub id: String,
    pub title: String,
    /// What the library holds: `movie`, `show`, `artist`, `photo`.
    pub kind: String,
}

/// A heading with a handful of things under it: one shelf of the home screen, or one
/// group of search results.
///
/// A shelf is the server's opinion about what to show, so the client is deliberately
/// incurious about what any given one means. It draws the title, draws the items, and
/// hands `key` back untouched if the viewer wants the rest.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Shelf {
    pub title: Option<String>,
    /// Where the shelf goes on in full.
    pub key: Option<Listing>,
    /// Whether the server has more than it put on the shelf.
    pub more: bool,
    pub items: Vec<Item>,
    /// Every name this shelf answers to, for a viewer who has asked not to see it.
    ///
    /// A list rather than one name because a backend may know a shelf by more than one:
    /// Plex gives each shelf both an identifier and a context, writes the context two ways,
    /// and which of them a viewer would think to type is not for us to guess.
    pub names: Vec<String>,
}

impl Shelf {
    /// Whether this is the shelf somebody meant when they wrote `name`.
    ///
    /// Case-insensitive and trimmed, because these come from a config file written by
    /// hand. An empty name matches nothing rather than everything - a blank line in a list
    /// of shelves to hide should hide none of them.
    pub fn is_called(&self, name: &str) -> bool {
        let name = name.trim();
        !name.is_empty()
            && self
                .names
                .iter()
                .any(|known| known.eq_ignore_ascii_case(name))
    }
}

/// One thing in a library: a film, an episode, a season, an album, a playlist, or - when
/// it carries a `player` - somebody else's session.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Item {
    pub id: Option<String>,
    /// Where this sits in a queue. A queue can hold the same item twice, so a position is
    /// identified by this rather than by `id`. Only present on items that came from one.
    pub queue_id: Option<String>,
    /// The backend's own address for this item, where it needs one that is not the id.
    /// Plex reports progress against `/library/metadata/123` and opens children from the
    /// same path.
    pub path: Option<String>,
    /// `movie`, `episode`, `season`, `show`, `album`, `track`, `artist`, `playlist`.
    pub kind: Option<String>,
    pub title: Option<String>,
    pub summary: Option<String>,

    pub parent_id: Option<String>,
    pub parent_title: Option<String>,
    pub parent_index: Option<i64>,
    pub grandparent_id: Option<String>,
    pub grandparent_title: Option<String>,

    pub index: Option<i64>,
    pub year: Option<i64>,
    pub duration_ms: Option<i64>,
    /// How far in the viewer got.
    pub offset_ms: Option<i64>,
    pub play_count: Option<i64>,
    /// How many playable things are underneath: episodes in a show, tracks in an album.
    pub leaves: Option<i64>,
    pub played_leaves: Option<i64>,
    /// How many sit directly underneath: seasons in a show.
    pub children: Option<i64>,
    /// Who put it out: a record label on an album, a network on a show.
    pub studio: Option<String>,
    /// `audio` or `video`, on a playlist. What it holds, which decides what kind of queue
    /// playing out of it builds.
    pub playlist_kind: Option<String>,
    /// Set on a playlist the server maintains from a query rather than one built by hand.
    pub smart: Option<bool>,
    /// Unix seconds. Backends that answer with a date convert at their own edge.
    pub last_played_at: Option<i64>,
    pub added_at: Option<i64>,

    pub poster: Option<Art>,
    pub backdrop: Option<Art>,
    /// A playlist's artwork, which is a mosaic the server builds out of what is on it. It
    /// has no poster or backdrop of its own, so this is the only picture there is.
    pub mosaic: Option<Art>,

    /// The versions of this item that exist. More than one means the same film at two
    /// qualities, not two films.
    pub media: Vec<Media>,
    /// Whether `media` is empty because nobody said, rather than because there are none.
    /// A Jellyfin listing leaves the files out unless asked, since describing them costs
    /// the server a look at every one.
    pub files_unknown: bool,
    /// Only present when the request asked for them.
    pub markers: Vec<Marker>,

    /// Who is watching. Only on a session.
    pub user: Option<User>,
    /// What they are watching it on. Only on a session, and the thing that makes an item
    /// a session rather than a library row.
    pub player: Option<Player>,
}

impl Item {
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
        let duration = self.duration_ms.filter(|d| *d > 0)? as f64;
        let offset = self.offset_ms? as f64;
        Some((offset / duration).clamp(0.0, 1.0))
    }

    pub fn is_watched(&self) -> bool {
        match self.kind.as_deref() {
            // Containers carry no play count of their own, only leaf tallies.
            Some("show" | "season" | "artist" | "album") => {
                matches!((self.played_leaves, self.leaves),
                    (Some(seen), Some(total)) if total > 0 && seen >= total)
            }
            _ => self.play_count.unwrap_or(0) > 0,
        }
    }

    /// Highest-resolution version, which is what direct play should use.
    pub fn best_media(&self) -> Option<&Media> {
        self.media.get(self.best_media_index()?)
    }

    /// Where the chosen version sits. Plex names a version by its position, so asking the
    /// server about the file we are about to open means naming the same index; deriving
    /// both from one rule is what keeps the two answers about the same version.
    pub fn best_media_index(&self) -> Option<usize> {
        self.media
            .iter()
            .enumerate()
            .max_by_key(|(_, m)| m.height.unwrap_or(0))
            .map(|(index, _)| index)
    }

    /// The playable part of the best version.
    pub fn best_part(&self) -> Option<&Part> {
        self.best_media()?.parts.first()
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
    /// frame. A playlist has neither poster nor backdrop, only the mosaic the server
    /// builds out of what is on it, so without that every playlist row would be blank.
    pub fn artwork(&self) -> Option<&Art> {
        self.poster
            .as_ref()
            .or(self.backdrop.as_ref())
            .or(self.mosaic.as_ref())
    }

    /// The video stream of the part that would actually be opened, so that what is
    /// described is what would play.
    pub fn video_stream(&self) -> Option<&Stream> {
        self.best_part()?
            .streams
            .iter()
            .find(|stream| stream.kind == Some(Track::Video))
    }

    /// The audio stream that would actually be heard: the one the server says is selected,
    /// or the first if it says nothing. A film carries several and only one of them plays.
    pub fn audio_stream(&self) -> Option<&Stream> {
        let streams = &self.best_part()?.streams;
        let audio = || streams.iter().filter(|s| s.kind == Some(Track::Audio));
        audio()
            .find(|stream| stream.selected == Some(true))
            .or_else(|| audio().next())
    }
}

/// Whose session it is.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct User {
    pub name: Option<String>,
}

/// The client a session is running on, as the server sees it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Player {
    /// The name of the machine, as its owner set it - `keiko`, `Pixel 7`.
    pub title: Option<String>,
    /// The application - `shelfmpv`, `Plex for Android`.
    pub product: Option<String>,
    /// `playing`, `paused` or `buffering`.
    pub state: Option<String>,
}

/// A stretch of an episode the server has recognised as skippable.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Marker {
    /// `intro`, `credits`, `recap`, `preview` or `commercial`. Anything else is a kind
    /// we do not act on.
    pub kind: Option<String>,
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
}

/// One version of an item: a particular file at a particular quality.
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
    /// What the audio really is, past the codec: `dolby truehd + dolby atmos`, `ma + dts:x`,
    /// `ma`, `lc`. Present at this level, so the object formats can be named without
    /// asking for the streams.
    pub audio_profile: Option<String>,
    /// Already a label rather than a number: `24p`, `60p`, `PAL`.
    pub frame_rate: Option<String>,
    pub parts: Vec<Part>,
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
    /// Counted from the channels rather than read from the stream's own layout, which is
    /// not sent with a library listing. The counts that do not have a household name are
    /// given as a count, which is at least not wrong.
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

/// A file on disk belonging to a version. Nearly always exactly one per version; more
/// than one means a film split across discs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Part {
    pub id: Option<String>,
    /// The backend's address for the raw file, e.g. `/library/parts/123/456/file.mkv`.
    pub path: Option<String>,
    /// Where it sits on the server's own disk. Shown, never opened.
    pub file: Option<String>,
    pub size: Option<i64>,
    pub duration_ms: Option<i64>,
    pub container: Option<String>,
    pub streams: Vec<Stream>,
}

/// Which of the three things a stream is. Backends number or name these differently;
/// past their parsers there is only this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Track {
    Video,
    Audio,
    Subtitle,
}

/// One track inside a file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stream {
    pub id: Option<String>,
    pub kind: Option<Track>,
    pub codec: Option<String>,
    pub language: Option<String>,
    pub language_tag: Option<String>,
    /// What the server would call this track in a menu.
    pub title: Option<String>,
    pub selected: Option<bool>,
    /// Present only on subtitles that are a sidecar file rather than a track in the video.
    /// The backend's address for that file.
    pub external: Option<String>,

    /// How the dynamic range should be named - `DoVi/HDR10`, `HDR10+`, `HLG` - or `None`
    /// for ordinary range. A name rather than the flags it was worked out from, because
    /// only Plex makes you work it out.
    pub range: Option<String>,
    /// Bits per sample. On a video stream this is the colour depth, on an audio stream the
    /// sample depth - the same word for two different things, which is why it is read off
    /// whichever stream is being described rather than off the file.
    pub bit_depth: Option<i64>,
    /// Audio only, in Hz.
    pub sample_rate: Option<i64>,
    /// What the stream itself calls its layout: `stereo`, `5.1(side)`, `7.1`. More exact
    /// than counting the channels, but absent from every listing.
    pub layout: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Anything out of a library is not a session, however fully it is described.
    #[test]
    fn a_library_row_is_not_a_session() {
        assert!(!Item::default().is_session());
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

    /// Recently Added lists seasons next to films and albums, where a bare "Season 6"
    /// names nothing at all.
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

    /// An artist is already its own full name, and Plex's Recently Played Music shelf is
    /// a list of them, so there is nothing to prefix it with.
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

        // A track's artist is two levels up, since its parent is the album.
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

        // Plex sometimes reports an offset past the end of the file.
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

        // A play count on a container is meaningless and must not count.
        show.play_count = Some(5);
        assert!(!show.is_watched());
    }

    /// A playlist has neither poster nor backdrop, only the mosaic the server builds out
    /// of what is on it, so a poster that looks no further leaves every playlist row
    /// blank.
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

        // Where there is a real poster it still wins, so nothing else changes picture.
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
