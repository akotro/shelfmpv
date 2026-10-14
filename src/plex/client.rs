use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT};
use reqwest::{Method as Verb, RequestBuilder, StatusCode};
use serde::Deserialize;
use tracing::Instrument;

use super::wire::{Container, Envelope, Hub};
use crate::event::Refine;
use crate::media::{
    Art, Built, Change, Choice, Facet, Follow, Letter, Listing, Method, PageItems, Playable, Queue,
    Queued, Section, Session, Shelf, Sort, Wanted,
};
use crate::quality::Quality;

pub const PLEX_TV: &str = "https://plex.tv";
pub const PRODUCT: &str = "shelfmpv";

/// Intro and credit markers are left out unless asked for. Undocumented, and honoured
/// only on `/library/metadata/{ids}` - the same parameter on `/children` is ignored
/// silently, which is why markers cannot be collected while loading a season.
const MARKERS: &str = "?includeMarkers=1";

/// Where every playlist is listed. This is the server's own key for the "see all"
/// behind its Recent Playlists shelf, rather than a path of our choosing, so home
/// reaches playlists the same way the shelf would have.
const PLAYLISTS: &str = "/playlists/all?type=15&sort=lastViewedAt:desc&playlistType=video,audio";

/// Everything playing on the server. Doubles as the key on home's way in to it, the way
/// `PLAYLISTS` does, so that one path names the list wherever it is reached from.
const SESSIONS: &str = "/status/sessions";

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
        let device_name = crate::cast::hostname();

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
            .dns_resolver(std::sync::Arc::new(PlexDirect))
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

    pub fn request(&self, method: Verb, url: &str) -> RequestBuilder {
        self.client.request(method, url)
    }

    pub fn get(&self, url: &str) -> RequestBuilder {
        self.client.get(url)
    }

    /// Every server this account can reach, as reported by plex.tv.
    #[tracing::instrument(level = "debug", skip_all)]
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
    #[tracing::instrument(level = "debug", skip_all, fields(%base))]
    pub async fn identify(&self, base: &str, token: &str) -> Option<Container> {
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

    #[tracing::instrument(level = "debug", skip_all)]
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

            let span = tracing::debug_span!("probe", uri = %base);
            probes.push(tokio::spawn(
                async move {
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
                }
                .instrument(span),
            ));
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

/// Read a `Container` out of whatever the request answers with.
#[tracing::instrument(level = "debug", skip_all, fields(%verb, %path))]
async fn read(request: RequestBuilder, verb: &str, path: &str) -> Result<Container> {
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

/// A created queue, said in the words the playlist wants it in. The naming is claimed
/// only where the server offered one, which is every queue it built itself.
fn queued(container: Container) -> Queued {
    Queued {
        named: container.play_queue_id.map(|id| Built {
            id,
            // Every queue observed so far starts at one, and a queue with no version is
            // still a queue worth naming.
            version: container.play_queue_version.unwrap_or(1),
        }),
        items: container.page().items,
        chosen: None,
    }
}

/// Plex wants the kind of queue stated up front rather than inferring it from the item.
fn queue_name(queue: Queue) -> &'static str {
    match queue {
        Queue::Audio => "audio",
        Queue::Video => "video",
    }
}

/// The Plex half of asking about a file. `Wanted` is shared with Jellyfin; what Plex makes
/// of it - a query of positions and a profile to ask as - is Plex's own.
impl Wanted<'_> {
    /// What both calls name the item by.
    fn path(&self) -> String {
        encode(&format!("/library/metadata/{}", self.id))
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

/// What the server made of opening a file as it stands.
struct Decision {
    code: Option<i64>,
    text: Option<String>,
}

impl Decision {
    /// Asking with `hasMDE` moves the verdict into the `mde` pair. The `general` pair is
    /// what arrives when the server answered the profile's question rather than ours.
    fn of(container: &Container) -> Self {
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
    fn allows(&self, quality: &Quality) -> bool {
        self.code.is_none_or(|code| {
            code == DIRECT_PLAY_OK || (quality.converts() && code == CONVERSION_OK)
        })
    }

    /// Why not, in the server's own words wherever it gave any.
    fn refusal(&self) -> String {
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
fn identity(body: &str) -> Option<Container> {
    match serde_json::from_str::<Envelope>(body) {
        Ok(envelope) => Some(envelope.media_container),
        Err(e) => {
            tracing::debug!("a server answered /identity with something unreadable: {e}");
            Some(Container::default())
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

/// Sent via `X-Plex-Container-*` request headers.
pub use crate::media::Page;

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

    pub fn request(&self, method: Verb, path: &str) -> RequestBuilder {
        self.http
            .request(method, &format!("{}{}", self.base, path))
            .header("X-Plex-Token", &self.token)
    }

    pub fn get(&self, path: &str) -> RequestBuilder {
        self.request(Verb::GET, path)
    }

    /// Open a list the server itself named. What is inside the handle is one of our own
    /// paths, because this is the backend that put it there.
    pub async fn listing(&self, listing: &Listing, page: Option<Page>) -> Result<PageItems> {
        Ok(self.container(listing.as_str(), page).await?.page())
    }

    /// Where every playlist is listed, as a handle home can hang on a heading. A method
    /// rather than a constant because the answer is the backend's to give.
    pub fn playlists_listing(&self) -> Listing {
        Listing::new(PLAYLISTS)
    }

    /// Where everything playing is listed. Home puts this on a heading and
    /// `src/app/keys.rs` compares against it, which is why it has to be sayable twice.
    pub fn sessions_listing(&self) -> Listing {
        Listing::new(SESSIONS)
    }

    pub async fn container(&self, path: &str, page: Option<Page>) -> Result<Container> {
        let mut request = self.get(path);
        if let Some(page) = page {
            request = request
                .header("X-Plex-Container-Start", page.start)
                .header("X-Plex-Container-Size", page.size);
        }

        read(request, "GET", path).await
    }

    /// The same as `container`, for the endpoints that are not a GET.
    async fn send(&self, method: Verb, path: &str) -> Result<Container> {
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

    /// What the server's owner named it.
    pub async fn name(&self) -> Result<Option<String>> {
        Ok(self.container("/", None).await?.friendly_name)
    }

    pub async fn sections(&self) -> Result<Vec<Section>> {
        Ok(self
            .container("/library/sections/all", None)
            .await?
            .sections())
    }

    pub async fn section_items(&self, section: &str, page: Page) -> Result<PageItems> {
        Ok(self
            .container(&format!("/library/sections/{section}/all"), Some(page))
            .await?
            .page())
    }

    /// The orderings a section offers. The set differs by library type: films can sort by
    /// resolution, music by play count.
    pub async fn sorts(&self, section: &str) -> Result<Vec<Sort>> {
        Ok(self
            .container(&format!("/library/sections/{section}/sorts"), None)
            .await?
            .sorts())
    }

    /// What a section can be narrowed by. A facet names the parameter it sets and, unless
    /// it is a plain yes-or-no, where its possible values are listed.
    pub async fn filters(&self, section: &str) -> Result<Vec<Facet>> {
        Ok(self
            .container(&format!("/library/sections/{section}/filters"), None)
            .await?
            .facets())
    }

    /// The letters a section's titles start with. Each one is a path segment rather than
    /// a query parameter: the items behind `A` live at `.../firstCharacter/A`.
    pub async fn letters(&self, section: &str) -> Result<Vec<Letter>> {
        Ok(self
            .container(&format!("/library/sections/{section}/firstCharacter"), None)
            .await?
            .letters())
    }

    /// The values one facet can be narrowed to, from wherever the facet said they were.
    pub async fn values(&self, values: &Listing) -> Result<Vec<Choice>> {
        Ok(self.container(values.as_str(), None).await?.choices())
    }

    /// A section's list as a refinement now describes it. Spelling the query is the
    /// backend's job, which is why the refinement travels here in pieces.
    pub async fn refined(&self, refine: &Refine, page: Option<Page>) -> Result<PageItems> {
        Ok(self.container(&refined_path(refine), page).await?.page())
    }

    /// Everything that follows the chosen item, the item itself among it and in place.
    ///
    /// Working out where a season ends and the next one begins is the server's job rather
    /// than ours, so this is one question instead of a walk up the show. A queue also
    /// arrives with its `Stream` and `Marker` elements already on it, unlike a listing, so
    /// there is nothing further to fetch for the tracks or the intro markers.
    pub async fn queue(&self, follow: &Follow, id: &str) -> Result<Queued> {
        let created = match follow {
            Follow::Siblings { id: among, queue } => self.create_queue(*queue, among, id).await,
            // The starting item is named, so the server centres its window on it rather
            // than handing back the top of the playlist.
            Follow::Playlist {
                id: playlist,
                queue,
            } => self.create_playlist_queue(*queue, playlist, id).await,
            Follow::Given { .. } => bail!("Plex hands over a queue of its own, not a list"),
        }?;

        let entire =
            created.play_queue_total_count.unwrap_or_default() <= created.items.len() as i64;
        let Some(queue_id) = created.play_queue_id.filter(|_| !entire) else {
            return Ok(queued(created));
        };

        match self.play_queue(queue_id).await {
            Ok(whole) => Ok(queued(whole)),
            Err(e) => {
                // The window we already have is a shorter playlist, not a broken one.
                tracing::warn!("could not read the whole play queue: {e:#}");
                Ok(queued(created))
            }
        }
    }

    /// Queue the show or the album, starting on the one item that was chosen.
    ///
    /// `uri` has to name the list and `key` the item within it. Naming the item in `uri`
    /// instead is answered literally: a queue holding that one file, because the server
    /// is being asked for a queue of the thing it was handed rather than for the thing
    /// and its surroundings. A track named that way comes back alone and an episode comes
    /// back with only what follows it, both of which the server considers a correct
    /// answer to the question that was asked.
    ///
    /// `continuous` is what carries a show's queue on past the end of one season.
    ///
    /// Three further mistakes are answered with `200` and an empty queue rather than an
    /// error - a missing machine identifier, a wrong one, and a bare
    /// `/library/metadata/...` in place of the `server://` URI - so an empty result is
    /// treated as the failure it is.
    async fn create_queue(&self, kind: Queue, among: &str, id: &str) -> Result<Container> {
        let machine = self
            .machine_id
            .as_deref()
            .context("this server never said what it is called, so it cannot be queued from")?;

        let uri =
            format!("server://{machine}/com.plexapp.plugins.library/library/metadata/{among}");
        let path = format!(
            "/playQueues?type={}&continuous=1&includeMarkers=1&uri={}&key={}",
            queue_name(kind),
            encode(&uri),
            encode(&format!("/library/metadata/{id}")),
        );

        self.create(&path, id).await
    }

    /// Queue a playlist rather than the item's own surroundings. A track picked out of a
    /// mix is followed by the mix, not by its album, so the playlist has to be named.
    ///
    /// `key` says where in the playlist to start; without it the server begins at the top
    /// whatever was chosen. `type` is the one parameter that cannot be left out - the
    /// server answers `400` rather than guessing it from the playlist.
    async fn create_playlist_queue(
        &self,
        kind: Queue,
        playlist: &str,
        id: &str,
    ) -> Result<Container> {
        let path = format!(
            "/playQueues?type={}&playlistID={playlist}&key={}&includeMarkers=1",
            queue_name(kind),
            encode(&format!("/library/metadata/{id}")),
        );

        self.create(&path, id).await
    }

    async fn create(&self, path: &str, id: &str) -> Result<Container> {
        let container = self.send(Verb::POST, path).await?;
        if container.items.is_empty() {
            bail!("the server built an empty play queue for {id}");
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
    async fn decide(&self, wanted: &Wanted<'_>) -> Result<Decision> {
        let path = format!(
            "/{}/:/transcode/universal/decision?hasMDE=1&{}",
            wanted.kind.as_plex(),
            wanted.query()
        );

        let request = self
            .get(&path)
            .header("X-Plex-Client-Profile-Name", wanted.profile());
        let container = read(request, "GET", &path).await?;
        Ok(Decision::of(&container))
    }

    /// Settle how to play a file, having first asked the server whether it is willing.
    ///
    /// Asking is what turns "this player cannot open that" into a sentence, instead of
    /// into an mpv that appears and dies a second later. Only a stated refusal stops
    /// anything: a server that cannot be asked at all - an older one, or an answer in a
    /// shape we do not recognise - is no reason not to play, because opening the file
    /// without asking first is what this has always done and it usually works.
    ///
    /// Two requests go out where Jellyfin would make one, and that is this backend's
    /// business rather than the caller's. The judgement and the url answer the same
    /// question and so arrive together.
    pub async fn resolve(&self, wanted: &Wanted<'_>) -> Result<Playable> {
        match self.decide(wanted).await {
            Ok(decision) if !decision.allows(&wanted.quality) => bail!("{}", decision.refusal()),
            Ok(_) => {}
            Err(e) => tracing::debug!(id = wanted.id, "could not ask whether this plays: {e:#}"),
        }
        self.settle(wanted)
    }

    /// The same, for something queued up behind whatever was chosen.
    ///
    /// Nothing is asked. A season is queued in full the moment one episode of it starts
    /// and most of it is never reached, so a question apiece would be a round trip each
    /// to settle something that usually never comes up. What is playing now is the only
    /// thing worth refusing, and that goes through `resolve`.
    pub async fn follower(&self, wanted: &Wanted<'_>) -> Result<Playable> {
        self.settle(wanted)
    }

    /// Where to point mpv, and what it has to say for itself once it gets there.
    ///
    /// Building this starts nothing. The server hears about a conversion when mpv fetches
    /// the url and only begins converting when mpv asks for the playlist behind it, which
    /// is what makes a queue of these cheap until mpv reaches each one.
    fn settle(&self, wanted: &Wanted<'_>) -> Result<Playable> {
        let mut headers = vec![self.auth_header()];
        // Plex's subtitles are its own files, so they are fetched as mpv fetches the rest.
        let sidecar = wanted.sidecar.map(str::to_string);
        if !wanted.quality.converts() {
            let file = wanted
                .file
                .with_context(|| format!("no playable file for {}", wanted.id))?;
            return Ok(Playable {
                url: self.part_url(file),
                headers,
                session: None,
                method: Method::Direct,
                source: None,
                sidecar,
                reasons: Vec::new(),
            });
        }

        // Naming the conversion ourselves is what makes it ours to end: the server takes
        // the name from the request rather than inventing one, so it can be stopped again
        // later without having to go and find it.
        let session = Session::new(uuid::Uuid::new_v4().to_string(), wanted.kind.as_plex());
        headers.push(self.profile_header());
        Ok(Playable {
            url: self.transcode_url(wanted, session.id()),
            headers,
            session: Some(session),
            method: Method::Transcode,
            source: None,
            sidecar,
            reasons: Vec::new(),
        })
    }

    fn transcode_url(&self, wanted: &Wanted<'_>, session: &str) -> String {
        format!(
            "{}/{}/:/transcode/universal/start.m3u8?session={}&offset=0&\
             segmentDuration={SEGMENT_SECS}&{}",
            self.base,
            wanted.kind.as_plex(),
            encode(session),
            wanted.query(),
        )
    }

    /// End a conversion. Nothing else tidies up after us: a session left alone holds an
    /// encoder open on the server until it times out on its own.
    ///
    /// The server answers 404 for a session it does not hold - one mpv never reached, or
    /// one that has already ended. Either way there is nothing left to stop, so that is
    /// success, which is what makes stopping all of them at the end safe.
    pub async fn stop(&self, session: &Session) -> Result<()> {
        let path = format!(
            "/{}/:/transcode/universal/stop?session={}",
            session.kind(),
            encode(session.id())
        );
        let response = self.get(&path).send().await?;
        if response.status() != StatusCode::NOT_FOUND {
            response.error_for_status()?;
        }
        Ok(())
    }

    /// The header mpv has to send for itself. It fetches the playlist and every segment,
    /// and the server answers those as whatever profile the request claims to be, so the
    /// claim has to travel with mpv rather than only with our own decision call.
    fn profile_header(&self) -> String {
        format!("X-Plex-Client-Profile-Name: {CONVERTING_PROFILE}")
    }

    /// Read a queue back in full. Creating one only answers with a window onto it - 21 of
    /// 24 episodes, in the case that prompted this - and `window` is the only lever that
    /// widens it. The container headers that page every other endpoint are ignored here.
    async fn play_queue(&self, id: i64) -> Result<Container> {
        self.send(
            Verb::GET,
            &format!("/playQueues/{id}?window={QUEUE_WINDOW}&includeMarkers=1"),
        )
        .await
    }

    /// The shelves the web UI shows on a library's landing page. Each hub arrives with
    /// its items inline, so this is one request for the whole top of the screen.
    pub async fn section_hubs(&self, section: &str) -> Result<Vec<Shelf>> {
        Ok(self
            .container(&format!("/hubs/sections/{section}"), None)
            .await?
            .shelves())
    }

    /// Whatever sits at an address this server handed out - an item's `path`, or the
    /// `key` a cast controller names when it asks for something to be played.
    pub async fn at(&self, path: &str) -> Result<PageItems> {
        Ok(self.container(path, None).await?.page())
    }

    pub async fn metadata(&self, id: &str) -> Result<PageItems> {
        Ok(self
            .container(&format!("/library/metadata/{id}{MARKERS}"), None)
            .await?
            .page())
    }

    /// Plex takes a comma-separated list here, so a whole season's worth of detail costs
    /// one request rather than one per episode.
    pub async fn metadata_many(&self, rating_keys: &[&str]) -> Result<PageItems> {
        Ok(self
            .container(
                &format!("/library/metadata/{}{MARKERS}", rating_keys.join(",")),
                None,
            )
            .await?
            .page())
    }

    /// Seasons of a show, or episodes of a season. Plex does not describe this path,
    /// and the documented `/allLeaves` is not the same call: on a show it flattens the
    /// seasons away into every episode, and on a season it answers with nothing at all.
    pub async fn children(&self, id: &str) -> Result<PageItems> {
        Ok(self
            .container(&format!("/library/metadata/{id}/children"), None)
            .await?
            .page())
    }

    /// What is on a playlist. `/library/metadata/{id}/children` does not answer for a
    /// playlist, so this is its own route rather than a case of the one above.
    pub async fn playlist(&self, id: &str, page: Option<Page>) -> Result<PageItems> {
        Ok(self
            .container(&format!("/playlists/{id}/items"), page)
            .await?
            .page())
    }

    /// The same call, asked to include the `Stream` records it otherwise leaves out. Worth
    /// the extra payload only for a handful of children at a time - which is what an album
    /// is, and why it is not how whole pages of a library are fetched.
    pub async fn children_described(&self, id: &str) -> Result<PageItems> {
        Ok(self
            .container(
                &format!("/library/metadata/{id}/children?includeElements=Stream"),
                None,
            )
            .await?
            .page())
    }

    /// Everything playing on the server right now, ours included. The whole list arrives
    /// at once - there is no paged form and nothing to page, since a server runs a handful
    /// of sessions at most.
    pub async fn sessions(&self) -> Result<PageItems> {
        Ok(self.container(SESSIONS, None).await?.page())
    }

    /// The documented path answers with the hub rather than its contents. The hub's own
    /// `key` points one level down at `/hubs/continueWatching/items`, which is the list
    /// on its own but is not described anywhere, so we take the documented route and
    /// unwrap it here.
    pub async fn continue_watching(&self) -> Result<PageItems> {
        let mut container = self.container("/hubs/continueWatching", None).await?;
        if let Some(hub) = container.hubs.drain(..).next() {
            container.items = hub.items;
        }
        Ok(container.page())
    }

    /// The shelves the server thinks belong on a home screen, in the order it wants them.
    ///
    /// Each shelf arrives with its first few items already inline, so this is one request
    /// for the whole of home rather than one per shelf, and each carries the query its
    /// items were taken from - which is what opening a heading follows.
    ///
    /// Continue Watching is the exception: it is named here but arrives empty, with no
    /// items and nothing behind its key, so its contents come from `continue_watching`.
    ///
    /// The per-library shelves come in an order of the server's own - Movies, Music, Shows -
    /// where the web client asks library by library in sidebar order. So they are put in
    /// library-list order, the order home's Libraries rows already follow. Without the
    /// list, the server's order stands.
    pub async fn promoted(&self, count: i64) -> Result<Vec<Shelf>> {
        let path = format!("/hubs/promoted?count={count}");
        let (container, sections) = tokio::join!(self.container(&path, None), self.sections());
        let mut container = container?;
        if let Ok(sections) = sections {
            in_library_order(&mut container.hubs, &sections);
        }
        Ok(container.shelves())
    }

    /// What matched, a shelf per kind of thing that did.
    pub async fn search(&self, query: &str) -> Result<Vec<Shelf>> {
        let path = format!("/hubs/search?query={}&limit=30", encode(query));
        Ok(self.container(&path, None).await?.shelves())
    }

    /// Artwork, scaled by the server so we transfer a poster rather than a still frame.
    /// The handle came from this server's own parser, so what is inside it is a path.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn photo(&self, art: &Art, width: u32, height: u32) -> Result<Vec<u8>> {
        let path = format!(
            "/photo/:/transcode?width={width}&height={height}&minSize=1&upscale=1&url={}",
            encode(art.as_str())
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

    /// Remember a track choice against the file, so every other Plex client opens on it
    /// too. `allParts` covers multi-part files, which is what the Plex apps send.
    pub async fn select_streams(&self, change: &Change) -> Result<()> {
        let part_id = change.part_id.as_str();
        let mut query = vec![("allParts", "1")];
        query.extend(
            change
                .audio_stream_id
                .as_deref()
                .map(|id| ("audioStreamID", id)),
        );
        query.extend(
            change
                .subtitle_stream_id
                .as_deref()
                .map(|id| ("subtitleStreamID", id)),
        );
        tracing::debug!(part_id, ?query, "select streams");

        self.request(Verb::PUT, &format!("/library/parts/{part_id}"))
            .query(&query)
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    /// Direct play URL for a `Part.key`, ready to hand to mpv.
    pub fn part_url(&self, part_key: &str) -> String {
        format!("{}{}", self.base, part_key)
    }

    /// The token travels as a header rather than in the url, so it stays out of mpv's
    /// playlist menu, its window title and its log.
    pub fn auth_header(&self) -> String {
        format!("X-Plex-Token: {}", self.token)
    }
}

/// Where a refined list lives, in Plex's spelling. Paging travels in headers, so the query
/// string carries only the narrowing and the ordering.
fn refined_path(refine: &Refine) -> String {
    // A letter is not a query parameter. Passed as one it is quietly ignored and the
    // whole section comes back, which reads like a working feature until counted.
    let mut path = match &refine.letter {
        Some(letter) => format!(
            "/library/sections/{}/firstCharacter/{}",
            refine.section, letter.key
        ),
        None => format!("/library/sections/{}/all", refine.section),
    };
    let mut separator = '?';
    if let Some(filter) = &refine.filter {
        path.push(separator);
        separator = '&';
        path.push_str(&filter.param);
        path.push('=');
        path.push_str(&filter.value);
    }
    if let Some(sort) = &refine.sort {
        path.push(separator);
        path.push_str("sort=");
        path.push_str(&sort.key);
        // Plex spells the descending form of an ordering as its own key with a suffix,
        // which is how the two keys it hands out collapsed into one on the way in.
        if sort.descending_by_default {
            path.push_str(":desc");
        }
    }
    path
}

/// Reorder the per-library hubs among the places they already hold, leaving Continue
/// Watching, On Deck and the rest where the server put them. A per-library hub's
/// identifier ends in its library's id: `music.recent.added.3`.
fn in_library_order(hubs: &mut [Hub], sections: &[Section]) {
    let rank = |hub: &Hub| {
        let id = hub.hub_identifier.as_deref()?.rsplit_once('.')?.1;
        sections.iter().position(|section| section.id == id)
    };
    let slots: Vec<usize> = (0..hubs.len())
        .filter(|&i| rank(&hubs[i]).is_some())
        .collect();
    let mut library: Vec<Hub> = slots
        .iter()
        .map(|&i| std::mem::take(&mut hubs[i]))
        .collect();
    library.sort_by_key(rank);
    for (i, hub) in slots.into_iter().zip(library) {
        hubs[i] = hub;
    }
}

/// Answers `plex.direct` names without asking DNS, since they spell out their own
/// address: `192-168-1-5.<hash>.plex.direct` is 192.168.1.5, and IPv6 swaps `:` for `-`.
/// A resolver that does not cache them costs every new connection a round trip, which
/// is most of what startup waits on; a router guarding against DNS rebinding refuses
/// them outright. TLS still checks the certificate against the name, so nothing is
/// trusted that was not before. Every other name goes to the system as usual.
struct PlexDirect;

impl reqwest::dns::Resolve for PlexDirect {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let name = name.as_str().to_string();
        Box::pin(async move {
            if let Some(ip) = plex_direct(&name) {
                // Port 0 is replaced with the URL's own.
                let addrs: reqwest::dns::Addrs = Box::new(std::iter::once((ip, 0).into()));
                return Ok(addrs);
            }
            let addrs: reqwest::dns::Addrs = Box::new(tokio::net::lookup_host((name, 0)).await?);
            Ok(addrs)
        })
    }
}

fn plex_direct(name: &str) -> Option<std::net::IpAddr> {
    let label = name.strip_suffix(".plex.direct")?.split('.').next()?;
    (label.replace('-', ".").parse().ok()).or_else(|| label.replace('-', ":").parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::Kind;
    use serde_json::json;
    use wiremock::matchers::{header, method, path, query_param, query_param_is_missing};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn plex_direct_names_spell_out_their_address() {
        let ip = |name| plex_direct(name).map(|ip| ip.to_string());
        assert_eq!(
            ip("192-168-68-80.abc123.plex.direct").as_deref(),
            Some("192.168.68.80")
        );
        assert_eq!(
            ip("2001-db8--1.abc123.plex.direct").as_deref(),
            Some("2001:db8::1")
        );
        assert_eq!(ip("plex.example.com"), None);
        assert_eq!(ip("not-an-ip.hash.plex.direct"), None);
    }

    fn movies() -> Refine {
        Refine::new("1".into(), "Movies".into())
    }

    fn by_added() -> Sort {
        Sort {
            key: "addedAt".into(),
            label: "Date Added".into(),
            descending_by_default: true,
        }
    }

    fn action() -> crate::event::Narrowing {
        crate::event::Narrowing {
            param: "genre".into(),
            value: "13201".into(),
            label: "Action".into(),
        }
    }

    fn letter_a() -> Letter {
        Letter {
            key: "A".into(),
            label: "A".into(),
        }
    }

    #[test]
    fn an_untouched_section_is_just_its_own_list() {
        assert_eq!(refined_path(&movies()), "/library/sections/1/all");
    }

    #[test]
    fn a_sort_and_a_filter_both_fit_in_the_one_query() {
        let refine = Refine {
            sort: Some(by_added()),
            filter: Some(action()),
            ..movies()
        };
        assert_eq!(
            refined_path(&refine),
            "/library/sections/1/all?genre=13201&sort=addedAt:desc"
        );
    }

    #[test]
    fn either_one_alone_still_opens_the_query_properly() {
        let sorted = Refine {
            sort: Some(by_added()),
            ..movies()
        };
        assert_eq!(
            refined_path(&sorted),
            "/library/sections/1/all?sort=addedAt:desc"
        );

        let narrowed = Refine {
            filter: Some(action()),
            ..movies()
        };
        assert_eq!(
            refined_path(&narrowed),
            "/library/sections/1/all?genre=13201"
        );
    }

    /// An ordering wanted A to Z is the bare key. Only the ones normally wanted the other
    /// way round get the suffix, which is what makes "Date Added" mean newest first.
    #[test]
    fn an_ascending_ordering_goes_out_without_a_direction() {
        let refine = Refine {
            sort: Some(Sort {
                key: "titleSort".into(),
                label: "Title".into(),
                descending_by_default: false,
            }),
            ..movies()
        };
        assert_eq!(
            refined_path(&refine),
            "/library/sections/1/all?sort=titleSort"
        );
    }

    /// Changing one must not disturb the other: that is the whole reason the refinement
    /// is held in pieces rather than as the path it ends up as.
    #[test]
    fn replacing_the_filter_leaves_the_sort_where_it_was() {
        let mut refine = Refine {
            sort: Some(by_added()),
            filter: Some(action()),
            ..movies()
        };
        refine.filter = Some(crate::event::Narrowing {
            param: "genre".into(),
            value: "9".into(),
            label: "Horror".into(),
        });
        assert_eq!(
            refined_path(&refine),
            "/library/sections/1/all?genre=9&sort=addedAt:desc"
        );

        refine.filter = None;
        assert_eq!(
            refined_path(&refine),
            "/library/sections/1/all?sort=addedAt:desc"
        );
    }

    /// A letter is a different list, not a narrowing of `/all`. Appending it as a query
    /// parameter returns the whole section, which counts as working until it is counted.
    #[test]
    fn a_letter_moves_the_list_rather_than_adding_to_the_query() {
        let refine = Refine {
            letter: Some(letter_a()),
            ..movies()
        };
        assert_eq!(
            refined_path(&refine),
            "/library/sections/1/firstCharacter/A"
        );
    }

    #[test]
    fn the_numerals_bucket_keeps_the_escape_the_server_gave_it() {
        let refine = Refine {
            letter: Some(Letter {
                key: "%23".into(),
                label: "#".into(),
            }),
            ..movies()
        };
        assert_eq!(
            refined_path(&refine),
            "/library/sections/1/firstCharacter/%23"
        );
    }

    #[test]
    fn a_letter_still_takes_a_filter_and_a_sort_after_it() {
        let refine = Refine {
            letter: Some(letter_a()),
            filter: Some(action()),
            sort: Some(by_added()),
            ..movies()
        };
        assert_eq!(
            refined_path(&refine),
            "/library/sections/1/firstCharacter/A?genre=13201&sort=addedAt:desc"
        );
    }

    /// A question about one file, which is what both halves of a decision need told.
    fn asking<'a>(
        kind: &'a str,
        id: &'a str,
        media_index: usize,
        part_index: usize,
        quality: Quality,
    ) -> Wanted<'a> {
        Wanted {
            kind: match kind {
                "music" => Kind::Music,
                _ => Kind::Video,
            },
            id,
            media_index,
            part_index,
            source: None,
            quality,
            file: Some("/library/parts/2/file.mkv"),
            start_ms: 0,
            tracks_known: false,
            audio: None,
            subtitle: None,
            sidecar: None,
        }
    }

    /// A server with a base that is known without anything being started, for the calls
    /// that build a url rather than send one.
    fn somewhere() -> Server {
        Server::new(
            Http::new("shelfmpv-test").expect("client"),
            "http://server:32400".into(),
            "token".into(),
            Some("test-machine".into()),
        )
    }

    fn against(plex: &MockServer) -> Server {
        Server::new(
            Http::new("shelfmpv-test").expect("client"),
            plex.uri(),
            "token".into(),
            Some("test-machine".into()),
        )
    }

    fn verdict(body: serde_json::Value) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(body)
    }

    /// A queue arrives already carrying the parts and streams a listing leaves out, and
    /// numbers every slot in it.
    fn queued_json(key: &str, index: i64) -> serde_json::Value {
        json!({
            "ratingKey": key,
            "type": "episode",
            "title": format!("Episode {index}"),
            "index": index,
            "playQueueItemID": 22_000 + index,
            "Media": [{ "Part": [{ "key": format!("/library/parts/{key}/file.mkv") }] }],
        })
    }

    fn keys_of(items: &[crate::media::Item]) -> Vec<&str> {
        items.iter().filter_map(|i| i.id.as_deref()).collect()
    }

    /// `uri` names the show and `key` names the episode within it. Naming the episode in
    /// `uri` is answered literally - a queue running from that episode onwards, with
    /// nothing before it - which is a correct answer to a question we did not mean to ask.
    ///
    /// The URI also names the server, and naming that wrongly is answered with an empty
    /// queue rather than an error, so the whole address is worth pinning. `continuous` is
    /// what carries the queue past the end of a season.
    #[tokio::test]
    async fn a_queue_names_the_list_to_build_and_the_item_to_start_on() {
        let plex = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/playQueues"))
            .and(query_param("type", "video"))
            .and(query_param("continuous", "1"))
            .and(query_param(
                "uri",
                "server://test-machine/com.plexapp.plugins.library/library/metadata/100",
            ))
            .and(query_param("key", "/library/metadata/102"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": {
                    "playQueueID": 7,
                    "playQueueTotalCount": 3,
                    "Metadata": [queued_json("101", 1), queued_json("102", 2), queued_json("103", 3)],
                }
            })))
            .expect(1)
            .mount(&plex)
            .await;

        // Asking again for a queue we were already given in full is a wasted round trip.
        Mock::given(method("GET"))
            .and(path("/playQueues/7"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&plex)
            .await;

        let queue = against(&plex)
            .queue(
                &Follow::Siblings {
                    id: "100".into(),
                    queue: Queue::Video,
                },
                "102",
            )
            .await
            .expect("the server built a queue");
        assert_eq!(queue.items.len(), 3);
    }

    /// Creating a queue answers with a window onto it rather than all of it - 21 of 24
    /// episodes, on the show this was written against - and quietly playing only the
    /// window looks exactly like a working playlist until the episodes are counted.
    #[tokio::test]
    async fn a_queue_longer_than_the_reply_is_read_back_in_full() {
        let plex = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/playQueues"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": {
                    "playQueueID": 7,
                    "playQueueTotalCount": 4,
                    "Metadata": [queued_json("101", 1), queued_json("102", 2)],
                }
            })))
            .mount(&plex)
            .await;
        Mock::given(method("GET"))
            .and(path("/playQueues/7"))
            .and(query_param("window", "500"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": {
                    "playQueueID": 7,
                    "playQueueTotalCount": 4,
                    "Metadata": (1..=4)
                        .map(|i| queued_json(&(100 + i).to_string(), i))
                        .collect::<Vec<_>>(),
                }
            })))
            .expect(1)
            .mount(&plex)
            .await;

        let queue = against(&plex)
            .queue(
                &Follow::Siblings {
                    id: "100".into(),
                    queue: Queue::Video,
                },
                "102",
            )
            .await
            .expect("the server built a queue");
        assert_eq!(keys_of(&queue.items), ["101", "102", "103", "104"]);
    }

    /// A track picked out of a mix is followed by the mix, not by its album. That is a
    /// different request from the ordinary one: it names the playlist and where in it to
    /// start, and sends no `server://` URI at all, which is what the server would
    /// otherwise use to work out the surroundings we are trying not to get.
    #[tokio::test]
    async fn a_queue_out_of_a_playlist_names_the_playlist_and_not_the_item() {
        let plex = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/playQueues"))
            .and(query_param("type", "audio"))
            .and(query_param("playlistID", "10681"))
            // Sent encoded; wiremock matches what it decodes to.
            .and(query_param("key", "/library/metadata/102"))
            .and(query_param_is_missing("uri"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": {
                    "playQueueID": 7,
                    "playQueueTotalCount": 2,
                    "Metadata": [queued_json("101", 1), queued_json("102", 2)],
                }
            })))
            .expect(1)
            .mount(&plex)
            .await;

        let follow = Follow::Playlist {
            id: "10681".into(),
            queue: Queue::Audio,
        };
        let queue = against(&plex)
            .queue(&follow, "102")
            .await
            .expect("the server built a queue");
        assert_eq!(keys_of(&queue.items), ["101", "102"]);
    }

    /// Three separate mistakes - a missing machine identifier, a wrong one, and a bare
    /// metadata path in place of the URI - are all answered with `200` and nothing in it.
    /// An empty queue is the failure it looks like, not a playlist of length zero.
    #[tokio::test]
    async fn an_empty_queue_is_treated_as_the_failure_it_is() {
        let plex = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/playQueues"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "MediaContainer": { "playQueueID": 7, "playQueueTotalCount": 0 }
            })))
            .mount(&plex)
            .await;

        assert!(
            against(&plex)
                .queue(
                    &Follow::Siblings {
                        id: "100".into(),
                        queue: Queue::Video,
                    },
                    "102",
                )
                .await
                .is_err(),
            "an empty queue means the item plays on its own, not that nothing plays"
        );
    }

    /// Without a machine identifier there is no URI to ask with, and asking anyway is
    /// answered with an empty queue, so it is refused before the round trip.
    #[tokio::test]
    async fn a_server_that_never_said_its_name_is_not_asked_for_a_queue() {
        let plex = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/playQueues"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&plex)
            .await;

        let anonymous = Server::new(
            Http::new("shelfmpv-test").expect("client"),
            plex.uri(),
            "token".into(),
            None,
        );
        assert!(anonymous
            .queue(
                &Follow::Siblings {
                    id: "100".into(),
                    queue: Queue::Video,
                },
                "102",
            )
            .await
            .is_err());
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

    /// A session the server does not hold is already as stopped as it will get.
    #[tokio::test]
    async fn stopping_a_conversion_the_server_does_not_hold_is_no_failure() {
        let plex = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/video/:/transcode/universal/stop"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&plex)
            .await;

        against(&plex)
            .stop(&Session::new("abc-123", "video"))
            .await
            .expect("nothing was left to stop");
    }

    /// Any other refusal is still one, so a conversion that is left running is heard of.
    #[tokio::test]
    async fn a_conversion_the_server_refuses_to_stop_is_a_failure() {
        let plex = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/video/:/transcode/universal/stop"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&plex)
            .await;

        against(&plex)
            .stop(&Session::new("abc-123", "video"))
            .await
            .expect_err("the conversion may still be running");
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
            .stop(&Session::new("abc-123", "video"))
            .await
            .expect("the server took it");
    }

    /// Unless a ceiling was asked for, the file itself, by its own url, with no
    /// conversion to clean up afterwards.
    #[tokio::test]
    async fn the_file_itself_is_fetched_directly_and_leaves_nothing_behind() {
        let playable = somewhere()
            .follower(&asking("video", "901", 0, 0, Quality::Original))
            .await
            .expect("nothing to ask about");

        assert_eq!(playable.url, "http://server:32400/library/parts/2/file.mkv");
        assert_eq!(playable.method, Method::Direct);
        assert_eq!(
            playable.session, None,
            "nothing started, so nothing to stop"
        );
        assert_eq!(
            playable.headers,
            ["X-Plex-Token: token"],
            "a file played as it is was never agreed as a profile at all"
        );
    }

    /// A ceiling makes it a conversion, named up front so that it is ours to end, and
    /// fetched under the profile it was agreed as: mpv fetches the playlist and every
    /// segment itself, and the server answers those as whatever the request claims to be.
    #[tokio::test]
    async fn a_ceiling_turns_it_into_a_conversion_it_names_and_claims_a_profile_for() {
        let playable = somewhere()
            .follower(&asking("video", "901", 0, 0, "4 Mbps".parse().unwrap()))
            .await
            .expect("nothing to ask about");

        let session = playable.session.clone().expect("a conversion is named");
        assert_eq!(playable.method, Method::Transcode);
        assert!(
            playable
                .url
                .contains("/video/:/transcode/universal/start.m3u8"),
            "{}",
            playable.url
        );
        assert!(
            playable.url.contains(&format!("session={}", session.id())),
            "{}",
            playable.url
        );
        assert!(
            playable.url.contains("maxVideoBitrate=4000"),
            "{}",
            playable.url
        );
        assert_eq!(
            playable.headers,
            [
                "X-Plex-Token: token",
                "X-Plex-Client-Profile-Name: Plex Home Theater"
            ]
        );
    }

    /// mpv is handed the whole queue at once and each item is its own conversion, so two
    /// of them sharing a name would have one stopping the other's stream.
    #[tokio::test]
    async fn every_conversion_is_named_separately() {
        let server = somewhere();
        let four: Quality = "4 Mbps".parse().unwrap();
        let one = server
            .follower(&asking("video", "901", 0, 0, four))
            .await
            .expect("nothing to ask about");
        let two = server
            .follower(&asking("video", "901", 0, 0, four))
            .await
            .expect("nothing to ask about");

        assert_ne!(one.session, two.session);
        assert_ne!(one.url, two.url);
    }

    /// The whole point of asking first: something that cannot be played says so, instead
    /// of being found out by an mpv that appears and dies a second later.
    #[tokio::test]
    async fn a_file_the_server_refuses_is_never_settled_on() {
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

        let error = against(&plex)
            .resolve(&asking("video", "901", 0, 0, Quality::Original))
            .await
            .expect_err("a stated refusal should stop playback");
        assert_eq!(error.to_string(), "App cannot direct play this item.");
    }

    /// A server too old to answer, or answering in a shape we cannot read, is no reason
    /// to refuse: opening the file without asking at all is what this always used to do.
    #[tokio::test]
    async fn a_server_that_cannot_be_asked_is_still_played_from() {
        let plex = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/video/:/transcode/universal/decision"))
            .respond_with(ResponseTemplate::new(400))
            .mount(&plex)
            .await;

        against(&plex)
            .resolve(&asking("video", "901", 0, 0, Quality::Original))
            .await
            .expect("a server that cannot answer must not block playback");
    }

    /// The server's own order, as a real one sends it: Music ahead of Shows.
    #[test]
    fn library_shelves_follow_the_library_list_and_the_rest_stay_put() {
        let mut hubs = Container::parse(
            r#"{"MediaContainer":{"Hub":[
                {"hubIdentifier":"home.continue"},
                {"hubIdentifier":"movie.recentlyadded.1"},
                {"hubIdentifier":"music.recent.added.3"},
                {"hubIdentifier":"tv.recentlyadded.2"},
                {"hubIdentifier":"home.playlists"}
            ]}}"#,
        )
        .unwrap()
        .hubs;
        let sections = super::super::sections(
            r#"{"MediaContainer":{"Directory":[
                {"key":"1","title":"Movies"},{"key":"2","title":"TV Shows"},
                {"key":"3","title":"Music"}
            ]}}"#,
        )
        .unwrap();

        in_library_order(&mut hubs, &sections);

        let order: Vec<_> = hubs
            .iter()
            .map(|hub| hub.hub_identifier.as_deref())
            .collect();
        assert_eq!(
            order,
            [
                Some("home.continue"),
                Some("movie.recentlyadded.1"),
                Some("tv.recentlyadded.2"),
                Some("music.recent.added.3"),
                Some("home.playlists"),
            ]
        );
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

        let shelves = against(&plex).promoted(12).await.expect("the shelves");
        assert_eq!(shelves.len(), 1);
        assert!(shelves[0].is_called("home.ondeck"));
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
