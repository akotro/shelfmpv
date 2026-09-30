//! Playing from Jellyfin: asking how, and saying how it went.
//!
//! Where Plex is asked whether a url we built is acceptable, Jellyfin is asked what to play
//! and hands the url back. The one question is `PlaybackInfo`; everything after it is
//! reporting against the play session it answered with.

use std::collections::HashMap;

use anyhow::{bail, Context, Result};
use reqwest::{Method as Verb, Url};
use serde::Serialize;
use serde_json::{json, Map, Value};

use super::client::{join_all, Server, DESCRIBED_FIELDS};
use super::profile;
use super::wire::{self, ticks, MediaSource, PlaybackInfo, QueryResult};
use crate::media::progress::{Playing, Report, State};
use crate::media::{
    Follow, Item, Kind, Marker, Method, Pick, Playable, Queue, Queued, Session, Wanted,
};

/// How far either side of the chosen item a queue reaches. Enough for any season or album,
/// and a bound on what a playlist of thousands costs to open.
const QUEUE_BEFORE: usize = 100;
const QUEUE_LENGTH: usize = 300;
/// How many ids one request names. A few hundred ids overflow the url.
const IDS_PER_REQUEST: usize = 100;

/// Reasons that say the picture itself is being re-encoded even when the codec it comes
/// out as is the one it went in as: a size, a level, a bitrate. Reasons about the codec are
/// left out on purpose. They say why the file could not be played as it stands, not what
/// the converter does with each stream, and the codec it names is the better witness.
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
/// The same, for the sound.
const AUDIO_REASONS: [&str; 6] = [
    "AudioBitrateNotSupported",
    "AudioChannelsNotSupported",
    "AudioSampleRateNotSupported",
    "AudioBitDepthNotSupported",
    "AudioProfileNotSupported",
    "SecondaryAudioNotSupported",
];

impl Server {
    /// Ask how to play something, and be told - or refused.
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
        // A refusal still answers 200, with an empty list and this beside it.
        if let Some(code) = answer.error_code {
            bail!("the server will not play this: {code}");
        }
        let source = chosen(answer.media_sources)
            .with_context(|| format!("the server offered no way to play {}", wanted.id))?;
        let mut playable = self.settle(wanted, source);
        // Nothing is read off the session but its id: ending it is the stopped report's job.
        playable.session = answer.play_session_id.map(|id| Session::new(id, ""));
        Ok(playable)
    }

    /// How to play something queued behind what was chosen.
    ///
    /// The file as it stands needs no asking: its url is known from its id, and asking a
    /// season's worth of times would hold the playlist up for nothing. A conversion is the
    /// server's to set up, so that is asked for as it would be for the first.
    pub async fn follower(&self, wanted: &Wanted<'_>) -> Result<Playable> {
        if wanted.quality.converts() {
            return self.resolve(wanted).await;
        }
        Ok(self.fetched(
            wanted,
            self.static_url(wanted, wanted.source),
            wanted.source,
        ))
    }

    /// What a chosen source is played as.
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
                        .map(|path| format!("{}{path}", self.base));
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

    /// The file as it stands. Named by version when one is known; otherwise the server
    /// serves its first.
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

    /// A url and how mpv is let in at it.
    ///
    /// The token rides in a header mpv sends with everything it opens for this file -
    /// including a subtitle, which on Jellyfin can live on somebody else's server. Rather
    /// than hand that server our token, a file with a subtitle from elsewhere is fetched
    /// with no header at all and the key in our own url instead, where it is only ever sent
    /// back to us.
    fn fetched(&self, wanted: &Wanted<'_>, url: String, source: Option<&str>) -> Playable {
        let sidecar = wanted.sidecar.map(str::to_string);
        let (url, headers) = match sidecar.as_deref().is_some_and(|s| !self.ours(s)) {
            true => (self.keyed(url), Vec::new()),
            false => (url, vec![self.authorization()]),
        };
        Playable {
            url,
            headers: headers
                .into_iter()
                .map(|value| format!("Authorization: {value}"))
                .collect(),
            session: None,
            method: Method::Direct,
            source: source.map(str::to_string),
            sidecar,
            reasons: Vec::new(),
        }
    }

    /// Whether a url is this server's own, by origin - scheme, host and port, a port left
    /// out reading as the scheme's usual one.
    fn ours(&self, url: &str) -> bool {
        match (Url::parse(url), Url::parse(&self.base)) {
            (Ok(url), Ok(base)) => url.origin() == base.origin(),
            _ => false,
        }
    }

    /// One of our own urls carrying the key, for a file mpv fetches with no header. A
    /// conversion's url may already have it; it is not added twice.
    fn keyed(&self, url: String) -> String {
        let Ok(mut parsed) = Url::parse(&url) else {
            return url;
        };
        if parsed
            .query_pairs()
            .any(|(key, _)| key.eq_ignore_ascii_case("ApiKey"))
        {
            return url;
        }
        parsed.query_pairs_mut().append_pair("ApiKey", &self.token);
        parsed.into()
    }

    /// Nothing to end: the stopped report is what makes the server stop converting.
    pub async fn stop(&self, _session: &Session) -> Result<()> {
        Ok(())
    }

    /// End a conversion no stopped report will be sent for. The server files conversions
    /// by the device and the play session they were asked for under.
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

    /// Tell the server how a play is going. One route per kind of news, each with a body.
    ///
    /// A pause is not an event of its own but a report that says so; nor does a report
    /// move the resume point anywhere but on the server, which does not tell anyone else
    /// until the play stops.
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

    /// The stretches of a file somebody marked. Kept apart from the item on Jellyfin, so
    /// asked for on their own.
    pub async fn markers(&self, id: &str) -> Result<Vec<Marker>> {
        let path = format!("/MediaSegments/{id}");
        let answer: wire::Segments = Self::read(self.get(&path), &path).await?;
        Ok(answer
            .items
            .into_iter()
            .filter_map(wire::Segment::marker)
            .collect())
    }

    /// What to play after the chosen item, the item itself among it and in place.
    ///
    /// Jellyfin keeps no queue, so this is ours: the order is asked for as bare ids, which
    /// costs the server nothing, and only a window around the chosen item is then asked for
    /// in full. A playlist is taken in its own order, never sorted, and so is a list a
    /// controller sent.
    pub async fn queue(&self, follow: &Follow, id: &str) -> Result<Queued> {
        let order = self.order(follow).await?;
        // A controller's list says where in it the item is, which matters once the list
        // holds the item twice.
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

        // `ids=` answers in an order of its own, so the order is put back from the list;
        // a playlist can hold the same thing twice, so each place gets a copy. A slot is
        // named by its place in the window, which is what a gap left by something the
        // server no longer has must not shift.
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

    /// The ids of what is queued, in order, and nothing else about them.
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
            // Already the order, and nothing to ask.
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

    /// Items by id, described well enough to play, in whatever order the server likes.
    async fn described(&self, ids: &str) -> Result<Vec<Item>> {
        let request = self
            .listing_request("/Items", DESCRIBED_FIELDS, None)
            .query(&[("ids", ids)]);
        let answer: QueryResult = Self::read(request, "/Items").await?;
        Ok(answer.page().items)
    }
}

/// The body of `PlaybackInfo`.
///
/// A track is pinned only together with the version it is a track of: an index without
/// the version is ignored without a word, and the server plays its default instead. And a
/// version is pinned only when a track is, since naming one otherwise throws away the
/// server's choice between them for nothing.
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
    if let (Some(source), true) = (wanted.source, audio.is_some() || subtitle.is_some()) {
        body.insert("MediaSourceId".into(), json!(source));
        if let Some(audio) = audio {
            body.insert("AudioStreamIndex".into(), json!(audio));
        }
        // The converted stream carries no subtitle tracks for mpv to show, so the server
        // keeps one through a conversion its own way, and says which in its answer: text
        // lifted out as a file of its own, a picture burned in. It will burn text in too
        // if asked to always burn, but only where it re-encodes the picture, which is
        // not known until the conversion starts - so the answer would still say "a file",
        // and mpv would show both.
        if let Some(subtitle) = subtitle {
            body.insert("SubtitleStreamIndex".into(), json!(subtitle));
        }
    } else if wanted.tracks_known && wanted.subtitle.is_none() && wanted.quality.converts() {
        // "No subtitle" is true of every version, so it pins none.
        body.insert("SubtitleStreamIndex".into(), json!(-1));
    }
    Value::Object(body)
}

/// The subtitle a conversion was asked to keep, where the server lifted it out of the file
/// rather than burning it in: the path to fetch it at.
///
/// Only a subtitle inside the file gets here, so the path is always one of the server's
/// own - one given whole is some other server's, and is not fetched with our token.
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

/// Which version to play: the best one the server will send as it stands, and failing that
/// the best one at all. By weight, starting from nothing, so that a source that says neither
/// how it plays nor how big it is - live television - still wins when it is the only one.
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

/// The codecs a conversion comes out as, and why it is one, from its url - which is the
/// only place the server says either.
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

/// What a conversion does to each stream, which is what the server would call it.
///
/// The server decided and says only what it will send, so this compares that against what
/// the file has. A reason about a stream outranks the codec comparison: a same-codec
/// re-encode names the codec it started with and would otherwise read as a copy.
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
        // No stream of a kind is not a stream being re-encoded.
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

/// `PlaybackProgressInfo`, which also serves as the start and stop bodies: each of those
/// reads the fields it knows and ignores the rest.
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
    /// The tracks on, which is also how the server learns what to start the viewer on
    /// next time: it keeps the last of these it heard, where the viewer has it remember
    /// their choices, and offers it back as the default.
    #[serde(skip_serializing_if = "Option::is_none")]
    audio_stream_index: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    subtitle_stream_index: Option<i64>,
    /// What is up next, and where this play sits in it. Jellyfin 12 only takes this from
    /// the report that ends a play, so no controller sees it while the play is going;
    /// sent with every report regardless, since it is the one place a queue can be told
    /// and a play can end without a report of its own.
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
            // Jellyfin's three words, which are coarser than what the screen is told: any
            // conversion at all is a transcode to the dashboard.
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

/// A stream's index, which is its id here.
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

    /// An index means nothing without the version it indexes into, and the server says so
    /// by ignoring it.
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

        // Without a version to pin, the track is not sent at all rather than sent alone.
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

    /// Turning subtitles off is the same for every version, so it pins none.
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
        // Live television says nothing about itself and still has to play.
        assert_eq!(
            pick(json!([{ "Id": "tv", "SupportsDirectStream": true }])),
            Some("tv".into())
        );
        // Offered but not playable any way at all.
        assert_eq!(pick(json!([{ "Id": "x" }])), None);
    }

    /// What each stream of a conversion becomes, measured against a live server.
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
        // The chosen track is the one compared, not the first.
        assert_eq!(
            named("/v/main.m3u8?VideoCodec=h264&AudioCodec=aac", Some("2")),
            Method::Remux
        );
        assert_eq!(
            named("/v/main.m3u8?VideoCodec=hevc&AudioCodec=aac", None),
            Method::Transcode
        );
        // Same codec out, but re-encoded to fit: the reason says so.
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

    /// A text subtitle kept through a conversion comes back as a file of its own - which
    /// mpv then has to be given, or the conversion plays with none. One the server burns
    /// in says so. Measured against a live 12.1 server.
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
            handed.sidecar.as_deref(),
            Some("https://jf.example/Videos/m1/src/Subtitles/4/0/Stream.subrip"),
            "the one asked for, not the first on offer"
        );

        let burned = somewhere().settle(&asked, converted("Encode"));
        assert_eq!(burned.sidecar, None, "in the picture already");

        let none = somewhere().settle(
            &Wanted {
                subtitle: None,
                ..asked
            },
            converted("External"),
        );
        assert_eq!(none.sidecar, None, "none was asked for");
    }

    /// When the token can travel in a header, and where it goes when it cannot.
    #[test]
    fn a_subtitle_from_elsewhere_keeps_our_token_out_of_the_header() {
        let server = somewhere();
        let url = "https://jf.example/Videos/m1/stream?static=true".to_string();
        let cases = [
            // (sidecar, header sent, key in url)
            (None, true, false),
            (
                Some("https://jf.example/Videos/m1/src/Subtitles/3/0/Stream.srt"),
                true,
                false,
            ),
            // The usual port written out is still us.
            (
                Some("https://jf.example:443/Videos/m1/Subtitles/3/0/Stream.srt"),
                true,
                false,
            ),
            (Some("http://jf.example/subs.srt"), false, true),
            (Some("https://subs.example/one.srt"), false, true),
            (Some("https://jf.example:8920/one.srt"), false, true),
        ];
        for (sidecar, header, keyed) in cases {
            let playable = server.fetched(
                &Wanted {
                    sidecar,
                    ..wanted()
                },
                url.clone(),
                Some("src"),
            );
            assert_eq!(!playable.headers.is_empty(), header, "{sidecar:?}");
            assert_eq!(playable.url.contains("ApiKey=TOKEN"), keyed, "{sidecar:?}");
            // Refused means cleared, not left to whatever the last file set.
            if !header {
                assert!(playable.headers.is_empty());
            }
        }
    }

    #[test]
    fn a_url_that_already_carries_the_key_is_not_given_it_twice() {
        let server = somewhere();
        let url = "https://jf.example/v/main.m3u8?ApiKey=TOKEN&x=1".to_string();
        assert_eq!(server.keyed(url.clone()), url);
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
