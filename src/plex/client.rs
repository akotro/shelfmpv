use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT};
use reqwest::{Method, RequestBuilder};
use serde::Deserialize;

use super::models::{Envelope, MediaContainer};
use crate::quality::Quality;

pub const PLEX_TV: &str = "https://plex.tv";
pub const PRODUCT: &str = "plexmpv";

/// Intro and credit markers are left out unless asked for. Undocumented, and honoured
/// only on `/library/metadata/{ids}` - the same parameter on `/children` is ignored
/// silently, which is why markers cannot be collected while loading a season.
const MARKERS: &str = "?includeMarkers=1";

/// Where every playlist is listed. This is the server's own key for the "see all"
/// behind its Recent Playlists shelf, rather than a path of our choosing, so home
/// reaches playlists the same way the shelf would have.
pub const PLAYLISTS: &str =
    "/playlists/all?type=15&sort=lastViewedAt:desc&playlistType=video,audio";

/// Everything playing on the server. Doubles as the key on home's way in to it, the way
/// `PLAYLISTS` does, so that one path names the list wherever it is reached from.
pub const SESSIONS: &str = "/status/sessions";

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// A LAN address either answers at once or is not there at all, so waiting the full probe
/// timeout on one only delays reaching the remote address that does work.
const LOCAL_PROBE_TIMEOUT: Duration = Duration::from_millis(500);
/// Deliberately shorter than a fresh probe: if a remembered address has gone away,
/// rediscovering costs about a second, so waiting longer than that to find out is worse
/// than just asking plex.tv again.
const CACHED_TIMEOUT: Duration = Duration::from_millis(1500);
/// How much of a play queue to ask for. Creating one answers with a window onto it rather
/// than all of it, and nothing we queue is remotely near this long.
const QUEUE_WINDOW: i64 = 500;
/// Which client profile a playback decision is asked for.
///
/// Plex only answers for profiles it knows, and a request naming one it does not know is
/// turned away with a bare `400` carrying no explanation at all - so our own product name
/// cannot be used here, however honest it would be. `Generic` is the profile that claims
/// the least, which suits a player whose real abilities are mpv's rather than a profile's.
const PROFILE: &str = "Generic";
/// Which profile a conversion is asked for.
///
/// `Generic` cannot be used: claiming nothing means the server has nothing to convert to,
/// and it answers `2000 neither direct play nor direct stream`. Every real profile name
/// converts, but they do not agree on what to: `Chrome` and `Roku` both downmix 7.1 to
/// stereo mp3, while this one keeps six channels and asks for aac. mpv plays either, so
/// the one that throws less away wins.
const CONVERTING_PROFILE: &str = "Plex Home Theater";
/// Plex's verdict for "this file can be opened exactly as it is".
const DIRECT_PLAY_OK: i64 = 1000;
/// And for "not as it is, but I will convert it".
const CONVERSION_OK: i64 = 1001;
/// How long a segment of the converted stream is asked to be. The server decides in the
/// end; this only has to be a duration mpv is happy to buffer.
const SEGMENT_SECS: i64 = 3;

/// Shared HTTP client carrying the Plex identity headers on every request.
#[derive(Debug, Clone)]
pub struct Http {
    client: reqwest::Client,
    plex_tv: String,
}

impl Http {
    pub fn new(client_id: &str) -> Result<Self> {
        let device_name = gethostname::gethostname().to_string_lossy().into_owned();

        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        headers.insert("X-Plex-Product", HeaderValue::from_static(PRODUCT));
        headers.insert(
            "X-Plex-Version",
            HeaderValue::from_static(env!("CARGO_PKG_VERSION")),
        );
        headers.insert(
            "X-Plex-Client-Identifier",
            HeaderValue::from_str(client_id)?,
        );
        headers.insert(
            "X-Plex-Platform",
            HeaderValue::from_static(std::env::consts::OS),
        );
        headers.insert(
            "X-Plex-Device",
            HeaderValue::from_static(std::env::consts::OS),
        );
        headers.insert("X-Plex-Device-Name", HeaderValue::from_str(&device_name)?);
        headers.insert(
            "X-Plex-Provides",
            HeaderValue::from_static("controller,player"),
        );

        let client = reqwest::Client::builder()
            .default_headers(headers)
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .build()?;

        Ok(Self {
            client,
            // Overridable so tests can point the account API at a local stub.
            plex_tv: std::env::var("PLEXMPV_PLEX_TV").unwrap_or_else(|_| PLEX_TV.to_string()),
        })
    }

    /// Point the account API somewhere else. Tests use this to aim at a local stub.
    pub fn with_plex_tv(mut self, base: impl Into<String>) -> Self {
        self.plex_tv = base.into();
        self
    }

    pub fn plex_tv(&self) -> &str {
        &self.plex_tv
    }

    pub fn request(&self, method: Method, url: &str) -> RequestBuilder {
        self.client.request(method, url)
    }

    pub fn get(&self, url: &str) -> RequestBuilder {
        self.client.get(url)
    }

    /// Every server this account can reach, as reported by plex.tv.
    pub async fn resources(&self, token: &str) -> Result<Vec<Resource>> {
        let resources: Vec<Resource> = self
            .get(&format!("{}/api/v2/resources", self.plex_tv))
            .query(&[("includeHttps", "1"), ("includeRelay", "1")])
            .header("X-Plex-Token", token)
            .send()
            .await
            .context("requesting plex.tv resources")?
            .error_for_status()?
            .json()
            .await
            .context("parsing plex.tv resources")?;

        Ok(resources
            .into_iter()
            .filter(|r| r.provides.split(',').any(|p| p == "server"))
            .collect())
    }

    /// Try each connection in preference order and keep the first that answers.
    /// Is a remembered address still answering for this token?
    /// What the server says it is, or `None` if it did not answer. This doubles as the
    /// reachability check because `/identity` is the cheapest thing a server will answer,
    /// and reading the body rather than discarding it is what tells us the machine
    /// identifier a play queue has to be addressed to.
    pub async fn identify(&self, base: &str, token: &str) -> Option<MediaContainer> {
        let response = self
            .get(&format!("{base}/identity"))
            .header("X-Plex-Token", token)
            .timeout(CACHED_TIMEOUT)
            .send()
            .await
            .ok()?;
        // A body we cannot read is still an answer; see `identity`.
        if !response.status().is_success() {
            return None;
        }
        identity(&response.text().await.ok()?)
    }

    pub async fn connect(&self, resource: &Resource) -> Result<Server> {
        let token = resource
            .access_token
            .clone()
            .context("server resource has no accessToken")?;

        // The uri breaks ties so that equally good addresses are always tried in the same
        // order: plex.tv does not promise one, and a winner that moved between runs would
        // have the cache rewritten each time for no gain.
        let mut connections: Vec<&Connection> = resource.connections.iter().collect();
        connections.sort_by(|a, b| a.rank().cmp(&b.rank()).then(a.uri.cmp(&b.uri)));

        if connections.is_empty() {
            bail!("server '{}' advertises no connections", resource.name);
        }

        // Every candidate is probed at once, but the answers are read back in rank order,
        // so a slow local address still beats a quick relay. Racing them would take
        // whichever replied first, which is the wrong question.
        let mut probes = Vec::with_capacity(connections.len());
        for connection in connections {
            let base = connection.uri.trim_end_matches('/').to_string();
            let patience = if connection.local {
                LOCAL_PROBE_TIMEOUT
            } else {
                PROBE_TIMEOUT
            };
            let http = self.clone();
            let token = token.clone();

            probes.push(tokio::spawn(async move {
                tracing::debug!(uri = %base, "probing connection");
                let probe = http
                    .get(&format!("{base}/identity"))
                    .header("X-Plex-Token", &token)
                    .timeout(patience)
                    .send()
                    .await;

                match probe {
                    Ok(response) if response.status().is_success() => {
                        let machine = response.text().await.ok().and_then(|body| {
                            identity(&body).and_then(|container| container.machine_identifier)
                        });
                        Ok((base, machine))
                    }
                    Ok(response) => Err(anyhow!("{base} returned HTTP {}", response.status())),
                    Err(e) => Err(anyhow!("{base}: {e}")),
                }
            }));
        }

        let mut last_error = None;
        for index in 0..probes.len() {
            let settled = (&mut probes[index]).await;
            match settled {
                Ok(Ok((base, machine))) => {
                    for outstanding in &probes[index + 1..] {
                        outstanding.abort();
                    }
                    tracing::debug!(uri = %base, "connected");
                    return Ok(Server::new(self.clone(), base, token, machine));
                }
                Ok(Err(e)) => last_error = Some(e),
                Err(e) => last_error = Some(anyhow!("probe did not run: {e}")),
            }
        }

        Err(last_error
            .unwrap_or_else(|| anyhow!("no usable connection"))
            .context(format!("could not reach server '{}'", resource.name)))
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Resource {
    pub name: String,
    pub client_identifier: String,
    pub provides: String,
    /// Per-server token. Server requests must use this, not the account token.
    pub access_token: Option<String>,
    #[serde(default)]
    pub owned: bool,
    #[serde(default)]
    pub connections: Vec<Connection>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Connection {
    pub uri: String,
    pub protocol: String,
    #[serde(default)]
    pub local: bool,
    #[serde(default)]
    pub relay: bool,
    #[serde(default, rename = "IPv6")]
    pub ipv6: bool,
}

impl Connection {
    /// Sort key implementing local -> remote -> relay, https before http, v4 before v6.
    fn rank(&self) -> (u8, u8, u8) {
        let location = match (self.local, self.relay) {
            (_, true) => 2,
            (true, _) => 0,
            _ => 1,
        };
        let scheme = if self.protocol == "https" { 0 } else { 1 };
        let ip = if self.ipv6 { 1 } else { 0 };
        (location, scheme, ip)
    }
}

/// Read a `MediaContainer` out of whatever the request answers with.
async fn read(request: RequestBuilder, verb: &str, path: &str) -> Result<MediaContainer> {
    let body = request
        .send()
        .await
        .with_context(|| format!("{verb} {path}"))?
        .error_for_status()?
        .text()
        .await?;

    let envelope: Envelope = serde_json::from_str(&body)
        .with_context(|| format!("parsing MediaContainer from {path}"))?;
    Ok(envelope.media_container)
}

/// Percent-encode a query parameter value. The play queue URI is itself a URL, so it has
/// to survive being carried inside one.
fn encode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

/// What kind of thing a play queue holds. Plex wants this stated up front rather than
/// inferring it from the item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Queue {
    Audio,
    Video,
}

impl Queue {
    fn as_str(self) -> &'static str {
        match self {
            Queue::Audio => "audio",
            Queue::Video => "video",
        }
    }
}

/// What the server made of opening a file as it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
/// Which file is wanted and how much of it, as both questions about a file need told.
///
/// An item can hold more than one version of the same thing and a version more than one
/// file, and Plex names them by position, so a question about "this item" is not specific
/// enough to answer. The quality rides along because whether a file can be played and how
/// it should be sent are the same question asked of the same file.
pub struct Wanted<'a> {
    /// `video` or `music`, in Plex's narrower vocabulary.
    pub kind: &'a str,
    pub rating_key: &'a str,
    pub media_index: usize,
    pub part_index: usize,
    pub quality: Quality,
    /// A subtitle to burn into the picture, where one is wanted and mpv cannot lay it over
    /// the top itself. Only ever a stream of the file being converted.
    pub subtitle: Option<String>,
}

impl Wanted<'_> {
    /// What both calls name the item by.
    fn path(&self) -> String {
        encode(&format!("/library/metadata/{}", self.rating_key))
    }

    /// The part of the query the two calls agree on: which file, at what ceiling, with
    /// what burned into it.
    fn query(&self) -> String {
        let mut query = format!(
            "path={}&mediaIndex={}&partIndex={}",
            self.path(),
            self.media_index,
            self.part_index
        );
        match self.quality.rung() {
            // Asking for the file itself is asking for no conversion at all, which is a
            // different question from asking for a very high ceiling.
            None => query.push_str("&directPlay=1"),
            Some(rung) => {
                query.push_str(&format!(
                    "&directPlay=0&directStream=1&protocol=hls&fastSeek=1&maxVideoBitrate={}&videoResolution={}",
                    rung.kbps, rung.resolution
                ));
                // Only a conversion has anywhere to put a subtitle. Left off the
                // direct-play question, which is not this feature's to change.
                match &self.subtitle {
                    Some(id) => query.push_str(&format!("&subtitles=burn&subtitleStreamID={id}")),
                    None => query.push_str("&subtitles=none"),
                }
            }
        }
        query
    }

    /// Which profile to ask as. The two are not interchangeable: the one that claims
    /// nothing cannot convert, and the ones that can convert claim limits mpv does not
    /// have, so each is only right for its own question.
    fn profile(&self) -> &'static str {
        match self.quality.converts() {
            true => CONVERTING_PROFILE,
            false => PROFILE,
        }
    }
}

pub struct Decision {
    code: Option<i64>,
    text: Option<String>,
}

impl Decision {
    /// Asking with `hasMDE` moves the verdict into the `mde` pair. The `general` pair is
    /// what arrives when the server answered the profile's question rather than ours.
    fn of(container: &MediaContainer) -> Self {
        Self {
            code: container
                .mde_decision_code
                .or(container.general_decision_code),
            text: container
                .mde_decision_text
                .clone()
                .or_else(|| container.general_decision_text.clone()),
        }
    }

    /// Whether to go ahead.
    ///
    /// A server that gave no verdict is taken to be raising no objection. Asking exists to
    /// explain a refusal that would otherwise arrive as mpv dying a moment later; it must
    /// not become a new way for playback to fail, so silence means yes.
    ///
    /// What counts as yes depends on what was asked. Where the file is wanted untouched,
    /// only "it plays as it is" will do. Where a ceiling was named, a conversion is the
    /// point - and so is being told none is needed, which is what a file already under the
    /// ceiling gets.
    pub fn allows(&self, quality: &Quality) -> bool {
        self.code.is_none_or(|code| {
            code == DIRECT_PLAY_OK || (quality.converts() && code == CONVERSION_OK)
        })
    }

    /// Why not, in the server's own words wherever it gave any.
    pub fn refusal(&self) -> String {
        match (&self.text, self.code) {
            (Some(text), _) => text.clone(),
            (None, Some(code)) => format!("the server would not play this (code {code})"),
            (None, None) => "the server would not play this".to_string(),
        }
    }
}

/// `/identity` answers with the usual envelope. A body that cannot be read still came
/// from a server that answered, so this keeps the failure to "nothing to say" rather than
/// letting it mean "not there".
fn identity(body: &str) -> Option<MediaContainer> {
    match serde_json::from_str::<Envelope>(body) {
        Ok(envelope) => Some(envelope.media_container),
        Err(e) => {
            tracing::debug!("a server answered /identity with something unreadable: {e}");
            Some(MediaContainer::default())
        }
    }
}

/// A reachable Plex Media Server, bound to the token that server accepts.
#[derive(Debug, Clone)]
pub struct Server {
    http: Http,
    pub base: String,
    token: String,
    /// What the server calls itself, learned from `/identity` while connecting. Only
    /// play queues need it, and only they suffer when it is missing.
    machine_id: Option<String>,
}

/// Slice of a paginated container, sent via `X-Plex-Container-*` request headers.
#[derive(Debug, Clone, Copy)]
pub struct Page {
    pub start: i64,
    pub size: i64,
}

impl Server {
    pub fn new(http: Http, base: String, token: String, machine_id: Option<String>) -> Self {
        Self {
            http,
            base,
            token,
            machine_id,
        }
    }

    pub fn http(&self) -> &Http {
        &self.http
    }

    pub fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.http
            .request(method, &format!("{}{}", self.base, path))
            .header("X-Plex-Token", &self.token)
    }

    pub fn get(&self, path: &str) -> RequestBuilder {
        self.request(Method::GET, path)
    }

    pub async fn container(&self, path: &str, page: Option<Page>) -> Result<MediaContainer> {
        let mut request = self.get(path);
        if let Some(page) = page {
            request = request
                .header("X-Plex-Container-Start", page.start)
                .header("X-Plex-Container-Size", page.size);
        }

        read(request, "GET", path).await
    }

    /// The same as `container`, for the endpoints that are not a GET.
    async fn send(&self, method: Method, path: &str) -> Result<MediaContainer> {
        let verb = method.to_string();
        read(self.request(method, path), &verb, path).await
    }

    pub async fn raw(&self, path: &str) -> Result<serde_json::Value> {
        Ok(self
            .get(path)
            .send()
            .await
            .with_context(|| format!("GET {path}"))?
            .error_for_status()?
            .json()
            .await?)
    }

    pub async fn sections(&self) -> Result<MediaContainer> {
        self.container("/library/sections/all", None).await
    }

    pub async fn section_items(&self, section: &str, page: Page) -> Result<MediaContainer> {
        self.container(&format!("/library/sections/{section}/all"), Some(page))
            .await
    }

    /// The orderings a section offers. Each one names its key and which way round it is
    /// normally wanted, and the set differs by library type: films can sort by resolution,
    /// music by play count.
    pub async fn sorts(&self, section: &str) -> Result<MediaContainer> {
        self.container(&format!("/library/sections/{section}/sorts"), None)
            .await
    }

    /// What a section can be narrowed by. A facet names the parameter it sets and, unless
    /// it is a plain yes-or-no, where its possible values are listed.
    pub async fn filters(&self, section: &str) -> Result<MediaContainer> {
        self.container(&format!("/library/sections/{section}/filters"), None)
            .await
    }

    /// The letters a section's titles start with. Each one is a path segment rather than
    /// a query parameter: the items behind `A` live at `.../firstCharacter/A`.
    pub async fn letters(&self, section: &str) -> Result<MediaContainer> {
        self.container(&format!("/library/sections/{section}/firstCharacter"), None)
            .await
    }

    /// Hand the server an item and let it work out what follows: the rest of the season,
    /// then the next one, or the rest of the album. `continuous` is what turns a single
    /// episode into a queue that runs on past the finale.
    ///
    /// Three different mistakes here are answered with `200` and an empty queue rather
    /// than an error - a missing machine identifier, a wrong one, and a bare
    /// `/library/metadata/...` in place of the `server://` URI - so an empty result is
    /// treated as the failure it is.
    pub async fn create_queue(&self, kind: Queue, rating_key: &str) -> Result<MediaContainer> {
        let machine = self
            .machine_id
            .as_deref()
            .context("this server never said what it is called, so it cannot be queued from")?;

        let uri =
            format!("server://{machine}/com.plexapp.plugins.library/library/metadata/{rating_key}");
        let path = format!(
            "/playQueues?type={}&continuous=1&includeMarkers=1&uri={}",
            kind.as_str(),
            encode(&uri),
        );

        self.queue(&path, rating_key).await
    }

    /// Queue a playlist rather than the item's own surroundings. A track picked out of a
    /// mix is followed by the mix, not by its album, so the playlist has to be named.
    ///
    /// `key` says where in the playlist to start; without it the server begins at the top
    /// whatever was chosen. `type` is the one parameter that cannot be left out - the
    /// server answers `400` rather than guessing it from the playlist.
    pub async fn create_playlist_queue(
        &self,
        kind: Queue,
        playlist: &str,
        rating_key: &str,
    ) -> Result<MediaContainer> {
        let path = format!(
            "/playQueues?type={}&playlistID={playlist}&key={}&includeMarkers=1",
            kind.as_str(),
            encode(&format!("/library/metadata/{rating_key}")),
        );

        self.queue(&path, rating_key).await
    }

    async fn queue(&self, path: &str, rating_key: &str) -> Result<MediaContainer> {
        let container = self.send(Method::POST, path).await?;
        if container.metadata.is_empty() {
            bail!("the server built an empty play queue for {rating_key}");
        }
        Ok(container)
    }

    /// Ask whether a file can be opened as it stands, before opening it.
    ///
    /// `hasMDE` is what makes the answer worth having. Without it the server judges the
    /// file against the client profile, and mpv plays a great deal that no profile admits
    /// to: a 4K HEVC mkv comes back as "no direct play video profile exists" even though
    /// it plays perfectly. With it, and with the version named exactly, the question
    /// becomes the one actually being asked - can this file be served as it is.
    pub async fn decide(&self, wanted: &Wanted<'_>) -> Result<Decision> {
        let path = format!(
            "/{}/:/transcode/universal/decision?hasMDE=1&{}",
            wanted.kind,
            wanted.query()
        );

        let request = self
            .get(&path)
            .header("X-Plex-Client-Profile-Name", wanted.profile());
        let container = read(request, "GET", &path).await?;
        Ok(Decision::of(&container))
    }

    /// Where to point mpv for a converted stream, and the name the session will go by.
    ///
    /// Naming the session ourselves is what makes it ours to end: the server takes the
    /// name from the request rather than inventing one, so it can be stopped later without
    /// having to find it again.
    ///
    /// Building this does not start anything. The server registers the session when mpv
    /// fetches this url and only begins converting when mpv asks for the playlist behind
    /// it, so a queue of these costs nothing until mpv reaches each one.
    pub fn transcode_url(&self, wanted: &Wanted<'_>, session: &str) -> String {
        format!(
            "{}/{}/:/transcode/universal/start.m3u8?session={}&offset=0&\
             segmentDuration={SEGMENT_SECS}&{}",
            self.base,
            wanted.kind,
            encode(session),
            wanted.query(),
        )
    }

    /// End a conversion. Nothing else tidies up after us: a session left alone holds an
    /// encoder open on the server until it times out on its own.
    ///
    /// A session mpv never reached was never registered, so stopping one is a no-op rather
    /// than an error, which is what makes stopping all of them at the end safe.
    pub async fn stop_transcode(&self, kind: &str, session: &str) -> Result<()> {
        let path = format!(
            "/{kind}/:/transcode/universal/stop?session={}",
            encode(session)
        );
        let response = self.get(&path).send().await?;
        response.error_for_status()?;
        Ok(())
    }

    /// The header mpv has to send for itself. It fetches the playlist and every segment,
    /// and the server answers those as whatever profile the request claims to be, so the
    /// claim has to travel with mpv rather than only with our own decision call.
    pub fn profile_header(&self) -> String {
        format!("X-Plex-Client-Profile-Name: {CONVERTING_PROFILE}")
    }

    /// Read a queue back in full. Creating one only answers with a window onto it - 21 of
    /// 24 episodes, in the case that prompted this - and `window` is the only lever that
    /// widens it. The container headers that page every other endpoint are ignored here.
    pub async fn play_queue(&self, id: i64) -> Result<MediaContainer> {
        self.send(
            Method::GET,
            &format!("/playQueues/{id}?window={QUEUE_WINDOW}&includeMarkers=1"),
        )
        .await
    }

    /// The shelves the web UI shows on a library's landing page. Each hub arrives with
    /// its items inline, so this is one request for the whole top of the screen.
    pub async fn section_hubs(&self, section: &str) -> Result<MediaContainer> {
        self.container(&format!("/hubs/sections/{section}"), None)
            .await
    }

    pub async fn metadata(&self, rating_key: &str) -> Result<MediaContainer> {
        self.container(&format!("/library/metadata/{rating_key}{MARKERS}"), None)
            .await
    }

    /// Plex takes a comma-separated list here, so a whole season's worth of detail costs
    /// one request rather than one per episode.
    pub async fn metadata_many(&self, rating_keys: &[&str]) -> Result<MediaContainer> {
        self.container(
            &format!("/library/metadata/{}{MARKERS}", rating_keys.join(",")),
            None,
        )
        .await
    }

    /// Seasons of a show, or episodes of a season. Plex does not describe this path,
    /// and the documented `/allLeaves` is not the same call: on a show it flattens the
    /// seasons away into every episode, and on a season it answers with nothing at all.
    pub async fn children(&self, rating_key: &str) -> Result<MediaContainer> {
        self.container(&format!("/library/metadata/{rating_key}/children"), None)
            .await
    }

    /// What is on a playlist. `/library/metadata/{id}/children` does not answer for a
    /// playlist, so this is its own route rather than a case of the one above.
    pub async fn playlist(&self, id: &str, page: Option<Page>) -> Result<MediaContainer> {
        self.container(&format!("/playlists/{id}/items"), page)
            .await
    }

    /// The same call, asked to include the `Stream` records it otherwise leaves out. Worth
    /// the extra payload only for a handful of children at a time - which is what an album
    /// is, and why it is not how whole pages of a library are fetched.
    pub async fn children_described(&self, rating_key: &str) -> Result<MediaContainer> {
        self.container(
            &format!("/library/metadata/{rating_key}/children?includeElements=Stream"),
            None,
        )
        .await
    }

    /// Everything playing on the server right now, ours included. The whole list arrives
    /// at once - there is no paged form and nothing to page, since a server runs a handful
    /// of sessions at most.
    pub async fn sessions(&self) -> Result<MediaContainer> {
        self.container(SESSIONS, None).await
    }

    /// The documented path answers with the hub rather than its contents. The hub's own
    /// `key` points one level down at `/hubs/continueWatching/items`, which is the list
    /// on its own but is not described anywhere, so we take the documented route and
    /// unwrap it here.
    pub async fn continue_watching(&self) -> Result<MediaContainer> {
        let mut container = self.container("/hubs/continueWatching", None).await?;
        if let Some(hub) = container.hub.drain(..).next() {
            container.metadata = hub.metadata;
        }
        Ok(container)
    }

    /// Everything added lately, across every section at once. Plex describes no such
    /// call: per-section `/library/sections/{id}/all?sort=addedAt:desc` answers with one
    /// kind at a time, counts the whole section rather than the recent part of it, and
    /// names a show where this names the season that arrived.
    pub async fn recently_added(&self, page: Page) -> Result<MediaContainer> {
        self.container("/library/recentlyAdded", Some(page)).await
    }

    /// The shelves the server thinks belong on a home screen, in the order it wants them.
    ///
    /// Each shelf arrives with its first few items already inline, so this is one request
    /// for the whole of home rather than one per shelf, and each carries the query its
    /// items were taken from - which is what opening a heading follows.
    ///
    /// Continue Watching is the exception: it is named here but arrives empty, with no
    /// items and nothing behind its key, so its contents come from `continue_watching`.
    pub async fn promoted(&self, count: i64) -> Result<MediaContainer> {
        self.container(&format!("/hubs/promoted?count={count}"), None)
            .await
    }

    pub async fn search(&self, query: &str) -> Result<MediaContainer> {
        let path = format!(
            "/hubs/search?query={}&limit=30",
            url::form_urlencoded::byte_serialize(query.as_bytes()).collect::<String>()
        );
        self.container(&path, None).await
    }

    /// Artwork, scaled by the server so we transfer a poster rather than a still frame.
    /// `art` is a `thumb`/`art` path out of a `Metadata`.
    pub async fn photo(&self, art: &str, width: u32, height: u32) -> Result<Vec<u8>> {
        let path = format!(
            "/photo/:/transcode?width={width}&height={height}&minSize=1&upscale=1&url={}",
            url::form_urlencoded::byte_serialize(art.as_bytes()).collect::<String>()
        );
        let bytes = self
            .get(&path)
            .send()
            .await
            .with_context(|| format!("GET {path}"))?
            .error_for_status()?
            .bytes()
            .await?;
        Ok(bytes.to_vec())
    }

    /// Direct play URL for a `Part.key`, ready to hand to mpv.
    /// Remember a track choice against the file, so every other Plex client opens on it
    /// too. `allParts` covers multi-part files, which is what the Plex apps send.
    pub async fn select_streams(
        &self,
        part_id: &str,
        audio_stream_id: Option<&str>,
        subtitle_stream_id: Option<&str>,
    ) -> Result<()> {
        let mut query = vec![("allParts", "1")];
        query.extend(audio_stream_id.map(|id| ("audioStreamID", id)));
        query.extend(subtitle_stream_id.map(|id| ("subtitleStreamID", id)));
        tracing::debug!(part_id, ?query, "select streams");

        self.request(Method::PUT, &format!("/library/parts/{part_id}"))
            .query(&query)
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    pub fn part_url(&self, part_key: &str) -> String {
        format!("{}{}", self.base, part_key)
    }

    /// The token travels as a header rather than in the url, so it stays out of mpv's
    /// playlist menu, its window title and its log.
    pub fn auth_header(&self) -> String {
        format!("X-Plex-Token: {}", self.token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{header, method, path, query_param, query_param_is_missing};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// A question about one file, which is what both halves of a decision need told.
    fn asking<'a>(
        kind: &'a str,
        rating_key: &'a str,
        media_index: usize,
        part_index: usize,
        quality: Quality,
    ) -> Wanted<'a> {
        Wanted {
            kind,
            rating_key,
            media_index,
            part_index,
            quality,
            subtitle: None,
        }
    }

    /// A server with a base that is known without anything being started, for the calls
    /// that build a url rather than send one.
    fn somewhere() -> Server {
        Server::new(
            Http::new("plexmpv-test").expect("client"),
            "http://server:32400".into(),
            "token".into(),
            Some("test-machine".into()),
        )
    }

    fn against(plex: &MockServer) -> Server {
        Server::new(
            Http::new("plexmpv-test").expect("client"),
            plex.uri(),
            "token".into(),
            Some("test-machine".into()),
        )
    }

    fn verdict(body: serde_json::Value) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(body)
    }

    /// The two things that took longest to find out. A decision asked for a profile Plex
    /// does not know is turned away with a bare `400` carrying no explanation, so a name it
    /// knows has to be sent. And without `hasMDE` the file is judged against that profile,
    /// which refuses a great deal mpv plays - but `hasMDE` only counts when the version is
    /// named exactly, which is why the indices travel with it.
    #[tokio::test]
    async fn asking_whether_something_plays_names_a_known_profile_and_the_exact_version() {
        let plex = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/video/:/transcode/universal/decision"))
            .and(header("X-Plex-Client-Profile-Name", "Generic"))
            .and(query_param("hasMDE", "1"))
            .and(query_param("directPlay", "1"))
            .and(query_param("path", "/library/metadata/10137"))
            .and(query_param("mediaIndex", "1"))
            .and(query_param("partIndex", "0"))
            .respond_with(verdict(json!({
                "MediaContainer": { "mdeDecisionCode": 1000, "mdeDecisionText": "Direct play OK." }
            })))
            .expect(1)
            .mount(&plex)
            .await;

        let decision = against(&plex)
            .decide(&asking("video", "10137", 1, 0, Quality::Original))
            .await
            .expect("a verdict");
        assert!(decision.allows(&Quality::Original));
    }

    /// Asking for the file itself and asking for a converted one are different questions,
    /// and the profile is the larger half of the difference: the profile that claims
    /// nothing cannot convert, so asking it to would be answered with a refusal rather
    /// than a stream.
    #[tokio::test]
    async fn a_conversion_is_asked_for_as_a_profile_that_can_convert() {
        let plex = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/video/:/transcode/universal/decision"))
            .and(header("X-Plex-Client-Profile-Name", "Plex Home Theater"))
            .and(query_param("directPlay", "0"))
            .and(query_param("directStream", "1"))
            .and(query_param("protocol", "hls"))
            .and(query_param("maxVideoBitrate", "4000"))
            .and(query_param("videoResolution", "1280x720"))
            .respond_with(verdict(json!({
                "MediaContainer": {
                    "mdeDecisionCode": 1001,
                    "mdeDecisionText": "Direct play not available, transcoding."
                }
            })))
            .expect(1)
            .mount(&plex)
            .await;

        let four = "4 Mbps".parse().expect("a rung");
        let decision = against(&plex)
            .decide(&asking("video", "10137", 0, 0, four))
            .await
            .expect("a verdict");

        assert!(
            decision.allows(&four),
            "being told it will be converted is the answer that was wanted"
        );
    }

    /// The same verdict means opposite things depending on what was asked. "I will convert
    /// this" is a yes to a request for a conversion and a no to a request for the file.
    #[test]
    fn being_offered_a_conversion_only_counts_as_yes_when_one_was_asked_for() {
        let converting = Decision {
            code: Some(CONVERSION_OK),
            text: Some("Direct play not available, transcoding.".into()),
        };

        assert!(converting.allows(&"4 Mbps".parse().unwrap()));
        assert!(
            !converting.allows(&Quality::Original),
            "the file itself was asked for, and this is an offer of something else"
        );

        // A file already under the ceiling needs no conversion, and saying so is still a
        // yes to a request that named one.
        let untouched = Decision {
            code: Some(DIRECT_PLAY_OK),
            text: None,
        };
        assert!(untouched.allows(&"4 Mbps".parse().unwrap()));
        assert!(untouched.allows(&Quality::Original));
    }

    /// Where mpv is pointed for a converted stream, and what the server needs told to send
    /// one. Built rather than fetched: nothing has started at this point, which is what
    /// lets a whole queue of these be handed over at once.
    #[test]
    fn a_conversion_url_names_the_session_the_ceiling_and_the_burned_in_subtitle() {
        let mut wanted = asking("video", "10137", 1, 0, "4 Mbps".parse().unwrap());
        wanted.subtitle = Some("14403".into());
        let url = somewhere().transcode_url(&wanted, "abc-123");

        assert!(
            url.starts_with("http://server:32400/video/:/transcode/universal/start.m3u8?"),
            "{url}"
        );
        for expected in [
            "session=abc-123",
            // mpv seeks within the stream itself, so there is no need to name a starting
            // point and one mechanism rather than two decides where playback begins.
            "offset=0",
            "path=%2Flibrary%2Fmetadata%2F10137",
            "mediaIndex=1",
            "partIndex=0",
            "protocol=hls",
            "maxVideoBitrate=4000",
            "videoResolution=1280x720",
            // A conversion has thrown the original track numbering away, so the only way
            // to keep a subtitle inside the file is to have it painted on.
            "subtitles=burn",
            "subtitleStreamID=14403",
        ] {
            assert!(url.contains(expected), "{expected} missing from {url}");
        }
    }

    /// The file itself is a different question and this feature must not have changed it.
    /// A stray `protocol` or ceiling would turn every direct play into a conversion.
    #[tokio::test]
    async fn asking_for_the_file_itself_is_unchanged_by_the_ability_to_ask_for_less() {
        let plex = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/video/:/transcode/universal/decision"))
            .and(header("X-Plex-Client-Profile-Name", "Generic"))
            .and(query_param("directPlay", "1"))
            .and(query_param_is_missing("protocol"))
            .and(query_param_is_missing("directStream"))
            .and(query_param_is_missing("maxVideoBitrate"))
            .and(query_param_is_missing("videoResolution"))
            .and(query_param_is_missing("subtitles"))
            .respond_with(verdict(json!({
                "MediaContainer": { "mdeDecisionCode": 1000 }
            })))
            .expect(1)
            .mount(&plex)
            .await;

        let decision = against(&plex)
            .decide(&asking("video", "10137", 0, 0, Quality::Original))
            .await
            .expect("a verdict");
        assert!(decision.allows(&Quality::Original));

        // And a url built for the file itself carries no ceiling either, so nothing here
        // can quietly turn a direct play into a conversion.
        let url =
            somewhere().transcode_url(&asking("video", "10137", 0, 0, Quality::Original), "s");
        assert!(url.contains("directPlay=1"), "{url}");
        for absent in [
            "protocol=",
            "maxVideoBitrate=",
            "videoResolution=",
            "subtitles=",
        ] {
            assert!(!url.contains(absent), "{absent} should not be in {url}");
        }
    }

    /// Nothing else tidies up after us: a session left alone holds an encoder open.
    #[tokio::test]
    async fn a_conversion_is_told_to_stop_by_name() {
        let plex = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/video/:/transcode/universal/stop"))
            .and(query_param("session", "abc-123"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&plex)
            .await;

        against(&plex)
            .stop_transcode("video", "abc-123")
            .await
            .expect("the server took it");
    }

    /// Which shelves home has is the server's to say. How much of each one to put on
    /// screen is not, so that travels as `count`.
    #[tokio::test]
    async fn home_asks_the_server_which_shelves_belong_on_it() {
        let plex = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/hubs/promoted"))
            .and(query_param("count", "12"))
            .respond_with(verdict(json!({ "MediaContainer": { "Hub": [
                { "title": "On Deck", "hubIdentifier": "home.ondeck",
                  "context": "hub.home.ondeck" }
            ]}})))
            .expect(1)
            .mount(&plex)
            .await;

        let container = against(&plex).promoted(12).await.expect("the shelves");
        assert_eq!(container.hub.len(), 1);
        assert!(container.hub[0].is_called("home.ondeck"));
    }

    #[tokio::test]
    async fn a_refusal_carries_the_servers_own_reason() {
        let plex = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/video/:/transcode/universal/decision"))
            .respond_with(verdict(json!({
                "MediaContainer": {
                    "mdeDecisionCode": 3000,
                    "mdeDecisionText": "App cannot direct play this item."
                }
            })))
            .mount(&plex)
            .await;

        let decision = against(&plex)
            .decide(&asking("video", "1", 0, 0, Quality::Original))
            .await
            .expect("a verdict");
        assert!(!decision.allows(&Quality::Original));
        assert_eq!(decision.refusal(), "App cannot direct play this item.");
    }

    /// Asking exists to explain a refusal that would otherwise arrive as mpv dying a moment
    /// later. It must not become a new way to fail, so an answer carrying no verdict at all
    /// has to mean yes rather than no.
    #[tokio::test]
    async fn a_server_that_gives_no_verdict_is_not_a_refusal() {
        let plex = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/video/:/transcode/universal/decision"))
            .respond_with(verdict(json!({ "MediaContainer": { "size": 0 } })))
            .mount(&plex)
            .await;

        let decision = against(&plex)
            .decide(&asking("video", "1", 0, 0, Quality::Original))
            .await
            .expect("a verdict");
        assert!(decision.allows(&Quality::Original));
    }

    /// A server answering the profile's question rather than ours puts the verdict in the
    /// other pair of fields. Music is asked about on its own path, not the video one.
    #[tokio::test]
    async fn music_is_asked_on_its_own_path_and_a_general_verdict_still_counts() {
        let plex = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/music/:/transcode/universal/decision"))
            .respond_with(verdict(json!({
                "MediaContainer": {
                    "generalDecisionCode": 2000,
                    "generalDecisionText": "Neither direct play nor conversion is available."
                }
            })))
            .expect(1)
            .mount(&plex)
            .await;

        let decision = against(&plex)
            .decide(&asking("music", "230", 0, 0, Quality::Original))
            .await
            .expect("a verdict");
        assert!(!decision.allows(&Quality::Original));
        assert_eq!(
            decision.refusal(),
            "Neither direct play nor conversion is available."
        );
    }

    fn connection(uri: &str, protocol: &str, local: bool, relay: bool, ipv6: bool) -> Connection {
        Connection {
            uri: uri.into(),
            protocol: protocol.into(),
            local,
            relay,
            ipv6,
        }
    }

    #[test]
    fn connections_sort_local_then_remote_then_relay() {
        let mut connections = [
            connection("relay", "https", false, true, false),
            connection("remote", "https", false, false, false),
            connection("local", "https", true, false, false),
        ];
        connections.sort_by_key(|c| c.rank());

        let order: Vec<&str> = connections.iter().map(|c| c.uri.as_str()).collect();
        assert_eq!(order, ["local", "remote", "relay"]);
    }

    #[test]
    fn https_beats_http_and_v4_beats_v6_within_a_location() {
        let mut connections = [
            connection("http-v4", "http", true, false, false),
            connection("https-v6", "https", true, false, true),
            connection("https-v4", "https", true, false, false),
        ];
        connections.sort_by_key(|c| c.rank());

        let order: Vec<&str> = connections.iter().map(|c| c.uri.as_str()).collect();
        assert_eq!(order, ["https-v4", "https-v6", "http-v4"]);
    }

    #[test]
    fn a_relay_stays_last_even_when_marked_local() {
        let relay = connection("relay", "https", true, true, false);
        let remote = connection("remote", "http", false, false, true);
        assert!(relay.rank() > remote.rank());
    }

    #[test]
    fn part_urls_leave_the_token_out_and_carry_it_in_a_header() {
        let http = Http::new("test-client").expect("client builds");
        let server = Server::new(
            http,
            "https://example.plex.direct:32400".into(),
            "SECRET".into(),
            Some("test-machine".into()),
        );

        assert_eq!(
            server.part_url("/library/parts/1/2/file.mkv"),
            "https://example.plex.direct:32400/library/parts/1/2/file.mkv"
        );
        assert_eq!(server.auth_header(), "X-Plex-Token: SECRET");
    }
}
