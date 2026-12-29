use std::collections::HashMap;

use serde::{Deserialize, Deserializer};

use crate::media;

// Jellyfin counts time in .NET ticks of a hundred nanoseconds; the rest counts milliseconds.
const TICKS_PER_MS: i64 = 10_000;

pub fn ms(ticks: i64) -> i64 {
    ticks / TICKS_PER_MS
}

pub fn ticks(ms: i64) -> i64 {
    ms * TICKS_PER_MS
}

// The server may send a list as `null` rather than leave it out.
fn nullable<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct QueryResult {
    #[serde(default, deserialize_with = "nullable")]
    pub items: Vec<Item>,
    pub total_record_count: Option<i64>,
    pub start_index: Option<i64>,
}

impl QueryResult {
    pub fn page(self) -> media::PageItems {
        let items: Vec<media::Item> = self.items.into_iter().map(media::Item::from).collect();
        media::PageItems {
            size: Some(items.len() as i64),
            total_size: self.total_record_count,
            offset: self.start_index,
            items,
            title: None,
            parent_title: None,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Item {
    pub id: Option<String>,
    pub name: Option<String>,
    #[serde(rename = "Type")]
    pub kind: Option<String>,
    pub collection_type: Option<String>,
    pub media_type: Option<String>,
    pub overview: Option<String>,

    pub series_id: Option<String>,
    pub series_name: Option<String>,
    pub season_id: Option<String>,
    pub season_name: Option<String>,
    pub album_id: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub album_artists: Vec<Named>,
    pub parent_id: Option<String>,

    pub index_number: Option<i64>,
    pub parent_index_number: Option<i64>,
    pub production_year: Option<i64>,
    pub run_time_ticks: Option<i64>,
    pub child_count: Option<i64>,
    pub recursive_item_count: Option<i64>,
    #[serde(default, deserialize_with = "nullable")]
    pub studios: Vec<Named>,
    pub date_created: Option<String>,
    pub user_data: Option<UserData>,

    #[serde(default, deserialize_with = "nullable")]
    pub genres: Vec<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub people: Vec<Person>,
    #[serde(default, deserialize_with = "nullable")]
    pub taglines: Vec<String>,
    pub official_rating: Option<String>,
    pub community_rating: Option<f64>,
    pub critic_rating: Option<f64>,
    pub premiere_date: Option<String>,

    #[serde(default, deserialize_with = "nullable")]
    pub image_tags: HashMap<String, String>,
    #[serde(default, deserialize_with = "nullable")]
    pub backdrop_image_tags: Vec<String>,
    pub series_primary_image_tag: Option<String>,
    pub album_primary_image_tag: Option<String>,
    pub parent_thumb_item_id: Option<String>,
    pub parent_thumb_image_tag: Option<String>,
    pub parent_backdrop_item_id: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub parent_backdrop_image_tags: Vec<String>,

    // Absent unless asked for; not the same as there being none.
    pub media_sources: Option<Vec<MediaSource>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Person {
    pub name: Option<String>,
    pub role: Option<String>,
    #[serde(rename = "Type")]
    pub kind: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Named {
    pub id: Option<String>,
    pub name: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Filters {
    #[serde(default, deserialize_with = "nullable")]
    pub tags: Vec<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub official_ratings: Vec<String>,
    #[serde(default, deserialize_with = "nullable")]
    pub years: Vec<i64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Filters2 {
    #[serde(default, deserialize_with = "nullable")]
    pub genres: Vec<Named>,
    #[serde(default, deserialize_with = "nullable")]
    pub audio_languages: Vec<Language>,
    #[serde(default, deserialize_with = "nullable")]
    pub subtitle_languages: Vec<Language>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Language {
    pub name: Option<String>,
    pub value: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct UserData {
    pub playback_position_ticks: Option<i64>,
    pub play_count: Option<i64>,
    pub played: Option<bool>,
    pub unplayed_item_count: Option<i64>,
    pub last_played_date: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct MediaSource {
    pub id: Option<String>,
    pub path: Option<String>,
    pub container: Option<String>,
    pub size: Option<i64>,
    // Bits per second, where Plex says kilobits.
    pub bitrate: Option<i64>,
    pub run_time_ticks: Option<i64>,
    #[serde(default, deserialize_with = "nullable")]
    pub media_streams: Vec<MediaStream>,
    /// The server's choice of tracks, by stream index. The audio one is set whenever the
    /// server chose for a file with sound, so a subtitle missing beside it means "none".
    pub default_audio_stream_index: Option<i64>,
    pub default_subtitle_stream_index: Option<i64>,

    pub supports_direct_play: Option<bool>,
    pub supports_direct_stream: Option<bool>,
    pub supports_transcoding: Option<bool>,
    pub transcoding_url: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PlaybackInfo {
    #[serde(default, deserialize_with = "nullable")]
    pub media_sources: Vec<MediaSource>,
    pub play_session_id: Option<String>,
    pub error_code: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Segments {
    #[serde(default, deserialize_with = "nullable")]
    pub items: Vec<Segment>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Segment {
    #[serde(rename = "Type")]
    pub kind: Option<String>,
    pub start_ticks: Option<i64>,
    pub end_ticks: Option<i64>,
}

impl Segment {
    pub fn marker(self) -> Option<media::Marker> {
        let kind = match self.kind.as_deref()? {
            "Intro" => "intro",
            "Outro" => "credits",
            "Recap" => "recap",
            "Preview" => "preview",
            "Commercial" => "commercial",
            _ => return None,
        };
        Some(media::Marker {
            kind: Some(kind.into()),
            start_ms: self.start_ticks.map(ms),
            end_ms: self.end_ticks.map(ms),
        })
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct MediaStream {
    #[serde(rename = "Type")]
    pub kind: Option<String>,
    pub index: Option<i64>,
    pub codec: Option<String>,
    pub language: Option<String>,
    pub display_title: Option<String>,
    pub is_default: Option<bool>,
    pub is_external: Option<bool>,
    pub delivery_url: Option<String>,
    pub delivery_method: Option<String>,
    // A url to another server when `IsExternalUrl` is set.
    pub path: Option<String>,
    pub is_external_url: Option<bool>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub aspect_ratio: Option<String>,
    pub channels: Option<i64>,
    pub channel_layout: Option<String>,
    pub profile: Option<String>,
    pub bit_depth: Option<i64>,
    pub sample_rate: Option<i64>,
    pub video_range_type: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Session {
    pub user_name: Option<String>,
    pub client: Option<String>,
    pub device_name: Option<String>,
    pub now_playing_item: Option<Item>,
    pub play_state: Option<PlayState>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PlayState {
    pub position_ticks: Option<i64>,
    pub is_paused: Option<bool>,
}

impl Session {
    pub fn playing(self) -> Option<media::Item> {
        let mut item = media::Item::from(self.now_playing_item?);
        let state = self.play_state.unwrap_or_default();
        item.offset_ms = state.position_ticks.map(ms).or(item.offset_ms);
        item.user = Some(media::User {
            name: self.user_name,
        });
        item.player = Some(media::Player {
            title: self.device_name,
            product: self.client,
            state: Some(match state.is_paused {
                Some(true) => "paused".into(),
                _ => "playing".into(),
            }),
        });
        Some(item)
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PublicInfo {
    pub id: String,
    pub server_name: Option<String>,
    pub version: Option<String>,
    // `LocalAddress` is deliberately not read: behind a proxy it is loopback, an address
    // nobody but the server can reach.
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Authenticated {
    pub access_token: String,
    pub user: SignedIn,
    pub server_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct SignedIn {
    pub id: String,
    pub name: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Me {
    pub configuration: Option<UserConfiguration>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct UserConfiguration {
    // The server applies this everywhere but the per-library Latest query, so we filter too.
    #[serde(default, deserialize_with = "nullable")]
    pub latest_items_excludes: Vec<String>,
}

pub fn kind(wire: &str) -> String {
    match wire {
        "Movie" => "movie",
        "Series" => "show",
        "Season" => "season",
        "Episode" => "episode",
        "MusicArtist" => "artist",
        "MusicAlbum" => "album",
        "Audio" => "track",
        "Playlist" => "playlist",
        "MusicVideo" | "Video" => "clip",
        other => return other.to_ascii_lowercase(),
    }
    .to_string()
}

pub fn range(wire: &str) -> Option<String> {
    let named = match wire {
        "HDR10" => "HDR10",
        "HDR10Plus" => "HDR10+",
        "HLG" => "HLG",
        "DOVIWithHDR10" => "DoVi/HDR10",
        "DOVIWithHDR10Plus" | "DOVIWithELHDR10Plus" => "DoVi/HDR10+",
        "DOVIWithHLG" => "DoVi/HLG",
        "DOVI" | "DOVIWithSDR" | "DOVIWithEL" => "DoVi",
        _ => return None,
    };
    Some(named.to_string())
}

pub fn unix_seconds(stamp: &str) -> Option<i64> {
    let (date, time) = stamp.split_once('T')?;
    let mut date = date.splitn(3, '-').map(|part| part.parse::<i64>().ok());
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    let time = time.trim_end_matches('Z');
    let time = time.split(['.', '+']).next()?;
    let mut time = time.splitn(3, ':').map(|part| part.parse::<i64>().ok());
    let (hour, minute, second) = (time.next()??, time.next()??, time.next()??);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }

    // Howard Hinnant's `days_from_civil`.
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

fn art(id: &str, kind: &str, tag: &str) -> media::Art {
    media::Art::new(format!("/Items/{id}/Images/{kind}?tag={tag}"))
}

impl Item {
    fn poster(&self) -> Option<media::Art> {
        if let (Some(id), Some(tag)) = (&self.id, self.image_tags.get("Primary")) {
            return Some(art(id, "Primary", tag));
        }
        if let (Some(id), Some(tag)) = (&self.series_id, &self.series_primary_image_tag) {
            return Some(art(id, "Primary", tag));
        }
        if let (Some(id), Some(tag)) = (&self.album_id, &self.album_primary_image_tag) {
            return Some(art(id, "Primary", tag));
        }
        if let (Some(id), Some(tag)) = (&self.parent_thumb_item_id, &self.parent_thumb_image_tag) {
            return Some(art(id, "Thumb", tag));
        }
        None
    }

    fn backdrop(&self) -> Option<media::Art> {
        if let (Some(id), Some(tag)) = (&self.id, self.backdrop_image_tags.first()) {
            return Some(art(id, "Backdrop", tag));
        }
        match (
            &self.parent_backdrop_item_id,
            self.parent_backdrop_image_tags.first(),
        ) {
            (Some(id), Some(tag)) => Some(art(id, "Backdrop", tag)),
            _ => None,
        }
    }
}

impl From<Item> for media::Item {
    fn from(wire: Item) -> Self {
        let poster = wire.poster();
        let backdrop = wire.backdrop();
        let kind = wire.kind.as_deref().map(kind);
        let user = wire.user_data.unwrap_or_default();
        let id = wire.id.clone().unwrap_or_default();
        let audio = wire.media_type.as_deref() == Some("Audio");
        let files_unknown = wire.media_sources.is_none();
        let media: Vec<media::Media> = wire
            .media_sources
            .unwrap_or_default()
            .into_iter()
            .map(|source| version(source, &id, audio))
            .collect();
        let artist_id = wire
            .album_artists
            .first()
            .and_then(|artist| artist.id.clone());

        let (parent_id, parent_title, grandparent_id, grandparent_title) = match kind.as_deref() {
            Some("season") => (wire.series_id, wire.series_name, None, None),
            Some("album") => (artist_id, wire.album_artist, None, None),
            Some("track") => (wire.album_id, wire.album, artist_id, wire.album_artist),
            _ => (
                wire.season_id.or(wire.parent_id),
                wire.season_name,
                wire.series_id,
                wire.series_name,
            ),
        };
        let played_leaves = wire
            .recursive_item_count
            .zip(user.unplayed_item_count)
            .map(|(all, left)| (all - left).max(0));
        // A real `Played` with no count still has to read as watched.
        let play_count = match (user.play_count, user.played) {
            (Some(count), Some(true)) => Some(count.max(1)),
            (None, Some(true)) => Some(1),
            (count, _) => count,
        };
        let credited = |kinds: &[&str]| -> Vec<&Person> {
            wire.people
                .iter()
                .filter(|p| p.name.is_some() && kinds.contains(&p.kind.as_deref().unwrap_or("")))
                .collect()
        };
        let named = |kinds: &[&str]| -> Vec<String> {
            credited(kinds)
                .into_iter()
                .filter_map(|p| p.name.clone())
                .collect()
        };
        let directors = named(&["Director"]);
        let writers = named(&["Writer"]);
        let cast = credited(&["Actor", "GuestStar"])
            .into_iter()
            .map(|p| media::Credit {
                name: p.name.clone().unwrap_or_default(),
                role: p.role.clone().filter(|role| !role.is_empty()),
            })
            .collect();
        let ratings = [
            wire.community_rating.map(|r| format!("★ {r:.1}")),
            wire.critic_rating.map(|r| format!("Critics {r:.0}%")),
        ]
        .into_iter()
        .flatten()
        .collect();

        Self {
            server: media::ServerId::default(),
            path: wire.id.as_ref().map(|id| format!("/Items?ids={id}")),
            id: wire.id,
            guid: None,
            copies: Vec::new(),
            library: None,
            queue_id: None,
            kind,
            title: wire.name,
            sort_title: None,
            summary: wire.overview,
            parent_id,
            parent_title,
            parent_index: wire.parent_index_number,
            grandparent_id,
            grandparent_title,
            index: wire.index_number,
            year: wire.production_year,
            // The file's own length first: a `.strm` item carries none of its own.
            duration_ms: media
                .iter()
                .find_map(|media| media.duration_ms)
                .or(wire.run_time_ticks.filter(|&t| t > 0).map(ms)),
            offset_ms: user.playback_position_ticks.filter(|&t| t > 0).map(ms),
            play_count,
            leaves: wire.recursive_item_count,
            played_leaves,
            children: wire.child_count,
            studio: wire.studios.into_iter().find_map(|studio| studio.name),
            playlist_kind: wire.media_type.map(|kind| kind.to_ascii_lowercase()),
            smart: None,
            last_played_at: user.last_played_date.as_deref().and_then(unix_seconds),
            added_at: wire.date_created.as_deref().and_then(unix_seconds),
            score: None,
            genres: wire.genres,
            directors,
            writers,
            cast,
            content_rating: wire.official_rating,
            tagline: wire.taglines.into_iter().next(),
            released: wire
                .premiere_date
                .and_then(|date| date.get(..10).map(str::to_string)),
            ratings,
            poster,
            backdrop,
            mosaic: None,
            media,
            version: None,
            files_unknown,
            markers: Vec::new(),
            user: None,
            player: None,
        }
    }
}

impl From<MediaSource> for media::Media {
    fn from(wire: MediaSource) -> Self {
        let mut streams: Vec<media::Stream> =
            wire.media_streams.iter().map(media::Stream::from).collect();
        let audio = wire.default_audio_stream_index;
        let subtitle = wire.default_subtitle_stream_index;
        if audio.is_some() || subtitle.is_some() {
            for (stream, told) in streams.iter_mut().zip(&wire.media_streams) {
                let chosen = match stream.kind {
                    Some(media::Track::Audio) => audio,
                    Some(media::Track::Subtitle) => subtitle,
                    _ => continue,
                };
                stream.selected = Some(told.index.is_some() && told.index == chosen);
            }
        }
        let video = wire
            .media_streams
            .iter()
            .find(|stream| stream.kind.as_deref() == Some("Video"));
        let audio = {
            let audio = wire
                .media_streams
                .iter()
                .filter(|stream| stream.kind.as_deref() == Some("Audio"));
            let first = audio.clone().next();
            let flagged = audio.clone().find(|stream| stream.is_default == Some(true));
            audio
                .clone()
                .find(|stream| {
                    stream.index.is_some() && stream.index == wire.default_audio_stream_index
                })
                .or(flagged)
                .or(first)
        };
        let duration_ms = wire.run_time_ticks.map(ms);

        Self {
            id: wire.id.clone(),
            duration_ms,
            bitrate: wire.bitrate.map(|bits| bits / 1000),
            width: video.and_then(|v| v.width),
            height: video.and_then(|v| v.height),
            video_codec: video.and_then(|v| v.codec.clone()),
            audio_codec: audio.and_then(|a| a.codec.clone()),
            container: wire.container.clone(),
            aspect_ratio: video.and_then(|v| aspect(v.aspect_ratio.as_deref()?)),
            audio_channels: audio.and_then(|a| a.channels),
            audio_profile: audio.and_then(|a| a.profile.clone()),
            frame_rate: None,
            parts: vec![media::Part {
                id: wire.id,
                path: None,
                file: wire.path,
                size: wire.size,
                duration_ms,
                container: wire.container,
                streams,
            }],
        }
    }
}

fn version(source: MediaSource, item: &str, audio: bool) -> media::Media {
    let source_id = source.id.clone().unwrap_or_default();
    let sidecars: HashMap<String, String> = source
        .media_streams
        .iter()
        .filter_map(|stream| {
            let url = sidecar(stream, item, &source_id)?;
            Some((stream.index?.to_string(), url))
        })
        .collect();
    let mut media = media::Media::from(source);
    let route = if audio { "Audio" } else { "Videos" };
    for part in &mut media.parts {
        part.path = Some(format!(
            "/{route}/{item}/stream?static=true&MediaSourceId={source_id}"
        ));
        // `streams` dropped the kinds nothing plays, so they are matched back up by id,
        // which is the stream's index in the file.
        for stream in &mut part.streams {
            if stream.external.is_none() {
                stream.external = stream.id.as_ref().and_then(|id| sidecars.get(id)).cloned();
            }
        }
    }
    media
}

/// A plain item answer leaves `DeliveryUrl` empty - only `PlaybackInfo` fills it in - so
/// the route is built here. A subtitle on another server is fetched from its own `Path`.
fn sidecar(stream: &MediaStream, item: &str, source: &str) -> Option<String> {
    if stream.kind.as_deref() != Some("Subtitle") || stream.is_external != Some(true) {
        return None;
    }
    if let Some(url) = &stream.delivery_url {
        return Some(url.clone());
    }
    if stream.is_external_url == Some(true) {
        return stream.path.clone();
    }
    let format = match stream.codec.as_deref()?.to_ascii_lowercase().as_str() {
        "subrip" => "srt".to_string(),
        "webvtt" => "vtt".to_string(),
        codec => codec.to_string(),
    };
    let index = stream.index?;
    Some(format!(
        "/Videos/{item}/{source}/Subtitles/{index}/0/Stream.{format}"
    ))
}

fn aspect(ratio: &str) -> Option<f64> {
    let (width, height) = ratio.split_once(':')?;
    let (width, height) = (
        width.trim().parse::<f64>().ok()?,
        height.trim().parse::<f64>().ok()?,
    );
    (height > 0.0).then_some(width / height)
}

impl From<&MediaStream> for media::Stream {
    fn from(wire: &MediaStream) -> Self {
        Self {
            id: wire.index.map(|index| index.to_string()),
            kind: match wire.kind.as_deref() {
                Some("Video") => Some(media::Track::Video),
                Some("Audio") => Some(media::Track::Audio),
                Some("Subtitle") => Some(media::Track::Subtitle),
                _ => None,
            },
            codec: wire.codec.clone(),
            language: None,
            language_tag: wire.language.clone(),
            title: wire.display_title.clone(),
            selected: wire.is_default,
            external: match wire.is_external {
                Some(true) => wire.delivery_url.clone(),
                _ => None,
            },
            range: wire.video_range_type.as_deref().and_then(range),
            bit_depth: wire.bit_depth,
            sample_rate: wire.sample_rate,
            layout: wire.channel_layout.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_and_milliseconds_round_trip() {
        for ms_in in [0, 1, 999, 1_234_567, 7_200_000] {
            assert_eq!(ms(ticks(ms_in)), ms_in);
        }
        assert_eq!(ms(25_200_123_456), 2_520_012);
    }

    #[test]
    fn dates_read_as_unix_seconds_whatever_the_fraction() {
        assert_eq!(unix_seconds("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            unix_seconds("2024-05-01T12:34:56.1234567Z"),
            Some(1_714_566_896)
        );
        assert_eq!(
            unix_seconds("2000-02-29T00:00:00.0000000Z"),
            Some(951_782_400)
        );
        assert_eq!(unix_seconds("not a date"), None);
        assert_eq!(unix_seconds("2024-13-01T00:00:00Z"), None);
    }

    #[test]
    fn every_dynamic_range_is_named_as_plex_names_it() {
        assert_eq!(range("SDR"), None);
        assert_eq!(range("HDR10").as_deref(), Some("HDR10"));
        assert_eq!(range("HDR10Plus").as_deref(), Some("HDR10+"));
        assert_eq!(range("DOVIWithHDR10").as_deref(), Some("DoVi/HDR10"));
        assert_eq!(range("DOVI").as_deref(), Some("DoVi"));
        assert_eq!(range("SomethingNew"), None);
    }

    #[test]
    fn types_become_the_kinds_the_app_opens() {
        assert_eq!(kind("Series"), "show");
        assert_eq!(kind("MusicAlbum"), "album");
        assert_eq!(kind("Audio"), "track");
        assert_eq!(kind("BoxSet"), "boxset");
    }

    #[test]
    fn an_episode_reads_its_parentage_position_and_the_series_poster() {
        let wire: Item = serde_json::from_value(serde_json::json!({
            "Id": "ep1", "Name": "Pilot", "Type": "Episode",
            "SeriesId": "s1", "SeriesName": "Andor", "SeasonId": "se1", "SeasonName": "Season 1",
            "IndexNumber": 1, "ParentIndexNumber": 1, "RunTimeTicks": 25_200_000_000i64,
            "UserData": { "PlaybackPositionTicks": 6_000_000_000i64, "PlayCount": 0, "Played": false },
            "ImageTags": {}, "SeriesPrimaryImageTag": "abc",
            "BackdropImageTags": null
        }))
        .expect("parses");
        let item = media::Item::from(wire);

        assert_eq!(item.kind.as_deref(), Some("episode"));
        assert_eq!(item.grandparent_title.as_deref(), Some("Andor"));
        assert_eq!(item.grandparent_id.as_deref(), Some("s1"));
        assert_eq!(item.parent_id.as_deref(), Some("se1"));
        assert_eq!(item.duration_ms, Some(2_520_000));
        assert_eq!(item.offset_ms, Some(600_000));
        assert!(!item.is_watched());
        assert_eq!(
            item.poster.as_ref().map(media::Art::as_str),
            Some("/Items/s1/Images/Primary?tag=abc")
        );
    }

    #[test]
    fn played_without_a_count_is_still_watched() {
        let wire: Item = serde_json::from_value(serde_json::json!({
            "Id": "m1", "Type": "Movie", "UserData": { "Played": true, "PlayCount": 0 }
        }))
        .expect("parses");
        assert!(media::Item::from(wire).is_watched());
    }

    #[test]
    fn an_album_and_a_season_are_titled_by_what_they_belong_to() {
        let album: Item = serde_json::from_value(serde_json::json!({
            "Id": "al", "Type": "MusicAlbum", "Name": "Colours",
            "AlbumArtist": "Sine", "AlbumArtists": [{ "Id": "ar", "Name": "Sine" }]
        }))
        .expect("parses");
        let album = media::Item::from(album);
        assert_eq!(album.display_title(), "Sine - Colours");
        assert_eq!(album.parent_id.as_deref(), Some("ar"));

        let season: Item = serde_json::from_value(serde_json::json!({
            "Id": "se1", "Type": "Season", "Name": "Season 1",
            "SeriesId": "s1", "SeriesName": "Andor"
        }))
        .expect("parses");
        let season = media::Item::from(season);
        assert_eq!(season.display_title(), "Andor - Season 1");
        assert_eq!(season.parent_id.as_deref(), Some("s1"));
    }

    #[test]
    fn a_series_counts_what_was_watched_from_what_is_left() {
        let wire: Item = serde_json::from_value(serde_json::json!({
            "Id": "s1", "Type": "Series", "RecursiveItemCount": 10,
            "UserData": { "UnplayedItemCount": 3 }
        }))
        .expect("parses");
        let item = media::Item::from(wire);
        assert_eq!((item.leaves, item.played_leaves), (Some(10), Some(7)));
    }

    #[test]
    fn a_series_with_no_runtime_has_no_duration() {
        let wire: Item = serde_json::from_value(serde_json::json!({
            "Id": "s1", "Type": "Series", "RunTimeTicks": 0
        }))
        .expect("parses");
        assert_eq!(media::Item::from(wire).duration_ms, None);
    }

    #[test]
    fn a_track_hangs_off_its_album() {
        let wire: Item = serde_json::from_value(serde_json::json!({
            "Id": "t1", "Type": "Audio", "Name": "One",
            "AlbumId": "a1", "Album": "Tones", "AlbumArtist": "Sine",
            "AlbumArtists": [{ "Id": "ar", "Name": "Sine" }],
            "AlbumPrimaryImageTag": "cover"
        }))
        .expect("parses");
        let item = media::Item::from(wire);
        assert_eq!(item.parent_id.as_deref(), Some("a1"));
        assert_eq!(item.parent_title.as_deref(), Some("Tones"));
        assert_eq!(item.grandparent_title.as_deref(), Some("Sine"));
        assert_eq!(item.grandparent_id.as_deref(), Some("ar"));
        assert_eq!(item.display_title(), "Sine - One");
        assert_eq!(
            item.poster.as_ref().map(media::Art::as_str),
            Some("/Items/a1/Images/Primary?tag=cover")
        );
    }

    #[test]
    fn a_version_is_named_where_it_can_be_fetched() {
        let wire: Item = serde_json::from_value(serde_json::json!({
            "Id": "m1", "Type": "Episode", "MediaType": "Video",
            "MediaSources": [{
                "Id": "src", "RunTimeTicks": 600_000_000,
                "MediaStreams": [
                    { "Type": "Subtitle", "Index": 2, "Codec": "subrip", "IsExternal": true },
                    { "Type": "Subtitle", "Index": 3, "Codec": "ass", "IsExternal": true,
                      "IsExternalUrl": true, "Path": "https://subs.example/one.ass" },
                    { "Type": "Subtitle", "Index": 4, "Codec": "ass" }
                ]
            }]
        }))
        .expect("parses");
        let item = media::Item::from(wire);
        assert!(!item.files_unknown);
        assert_eq!(item.duration_ms, Some(60_000));
        let part = item.best_part().expect("one file");
        assert_eq!(
            part.path.as_deref(),
            Some("/Videos/m1/stream?static=true&MediaSourceId=src")
        );
        let sidecars: Vec<Option<&str>> = part
            .streams
            .iter()
            .map(|stream| stream.external.as_deref())
            .collect();
        assert_eq!(
            sidecars,
            [
                Some("/Videos/m1/src/Subtitles/2/0/Stream.srt"),
                Some("https://subs.example/one.ass"),
                None
            ]
        );

        let row: Item = serde_json::from_value(serde_json::json!({ "Id": "m2", "Type": "Movie" }))
            .expect("parses");
        assert!(media::Item::from(row).files_unknown);
    }

    fn chosen(source: serde_json::Value) -> (Vec<i64>, Option<String>) {
        let wire: Item = serde_json::from_value(serde_json::json!({
            "Id": "m1", "Type": "Movie", "MediaSources": [source]
        }))
        .expect("parses");
        let item = media::Item::from(wire);
        let media = item.best_media().expect("one version");
        let on = media.parts[0]
            .streams
            .iter()
            .filter(|stream| stream.kind != Some(media::Track::Video))
            .filter(|stream| stream.selected == Some(true))
            .filter_map(|stream| stream.id.as_deref()?.parse().ok())
            .collect();
        (on, media.audio_codec.clone())
    }

    const STREAMS: &str = r#"[
        { "Type": "Video", "Index": 0, "Codec": "h264", "IsDefault": true },
        { "Type": "Audio", "Index": 1, "Codec": "ac3", "IsDefault": true },
        { "Type": "Audio", "Index": 2, "Codec": "aac" },
        { "Type": "Subtitle", "Index": 3, "Codec": "subrip", "IsDefault": true },
        { "Type": "Subtitle", "Index": 4, "Codec": "ass" }
    ]"#;

    #[test]
    fn the_servers_choice_of_tracks_outranks_the_files_own_flags() {
        let streams: serde_json::Value = serde_json::from_str(STREAMS).unwrap();
        let (on, audio) = chosen(serde_json::json!({
            "Id": "src", "MediaStreams": streams,
            "DefaultAudioStreamIndex": 2, "DefaultSubtitleStreamIndex": 4
        }));
        assert_eq!(on, [2, 4]);
        assert_eq!(
            audio.as_deref(),
            Some("aac"),
            "the sound described is the one played"
        );

        let (on, _) = chosen(serde_json::json!({
            "Id": "src", "MediaStreams": streams, "DefaultAudioStreamIndex": 1
        }));
        assert_eq!(
            on,
            [1],
            "a subtitle left out beside the sound is the server choosing none"
        );

        let (on, audio) = chosen(serde_json::json!({ "Id": "src", "MediaStreams": streams }));
        assert_eq!(on, [1, 3], "with no choice made, the file's flags stand");
        assert_eq!(audio.as_deref(), Some("ac3"));
    }

    #[test]
    fn the_servers_subtitle_is_taken_for_a_file_with_no_sound() {
        let (on, _) = chosen(serde_json::json!({
            "Id": "src", "DefaultSubtitleStreamIndex": 0,
            "MediaStreams": [
                { "Type": "Subtitle", "Index": 0, "Codec": "srt", "IsExternal": true },
                { "Type": "Video", "Index": 1, "Codec": "mpeg4" }
            ]
        }));
        assert_eq!(on, [0]);
    }

    #[test]
    fn a_media_source_describes_the_file_and_its_streams() {
        let wire: Item = serde_json::from_value(serde_json::json!({
            "Id": "m1", "Type": "Movie",
            "MediaSources": [{
                "Id": "src", "Path": "/films/a.mkv", "Container": "mkv", "Bitrate": 8_000_000,
                "MediaStreams": [
                    { "Type": "Video", "Index": 0, "Codec": "hevc", "Width": 3840, "Height": 2160,
                      "AspectRatio": "16:9", "VideoRangeType": "DOVIWithHDR10" },
                    { "Type": "Audio", "Index": 1, "Codec": "aac", "Channels": 2 },
                    { "Type": "Audio", "Index": 2, "Codec": "truehd", "Channels": 8,
                      "IsDefault": true, "Profile": "Dolby TrueHD + Dolby Atmos" },
                    { "Type": "Subtitle", "Index": 3, "Codec": "srt", "IsExternal": true,
                      "DeliveryUrl": "/Videos/m1/src/Subtitles/3/0/Stream.srt" },
                    { "Type": "EmbeddedImage", "Index": 4 }
                ]
            }]
        }))
        .expect("parses");
        let item = media::Item::from(wire);
        let media = item.best_media().expect("one version");

        assert_eq!(media.bitrate, Some(8000));
        assert_eq!((media.width, media.height), (Some(3840), Some(2160)));
        assert_eq!(
            media.audio_codec.as_deref(),
            Some("truehd"),
            "the default track"
        );
        assert_eq!(media.object_audio(), Some("Atmos"));
        let part = item.best_part().expect("one file");
        assert_eq!(part.file.as_deref(), Some("/films/a.mkv"));
        assert_eq!(
            item.video_stream().and_then(|s| s.range.as_deref()),
            Some("DoVi/HDR10")
        );
        let subtitle = &part.streams[3];
        assert_eq!(subtitle.kind, Some(media::Track::Subtitle));
        assert_eq!(
            subtitle.external.as_deref(),
            Some("/Videos/m1/src/Subtitles/3/0/Stream.srt")
        );
        assert_eq!(part.streams[4].kind, None, "cover art is not a track");
    }

    #[test]
    fn a_session_is_its_item_with_who_and_where() {
        let wire: Session = serde_json::from_value(serde_json::json!({
            "UserName": "ana", "Client": "Jellyfin Web", "DeviceName": "Firefox",
            "NowPlayingItem": { "Id": "m1", "Type": "Movie", "Name": "Stalker" },
            "PlayState": { "PositionTicks": 600_000_000i64, "IsPaused": true }
        }))
        .expect("parses");
        let item = wire.playing().expect("something is playing");

        assert!(item.is_session());
        assert_eq!(item.offset_ms, Some(60_000));
        assert_eq!(item.user.and_then(|u| u.name).as_deref(), Some("ana"));
        assert_eq!(item.player.and_then(|p| p.state).as_deref(), Some("paused"));
    }

    #[test]
    fn an_idle_client_is_not_a_session() {
        let wire: Session =
            serde_json::from_value(serde_json::json!({ "UserName": "ana" })).expect("parses");
        assert!(wire.playing().is_none());
    }

    #[test]
    fn people_are_split_into_directors_writers_and_cast() {
        let wire: Item = serde_json::from_value(serde_json::json!({
            "Id": "m1", "Type": "Movie", "Name": "Heat",
            "OfficialRating": "R", "CommunityRating": 8.2, "CriticRating": 87.0,
            "PremiereDate": "1995-12-15T00:00:00.0000000Z",
            "Taglines": ["A Los Angeles crime saga."],
            "Genres": ["Action", "Crime"],
            "People": [
                { "Name": "Michael Mann", "Role": null, "Type": "Director" },
                { "Name": "Michael Mann", "Role": "", "Type": "Writer" },
                { "Name": "Al Pacino", "Role": "Lt. Vincent Hanna", "Type": "Actor" },
                { "Name": "Someone", "Role": "Guest", "Type": "GuestStar" },
                { "Name": "Elliot Goldenthal", "Type": "Composer" }
            ]
        }))
        .expect("parses");
        let item = media::Item::from(wire);
        assert_eq!(item.directors, ["Michael Mann"]);
        assert_eq!(item.writers, ["Michael Mann"]);
        assert_eq!(
            item.cast,
            [
                media::Credit {
                    name: "Al Pacino".into(),
                    role: Some("Lt. Vincent Hanna".into())
                },
                media::Credit {
                    name: "Someone".into(),
                    role: Some("Guest".into())
                },
            ]
        );
        assert_eq!(item.genres, ["Action", "Crime"]);
        assert_eq!(item.content_rating.as_deref(), Some("R"));
        assert_eq!(item.tagline.as_deref(), Some("A Los Angeles crime saga."));
        assert_eq!(item.released.as_deref(), Some("1995-12-15"));
        assert_eq!(item.ratings, ["★ 8.2", "Critics 87%"]);
    }
}
