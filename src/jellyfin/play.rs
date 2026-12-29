use std::collections::HashMap;
use std::io::Write;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use reqwest::{Method as Verb, Url};
use serde::Serialize;
use serde_json::{json, Map, Value};

use super::client::{join_all, Server, DESCRIBED_FIELDS};
use super::profile;
use super::wire::{self, ticks, MediaSource, PlaybackInfo, QueryResult};
use crate::media::progress::{Playing, Report, State};
use crate::media::{
    Follow, Item, Kind, Marker, Method, Pick, Playable, Queue, Queued, Session, Sidecar, Wanted,
};

const QUEUE_BEFORE: usize = 100;
const QUEUE_LENGTH: usize = 300;
// A few hundred ids overflow the url.
const IDS_PER_REQUEST: usize = 100;

const VIDEO_REASONS: [&str; 11] = [
    "ContainerBitrateExceedsLimit",
    "VideoBitrateNotSupported",
    "VideoResolutionNotSupported",
    "VideoFramerateNotSupported",
    "VideoLevelNotSupported",
    "VideoProfileNotSupported",
    "VideoBitDepthNotSupported",
    "VideoRangeTypeNotSupported",
    "AnamorphicVideoNotSupported",
    "InterlacedVideoNotSupported",
    "RefFramesNotSupported",
];
const AUDIO_REASONS: [&str; 6] = [
    "AudioBitrateNotSupported",
    "AudioChannelsNotSupported",
    "AudioSampleRateNotSupported",
    "AudioBitDepthNotSupported",
    "AudioProfileNotSupported",
    "SecondaryAudioNotSupported",
];

impl Server {
    pub async fn resolve(&self, wanted: &Wanted<'_>) -> Result<Playable> {
        let path = format!("/Items/{}/PlaybackInfo", wanted.id);
        let answer: PlaybackInfo = self
            .request(Verb::POST, &path)
            .json(&asking(&self.user_id, wanted))
            .send()
            .await
            .with_context(|| format!("POST {path}"))?
            .error_for_status()?
            .json()
            .await
            .with_context(|| format!("parsing the answer from {path}"))?;
        // A refusal still answers 200, with this beside it.
        if let Some(code) = answer.error_code {
            bail!("the server will not play this: {code}");
        }
        let source = chosen(answer.media_sources)
            .with_context(|| format!("the server offered no way to play {}", wanted.id))?;
        let mut playable = self.settle(wanted, source);
        playable.session = answer.play_session_id.map(|id| Session::new(id, ""));
        self.prepare(playable).await
    }

    pub async fn follower(&self, wanted: &Wanted<'_>) -> Result<Playable> {
        if wanted.quality.converts() {
            return self.resolve(wanted).await;
        }
        let url = self.static_url(wanted, wanted.source);
        self.prepare(self.fetched(wanted, url, wanted.source)).await
    }

    fn settle(&self, wanted: &Wanted<'_>, source: MediaSource) -> Playable {
        let direct = source.supports_direct_play == Some(true)
            || source.supports_direct_stream == Some(true);
        let id = source.id.clone();
        match (direct, &source.transcoding_url) {
            (false, Some(path)) => {
                let (video, audio, reasons) = targets(path);
                let method = method(&source, &video, &audio, &reasons, wanted.audio.as_deref());
                let mut playable = self.fetched(wanted, format!("{}{path}", self.base), None);
                if playable.sidecar.is_none() {
                    playable.sidecar = handed_over(&source, wanted.subtitle.as_deref())
                        .map(|path| Sidecar::Url(format!("{}{path}", self.base)));
                }
                playable.method = method;
                playable.reasons = reasons;
                playable.source = id;
                playable
            }
            _ => {
                let url = self.static_url(wanted, id.as_deref());
                let mut playable = self.fetched(wanted, url, id.as_deref());
                playable.source = id;
                playable
            }
        }
    }

    fn static_url(&self, wanted: &Wanted<'_>, source: Option<&str>) -> String {
        let route = match wanted.kind {
            Kind::Music => "Audio",
            Kind::Video => "Videos",
        };
        let mut url = format!("{}/{route}/{}/stream?static=true", self.base, wanted.id);
        if let Some(source) = source {
            url.push_str(&format!("&MediaSourceId={source}"));
        }
        url
    }

    fn fetched(&self, wanted: &Wanted<'_>, url: String, source: Option<&str>) -> Playable {
        Playable {
            url,
            headers: vec![format!("Authorization: {}", self.authorization())],
            session: None,
            method: Method::Direct,
            source: source.map(str::to_string),
            sidecar: wanted.sidecar.map(|url| Sidecar::Url(url.into())),
            reasons: Vec::new(),
        }
    }

    async fn prepare(&self, mut playable: Playable) -> Result<Playable> {
        let url = media_url(&playable.url)?;
        if url.origin() != Url::parse(&self.base)?.origin() {
            bail!("refusing cross-origin Jellyfin media");
        }
        if let Some(Sidecar::Url(sub)) = &playable.sidecar {
            playable.sidecar = match subtitle(sub, &url).await {
                Ok(subtitle) => Some(subtitle),
                Err(_) => {
                    tracing::warn!("could not load the external subtitle");
                    None
                }
            };
        }
        playable.url = url.into();
        Ok(playable)
    }

    /// The stopped report is what makes the server stop converting; nothing to end here.
    pub async fn stop(&self, _session: &Session) -> Result<()> {
        Ok(())
    }

    pub async fn abandon(&self, session: &Session) -> Result<()> {
        let path = "/Videos/ActiveEncodings";
        self.request(Verb::DELETE, path)
            .query(&[
                ("deviceId", self.device_id()),
                ("playSessionId", session.id()),
            ])
            .send()
            .await
            .with_context(|| format!("DELETE {path}"))?
            .error_for_status()?;
        Ok(())
    }

    pub async fn report(&self, item: &Playing, report: Report) -> Result<()> {
        let route = match report.state {
            State::Started => "/Sessions/Playing",
            State::Playing | State::Paused => "/Sessions/Playing/Progress",
            State::Stopped => "/Sessions/Playing/Stopped",
        };
        self.request(Verb::POST, route)
            .json(&Progress::of(item, report))
            .send()
            .await
            .with_context(|| format!("POST {route}"))?
            .error_for_status()?;
        Ok(())
    }

    pub async fn markers(&self, id: &str) -> Result<Vec<Marker>> {
        let path = format!("/MediaSegments/{id}");
        let answer: wire::Segments = Self::read(self.get(&path), &path).await?;
        Ok(answer
            .items
            .into_iter()
            .filter_map(wire::Segment::marker)
            .collect())
    }

    pub async fn queue(&self, follow: &Follow, id: &str) -> Result<Queued> {
        let order = self.order(follow).await?;
        let given = match follow {
            Follow::Given { at, .. } => {
                Some(*at).filter(|&at| order.get(at).is_some_and(|each| each == id))
            }
            _ => None,
        };
        let Some(at) = given.or_else(|| order.iter().position(|each| each == id)) else {
            bail!("{id} is not in what it was meant to be queued with");
        };
        let start = at.saturating_sub(QUEUE_BEFORE);
        let window = &order[start..order.len().min(start + QUEUE_LENGTH)];

        let mut unique: Vec<String> = window.to_vec();
        unique.sort();
        unique.dedup();
        let asked = unique.chunks(IDS_PER_REQUEST).map(|chunk| {
            let server = self.clone();
            let ids = chunk.join(",");
            async move { server.described(&ids).await }
        });
        let mut found: HashMap<String, Item> = HashMap::new();
        for answer in join_all(asked).await {
            for item in answer? {
                if let Some(id) = item.id.clone() {
                    found.insert(id, item);
                }
            }
        }

        // `ids=` answers in an order of its own, so the order is put back from the list.
        // A slot is named by its place in the window, so duplicates and gaps keep their
        // positions.
        let slot = |n: usize| format!("playlistItem{n}");
        let items = window
            .iter()
            .enumerate()
            .filter_map(|(n, id)| {
                let mut item = found.get(id).cloned()?;
                item.queue_id = Some(slot(n));
                Some(item)
            })
            .collect();
        Ok(Queued {
            items,
            named: None,
            chosen: Some(slot(at - start)),
        })
    }

    async fn order(&self, follow: &Follow) -> Result<Vec<String>> {
        let request = match follow {
            Follow::Siblings {
                id,
                queue: Queue::Video,
            } => self
                .get(&format!("/Shows/{id}/Episodes"))
                .query(&[("isMissing", "false")]),
            Follow::Siblings {
                id,
                queue: Queue::Audio,
            } => self.get("/Items").query(&[
                ("parentId", id.as_str()),
                ("includeItemTypes", "Audio"),
                ("recursive", "true"),
                ("sortBy", "ParentIndexNumber,IndexNumber,SortName"),
            ]),
            Follow::Playlist { id, .. } => self.get(&format!("/Playlists/{id}/Items")),
            Follow::Given { ids, .. } => return Ok(ids.clone()),
        };
        let request = request.query(&[
            ("userId", self.user_id.as_str()),
            ("fields", ""),
            ("enableImages", "false"),
            ("enableUserData", "false"),
        ]);
        let answer: QueryResult = Self::read(request, "the queue").await?;
        Ok(answer
            .items
            .into_iter()
            .filter_map(|item| item.id)
            .collect())
    }

    async fn described(&self, ids: &str) -> Result<Vec<Item>> {
        let request = self
            .listing_request("/Items", DESCRIBED_FIELDS, None)
            .query(&[("ids", ids)]);
        let answer: QueryResult = Self::read(request, "/Items").await?;
        Ok(answer.page().items)
    }
}

/// An index without its version is silently ignored; a version is pinned only with an
/// index or if the viewer chose it, since naming one otherwise throws away the server's
/// choice for nothing.
fn asking(user: &str, wanted: &Wanted<'_>) -> Value {
    let mut body = Map::new();
    body.insert("UserId".into(), json!(user));
    body.insert("DeviceProfile".into(), profile::profile(wanted.quality));
    body.insert(
        "MaxStreamingBitrate".into(),
        json!(profile::bits_per_second(wanted.quality)),
    );
    body.insert("StartTimeTicks".into(), json!(ticks(wanted.start_ms)));
    body.insert("AutoOpenLiveStream".into(), json!(true));

    let index = |id: Option<&str>| id.and_then(|id| id.parse::<i64>().ok());
    let audio = index(wanted.audio.as_deref());
    let subtitle = index(wanted.subtitle.as_deref());
    let pinned = wanted.chosen || audio.is_some() || subtitle.is_some();
    let source = wanted.source.filter(|_| pinned);
    if let Some(source) = source {
        body.insert("MediaSourceId".into(), json!(source));
        if let Some(audio) = audio {
            body.insert("AudioStreamIndex".into(), json!(audio));
        }
        // The converted stream carries no subtitle tracks for mpv to show, so the server
        // keeps one through a conversion its own way. Always-burn is deliberately not
        // asked for: the server burns text in only where it re-encodes the picture, which
        // is not known until the conversion starts, so mpv would show both.
        if let Some(subtitle) = subtitle {
            body.insert("SubtitleStreamIndex".into(), json!(subtitle));
        }
    }
    let untracked = source.is_none() || audio.is_none();
    if untracked && wanted.tracks_known && wanted.subtitle.is_none() && wanted.quality.converts() {
        body.insert("SubtitleStreamIndex".into(), json!(-1));
    }
    Value::Object(body)
}

fn media_url(raw: &str) -> Result<Url> {
    let mut url = Url::parse(raw)?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        bail!("invalid Jellyfin media URL");
    }
    let is_key =
        |key: &str| key.eq_ignore_ascii_case("ApiKey") || key.eq_ignore_ascii_case("api_key");
    if url.query_pairs().any(|(key, _)| is_key(&key)) {
        let keep: Vec<_> = url
            .query_pairs()
            .into_owned()
            .filter(|(key, _)| !is_key(key))
            .collect();
        url.set_query(None);
        if !keep.is_empty() {
            url.query_pairs_mut().extend_pairs(keep);
        }
    }
    Ok(url)
}

// mpv applies the media headers to subtitle requests too. Fetch other origins separately.
async fn subtitle(raw: &str, media: &Url) -> Result<Sidecar> {
    let url = media_url(raw)?;
    if url.origin() == media.origin() {
        return Ok(Sidecar::Url(url.into()));
    }
    let response = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()?
        .get(url)
        .send()
        .await?;
    if !response.status().is_success() {
        bail!("subtitle request failed");
    }
    let bytes = crate::server::read_within(response, 8 * 1024 * 1024).await?;
    tokio::task::spawn_blocking(move || {
        let mut file = tempfile::NamedTempFile::new()?;
        file.write_all(&bytes)?;
        Ok(Sidecar::Local(file.into_temp_path().into()))
    })
    .await?
}

/// Only an in-file subtitle gets here, so the path is the server's own; a whole url is
/// another server's, and must not be fetched with our token.
fn handed_over(source: &MediaSource, subtitle: Option<&str>) -> Option<String> {
    let index = subtitle?.parse::<i64>().ok()?;
    source
        .media_streams
        .iter()
        .find(|stream| stream.index == Some(index))
        .filter(|stream| stream.delivery_method.as_deref() == Some("External"))
        .and_then(|stream| stream.delivery_url.clone())
        .filter(|url| url.starts_with('/'))
}

fn chosen(sources: Vec<MediaSource>) -> Option<MediaSource> {
    let playable = |source: &MediaSource| {
        source.supports_direct_play == Some(true)
            || source.supports_direct_stream == Some(true)
            || source.transcoding_url.is_some()
    };
    let weight = |source: &MediaSource| {
        i64::from(source.supports_direct_play == Some(true)) * 50_000
            + source.bitrate.unwrap_or(0) / 1000
    };
    let mut best: Option<MediaSource> = None;
    for source in sources.into_iter().filter(playable) {
        if best
            .as_ref()
            .is_none_or(|best| weight(&source) > weight(best))
        {
            best = Some(source);
        }
    }
    best
}

fn targets(path: &str) -> (String, String, Vec<String>) {
    let query = path.split_once('?').map_or("", |(_, query)| query);
    let mut video = String::new();
    let mut audio = String::new();
    let mut reasons = Vec::new();
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match key.as_ref() {
            "VideoCodec" => video = value.into_owned(),
            "AudioCodec" => audio = value.into_owned(),
            "TranscodeReasons" => {
                reasons = value
                    .split(',')
                    .map(str::trim)
                    .filter(|reason| !reason.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            _ => {}
        }
    }
    (video, audio, reasons)
}

/// A reason about a stream outranks the codec comparison: a same-codec re-encode names
/// the codec it started with and would otherwise read as a copy.
fn method(
    source: &MediaSource,
    video: &str,
    audio: &str,
    reasons: &[String],
    chosen_audio: Option<&str>,
) -> Method {
    let streams = &source.media_streams;
    let of = |kind: &str| streams.iter().find(|s| s.kind.as_deref() == Some(kind));
    let sound = chosen_audio
        .and_then(|id| id.parse::<i64>().ok())
        .and_then(|index| {
            streams
                .iter()
                .find(|s| s.index == Some(index) && s.kind.as_deref() == Some("Audio"))
        })
        .or_else(|| of("Audio"));

    let kept = |stream: Option<&wire::MediaStream>, target: &str, touching: &[&str]| {
        let Some(stream) = stream else {
            return true;
        };
        if reasons.iter().any(|r| touching.contains(&r.as_str())) {
            return false;
        }
        let codec = stream.codec.as_deref().unwrap_or("").to_ascii_lowercase();
        // Naming no codec is how the server says it leaves that kind alone.
        target.is_empty()
            || (!codec.is_empty()
                && target
                    .split(',')
                    .any(|name| name.trim().eq_ignore_ascii_case(&codec)))
    };

    if !kept(of("Video"), video, &VIDEO_REASONS) {
        Method::Transcode
    } else if !kept(sound, audio, &AUDIO_REASONS) {
        Method::DirectStream
    } else {
        Method::Remux
    }
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Progress<'a> {
    item_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    media_source_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    play_session_id: Option<&'a str>,
    position_ticks: i64,
    is_paused: bool,
    can_seek: bool,
    play_method: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    playlist_item_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    audio_stream_index: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    subtitle_stream_index: Option<i64>,
    /// Jellyfin 12 only takes this from the report that ends a play, but a play can end
    /// without a report of its own, so it rides every report.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    now_playing_queue: Vec<InQueue<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct InQueue<'a> {
    id: &'a str,
    playlist_item_id: &'a str,
}

impl<'a> Progress<'a> {
    fn of(item: &'a Playing, report: Report) -> Self {
        let settled = &item.settled;
        Self {
            item_id: &item.id,
            media_source_id: settled.source.as_deref(),
            play_session_id: settled.play_session.as_deref(),
            position_ticks: ticks(report.time_ms),
            is_paused: report.state == State::Paused,
            can_seek: true,
            play_method: match settled.method {
                None | Some(Method::Direct) => "DirectPlay",
                Some(_) => "Transcode",
            },
            playlist_item_id: item.slot.as_deref(),
            audio_stream_index: item.picked.audio.as_deref().and_then(index),
            subtitle_stream_index: match &item.picked.subtitle {
                Some(Pick::Off) => Some(-1),
                Some(Pick::Stream(id)) => index(id),
                None => None,
            },
            now_playing_queue: item
                .queue
                .iter()
                .map(|placed| InQueue {
                    id: &placed.id,
                    playlist_item_id: &placed.slot,
                })
                .collect(),
        }
    }
}

fn index(id: &str) -> Option<i64> {
    id.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quality::Quality;

    fn wanted<'a>() -> Wanted<'a> {
        Wanted {
            kind: Kind::Video,
            id: "m1",
            media_index: 0,
            part_index: 0,
            source: Some("src"),
            chosen: false,
            quality: Quality::Original,
            file: None,
            start_ms: 61_000,
            tracks_known: true,
            audio: None,
            subtitle: None,
            sidecar: None,
        }
    }

    fn body_lacks(body: &Value, key: &str) -> bool {
        body.get(key).is_none()
    }

    fn source(json: Value) -> MediaSource {
        serde_json::from_value(json).expect("parses")
    }

    #[test]
    fn a_track_is_only_ever_pinned_with_its_version() {
        let body = asking("u", &wanted());
        assert!(body.get("MediaSourceId").is_none(), "{body}");
        assert!(body.get("AudioStreamIndex").is_none(), "{body}");
        assert_eq!(body["StartTimeTicks"], 610_000_000);

        let body = asking(
            "u",
            &Wanted {
                audio: Some("2".into()),
                ..wanted()
            },
        );
        assert_eq!(body["MediaSourceId"], "src");
        assert_eq!(body["AudioStreamIndex"], 2);

        let body = asking(
            "u",
            &Wanted {
                audio: Some("2".into()),
                source: None,
                ..wanted()
            },
        );
        assert!(body.get("AudioStreamIndex").is_none(), "{body}");
    }

    #[test]
    fn no_subtitle_through_a_conversion_pins_no_version() {
        let body = asking(
            "u",
            &Wanted {
                quality: "4 Mbps".parse().unwrap(),
                ..wanted()
            },
        );
        assert_eq!(body["SubtitleStreamIndex"], -1);
        assert!(body.get("MediaSourceId").is_none(), "{body}");

        let burned = asking(
            "u",
            &Wanted {
                quality: "4 Mbps".parse().unwrap(),
                subtitle: Some("3".into()),
                ..wanted()
            },
        );
        assert_eq!(burned["SubtitleStreamIndex"], 3);
        assert_eq!(burned["MediaSourceId"], "src");
        assert!(
            body_lacks(&burned, "AlwaysBurnInSubtitleWhenTranscoding"),
            "the server's own choice, which its answer describes"
        );
    }

    #[test]
    fn a_version_that_was_chosen_is_named_even_without_a_track() {
        let body = asking(
            "u",
            &Wanted {
                chosen: true,
                quality: "4 Mbps".parse().unwrap(),
                ..wanted()
            },
        );
        assert_eq!(body["MediaSourceId"], "src");
        assert_eq!(body["SubtitleStreamIndex"], -1);
    }

    #[test]
    fn the_version_that_plays_as_it_stands_wins_then_the_biggest() {
        let pick = |sources: Value| {
            let sources: Vec<MediaSource> = serde_json::from_value(sources).unwrap();
            chosen(sources).and_then(|s| s.id)
        };
        assert_eq!(
            pick(json!([
                { "Id": "big", "Bitrate": 40_000_000, "TranscodingUrl": "/t" },
                { "Id": "small", "Bitrate": 4_000_000, "SupportsDirectPlay": true },
            ])),
            Some("small".into())
        );
        assert_eq!(
            pick(json!([
                { "Id": "a", "Bitrate": 4_000_000, "SupportsDirectPlay": true },
                { "Id": "b", "Bitrate": 8_000_000, "SupportsDirectPlay": true },
            ])),
            Some("b".into())
        );
        assert_eq!(
            pick(json!([{ "Id": "tv", "SupportsDirectStream": true }])),
            Some("tv".into())
        );
        assert_eq!(pick(json!([{ "Id": "x" }])), None);
    }

    #[test]
    fn a_conversion_is_named_by_what_it_does_to_each_stream() {
        let file = source(json!({
            "Id": "src",
            "MediaStreams": [
                { "Type": "Video", "Index": 0, "Codec": "h264" },
                { "Type": "Audio", "Index": 1, "Codec": "truehd" },
                { "Type": "Audio", "Index": 2, "Codec": "aac" },
            ]
        }));
        let named = |path: &str, audio: Option<&str>| {
            let (video, sound, reasons) = targets(path);
            method(&file, &video, &sound, &reasons, audio)
        };

        assert_eq!(
            named("/v/main.m3u8?VideoCodec=h264&AudioCodec=truehd,aac", None),
            Method::Remux
        );
        assert_eq!(
            named("/v/main.m3u8?VideoCodec=h264&AudioCodec=aac", None),
            Method::DirectStream
        );
        assert_eq!(
            named("/v/main.m3u8?VideoCodec=h264&AudioCodec=aac", Some("2")),
            Method::Remux
        );
        assert_eq!(
            named("/v/main.m3u8?VideoCodec=hevc&AudioCodec=aac", None),
            Method::Transcode
        );
        assert_eq!(
            named(
                "/v/main.m3u8?VideoCodec=h264&AudioCodec=truehd&TranscodeReasons=ContainerBitrateExceedsLimit",
                None
            ),
            Method::Transcode
        );
        let (_, _, reasons) =
            targets("/x?TranscodeReasons=AudioCodecNotSupported%2C%20VideoLevelNotSupported");
        assert_eq!(
            reasons,
            ["AudioCodecNotSupported", "VideoLevelNotSupported"]
        );
    }

    fn somewhere() -> Server {
        Server::new(
            super::super::Http::new("test").unwrap(),
            "https://jf.example".into(),
            "server".into(),
            "user".into(),
            "TOKEN".into(),
        )
    }

    #[test]
    fn a_subtitle_lifted_out_for_a_conversion_is_handed_to_mpv() {
        let converted = |method: &str| {
            source(json!({
                "Id": "src",
                "TranscodingUrl": "/videos/m1/master.m3u8?VideoCodec=h264&AudioCodec=aac",
                "MediaStreams": [
                    { "Type": "Video", "Index": 0, "Codec": "h264" },
                    { "Type": "Audio", "Index": 1, "Codec": "aac" },
                    { "Type": "Subtitle", "Index": 3, "Codec": "subrip",
                      "DeliveryMethod": "External",
                      "DeliveryUrl": "/Videos/m1/src/Subtitles/3/0/Stream.subrip" },
                    { "Type": "Subtitle", "Index": 4, "Codec": "subrip",
                      "DeliveryMethod": method,
                      "DeliveryUrl": "/Videos/m1/src/Subtitles/4/0/Stream.subrip" },
                ]
            }))
        };
        let asked = Wanted {
            quality: "4 Mbps".parse().unwrap(),
            subtitle: Some("4".into()),
            ..wanted()
        };

        let handed = somewhere().settle(&asked, converted("External"));
        assert_eq!(
            handed.sidecar.as_ref().and_then(Sidecar::location),
            Some("https://jf.example/Videos/m1/src/Subtitles/4/0/Stream.subrip"),
            "the one asked for, not the first on offer"
        );

        let burned = somewhere().settle(&asked, converted("Encode"));
        assert!(burned.sidecar.is_none(), "in the picture already");

        let none = somewhere().settle(
            &Wanted {
                subtitle: None,
                ..asked
            },
            converted("External"),
        );
        assert!(none.sidecar.is_none(), "none was asked for");
    }

    #[tokio::test]
    async fn a_local_subtitle_needs_no_download_or_query_key() {
        let media = Url::parse("https://jf.example/movie").unwrap();
        let sub = subtitle(
            "https://jf.example:443/a.srt?ApiKey=token&x=1&api_key=token",
            &media,
        )
        .await
        .unwrap();
        assert_eq!(sub.location(), Some("https://jf.example/a.srt?x=1"));
        assert!(subtitle("not a url", &media).await.is_err());
        assert!(subtitle("file:///a.srt", &media).await.is_err());
    }

    #[test]
    fn a_report_repeats_how_the_file_was_settled() {
        let mut item = Playing::new("m1".into(), "/Items?ids=m1".into());
        item.settled.source = Some("src".into());
        item.settled.play_session = Some("ps".into());
        item.settled.method = Some(Method::Remux);
        let body = serde_json::to_value(Progress::of(
            &item,
            Report {
                state: State::Paused,
                time_ms: 1_500,
                duration_ms: 0,
            },
        ))
        .unwrap();
        assert_eq!(
            body,
            json!({
                "ItemId": "m1", "MediaSourceId": "src", "PlaySessionId": "ps",
                "PositionTicks": 15_000_000, "IsPaused": true, "CanSeek": true,
                "PlayMethod": "Transcode",
            })
        );
    }
}
