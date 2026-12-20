use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT};
use reqwest::{redirect::Policy, Method as Verb, RequestBuilder, StatusCode, Url};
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

// Only honoured on `/library/metadata/{ids}`; Plex silently ignores it on `/children`.
const MARKERS: &str = "?includeMarkers=1";

const PLAYLISTS: &str = "/playlists/all?type=15&sort=lastViewedAt:desc&playlistType=video,audio";

const SESSIONS: &str = "/status/sessions";

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const LOCAL_PROBE_TIMEOUT: Duration = Duration::from_millis(500);
const CACHED_TIMEOUT: Duration = Duration::from_millis(1500);
const QUEUE_WINDOW: i64 = 500;
// Plex answers a profile name it does not know with a bare 400, so this cannot be our
// own product name; `Generic` is the profile that claims the least.
const PROFILE: &str = "Generic";
// `Generic` cannot convert - the server answers `2000 neither direct play nor direct
// stream`. This profile converts keeping 5.1 as aac, where Chrome and Roku downmix to stereo.
const CONVERTING_PROFILE: &str = "Plex Home Theater";
const DIRECT_PLAY_OK: i64 = 1000;
const CONVERSION_OK: i64 = 1001;
const SEGMENT_SECS: i64 = 3;

#[derive(Debug, Clone)]
pub struct Http {
    client: reqwest::Client,
    plex_tv: String,
}

fn same_origin(from: &Url, to: &Url) -> bool {
    matches!(to.scheme(), "http" | "https") && from.origin() == to.origin()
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
            .redirect(Policy::custom(|attempt| {
                if attempt
                    .previous()
                    .first()
                    .is_some_and(|from| same_origin(from, attempt.url()))
                {
                    Policy::default().redirect(attempt)
                } else {
                    attempt.error("refusing cross-origin Plex redirect")
                }
            }))
            .dns_resolver(std::sync::Arc::new(PlexDirect))
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .build()?;

        Ok(Self {
            client,
            plex_tv: std::env::var("SHELFMPV_PLEX_TV").unwrap_or_else(|_| PLEX_TV.to_string()),
        })
    }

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

    #[tracing::instrument(level = "debug", skip_all, fields(%base))]
    pub async fn identify(&self, base: &str, token: &str) -> Option<Container> {
        let response = self
            .get(&format!("{base}/identity"))
            .header("X-Plex-Token", token)
            .timeout(CACHED_TIMEOUT)
            .send()
            .await
            .ok()?;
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

        let mut connections: Vec<&Connection> = resource.connections.iter().collect();
        connections.sort_by(|a, b| a.rank().cmp(&b.rank()).then(a.uri.cmp(&b.uri)));

        if connections.is_empty() {
            bail!("server '{}' advertises no connections", resource.name);
        }

        // All probes start at once but are read back in rank order, so a slow local
        // address still beats a quick relay.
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

fn encode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn queued(container: Container) -> Queued {
    Queued {
        named: container.play_queue_id.map(|id| Built {
            id,
            // Queues start at version 1; a missing version is still a valid queue.
            version: container.play_queue_version.unwrap_or(1),
        }),
        items: container.page().items,
        chosen: None,
    }
}

fn queue_name(queue: Queue) -> &'static str {
    match queue {
        Queue::Audio => "audio",
        Queue::Video => "video",
    }
}

impl Wanted<'_> {
    fn path(&self) -> String {
        encode(&format!("/library/metadata/{}", self.id))
    }

    fn query(&self) -> String {
        let mut query = format!(
            "path={}&mediaIndex={}&partIndex={}",
            self.path(),
            self.media_index,
            self.part_index
        );
        match self.quality.rung() {
            None => query.push_str("&directPlay=1"),
            Some(rung) => {
                query.push_str(&format!(
                    "&directPlay=0&directStream=1&protocol=hls&fastSeek=1&maxVideoBitrate={}&videoResolution={}",
                    rung.kbps, rung.resolution
                ));
                match &self.subtitle {
                    Some(id) => query.push_str(&format!("&subtitles=burn&subtitleStreamID={id}")),
                    None => query.push_str("&subtitles=none"),
                }
            }
        }
        query
    }

    fn profile(&self) -> &'static str {
        match self.quality.converts() {
            true => CONVERTING_PROFILE,
            false => PROFILE,
        }
    }
}

struct Decision {
    code: Option<i64>,
    text: Option<String>,
}

impl Decision {
    // With `hasMDE` the verdict arrives in the `mde` fields; `general` is the answer to
    // the profile's question, not ours.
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

    fn allows(&self, quality: &Quality) -> bool {
        self.code.is_none_or(|code| {
            code == DIRECT_PLAY_OK || (quality.converts() && code == CONVERSION_OK)
        })
    }

    fn refusal(&self) -> String {
        match (&self.text, self.code) {
            (Some(text), _) => text.clone(),
            (None, Some(code)) => format!("the server would not play this (code {code})"),
            (None, None) => "the server would not play this".to_string(),
        }
    }
}

// A body that cannot be parsed still came from a server that answered, so unreadable
// means "nothing to say", not "not there".
fn identity(body: &str) -> Option<Container> {
    match serde_json::from_str::<Envelope>(body) {
        Ok(envelope) => Some(envelope.media_container),
        Err(e) => {
            tracing::debug!("a server answered /identity with something unreadable: {e}");
            Some(Container::default())
        }
    }
}

#[derive(Debug, Clone)]
pub struct Server {
    http: Http,
    pub base: String,
    token: String,
    machine_id: Option<String>,
}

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

    pub fn url(&self, path: &str) -> Result<String> {
        if !path.starts_with('/')
            || path.starts_with("//")
            || path.contains('\\')
            || path.chars().any(char::is_control)
        {
            bail!("expected a Plex server path");
        }
        Ok(format!("{}{path}", self.base.trim_end_matches('/')))
    }

    pub fn request(&self, method: Verb, path: &str) -> Result<RequestBuilder> {
        Ok(self
            .http
            .request(method, &self.url(path)?)
            .header("X-Plex-Token", &self.token))
    }

    pub fn get(&self, path: &str) -> Result<RequestBuilder> {
        self.request(Verb::GET, path)
    }

    pub async fn listing(&self, listing: &Listing, page: Option<Page>) -> Result<PageItems> {
        Ok(self.container(listing.as_str(), page).await?.page())
    }

    pub fn playlists_listing(&self) -> Listing {
        Listing::new(PLAYLISTS)
    }

    /// `src/app/keys.rs` compares against this path, so both spellings must stay in sync.
    pub fn sessions_listing(&self) -> Listing {
        Listing::new(SESSIONS)
    }

    pub async fn container(&self, path: &str, page: Option<Page>) -> Result<Container> {
        let mut request = self.get(path)?;
        if let Some(page) = page {
            request = request
                .header("X-Plex-Container-Start", page.start)
                .header("X-Plex-Container-Size", page.size);
        }

        read(request, "GET", path).await
    }

    async fn send(&self, method: Verb, path: &str) -> Result<Container> {
        let verb = method.to_string();
        read(self.request(method, path)?, &verb, path).await
    }

    pub async fn raw(&self, path: &str) -> Result<serde_json::Value> {
        Ok(self
            .get(path)?
            .send()
            .await
            .with_context(|| format!("GET {path}"))?
            .error_for_status()?
            .json()
            .await?)
    }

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

    pub async fn sorts(&self, section: &str) -> Result<Vec<Sort>> {
        Ok(self
            .container(&format!("/library/sections/{section}/sorts"), None)
            .await?
            .sorts())
    }

    pub async fn filters(&self, section: &str) -> Result<Vec<Facet>> {
        Ok(self
            .container(&format!("/library/sections/{section}/filters"), None)
            .await?
            .facets())
    }

    pub async fn letters(&self, section: &str) -> Result<Vec<Letter>> {
        Ok(self
            .container(&format!("/library/sections/{section}/firstCharacter"), None)
            .await?
            .letters())
    }

    pub async fn values(&self, values: &Listing) -> Result<Vec<Choice>> {
        Ok(self.container(values.as_str(), None).await?.choices())
    }

    pub async fn refined(&self, refine: &Refine, page: Option<Page>) -> Result<PageItems> {
        Ok(self.container(&refined_path(refine), page).await?.page())
    }

    pub async fn queue(&self, follow: &Follow, id: &str) -> Result<Queued> {
        let created = match follow {
            Follow::Siblings { id: among, queue } => self.create_queue(*queue, among, id).await,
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
                tracing::warn!("could not read the whole play queue: {e:#}");
                Ok(queued(created))
            }
        }
    }

    // `uri` must name the list and `key` the item within it: naming the item in `uri` is
    // answered literally, with that one file alone. A missing or wrong machine identifier,
    // or a bare `/library/metadata/...` instead of the `server://` URI, is answered with
    // `200` and an empty queue, so the empty check in `create` is load-bearing.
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

    // Without `key` the server starts at the top; `type` cannot be omitted or the server
    // answers `400` rather than guessing it from the playlist.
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

    // `hasMDE` is what makes the answer worth having: without it the server judges the
    // file against the client profile, which refuses much that mpv plays fine.
    async fn decide(&self, wanted: &Wanted<'_>) -> Result<Decision> {
        let path = format!(
            "/{}/:/transcode/universal/decision?hasMDE=1&{}",
            wanted.kind.as_plex(),
            wanted.query()
        );

        let request = self
            .get(&path)?
            .header("X-Plex-Client-Profile-Name", wanted.profile());
        let container = read(request, "GET", &path).await?;
        Ok(Decision::of(&container))
    }

    pub async fn resolve(&self, wanted: &Wanted<'_>) -> Result<Playable> {
        match self.decide(wanted).await {
            Ok(decision) if !decision.allows(&wanted.quality) => bail!("{}", decision.refusal()),
            Ok(_) => {}
            Err(e) => tracing::debug!(id = wanted.id, "could not ask whether this plays: {e:#}"),
        }
        self.settle(wanted)
    }

    pub async fn follower(&self, wanted: &Wanted<'_>) -> Result<Playable> {
        self.settle(wanted)
    }

    fn settle(&self, wanted: &Wanted<'_>) -> Result<Playable> {
        let mut headers = vec![self.auth_header()];
        if let Some(sidecar) = wanted.sidecar {
            if !same_origin(&Url::parse(&self.base)?, &Url::parse(sidecar)?) {
                bail!("refusing cross-origin Plex subtitle");
            }
        }
        let sidecar = wanted.sidecar.map(str::to_string);
        if !wanted.quality.converts() {
            let file = wanted
                .file
                .with_context(|| format!("no playable file for {}", wanted.id))?;
            return Ok(Playable {
                url: self.url(file)?,
                headers,
                session: None,
                method: Method::Direct,
                source: None,
                sidecar,
                reasons: Vec::new(),
            });
        }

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

    // A session left alone holds an encoder open until it times out; a 404 means the
    // session is already gone, which counts as stopped.
    pub async fn stop(&self, session: &Session) -> Result<()> {
        let path = format!(
            "/{}/:/transcode/universal/stop?session={}",
            session.kind(),
            encode(session.id())
        );
        let response = self.get(&path)?.send().await?;
        if response.status() != StatusCode::NOT_FOUND {
            response.error_for_status()?;
        }
        Ok(())
    }

    // mpv fetches the playlist and segments itself, so the profile claim must travel with
    // it, not only with our decision call.
    fn profile_header(&self) -> String {
        format!("X-Plex-Client-Profile-Name: {CONVERTING_PROFILE}")
    }

    // Creating a queue answers with a window onto it (21 of 24 episodes); only `window=`
    // widens it - the paging headers are ignored here.
    async fn play_queue(&self, id: i64) -> Result<Container> {
        self.send(
            Verb::GET,
            &format!("/playQueues/{id}?window={QUEUE_WINDOW}&includeMarkers=1"),
        )
        .await
    }

    pub async fn section_hubs(&self, section: &str) -> Result<Vec<Shelf>> {
        Ok(self
            .container(&format!("/hubs/sections/{section}"), None)
            .await?
            .shelves())
    }

    pub async fn at(&self, path: &str) -> Result<PageItems> {
        Ok(self.container(path, None).await?.page())
    }

    pub async fn metadata(&self, id: &str) -> Result<PageItems> {
        Ok(self
            .container(&format!("/library/metadata/{id}{MARKERS}"), None)
            .await?
            .page())
    }

    pub async fn metadata_many(&self, rating_keys: &[&str]) -> Result<PageItems> {
        Ok(self
            .container(
                &format!("/library/metadata/{}{MARKERS}", rating_keys.join(",")),
                None,
            )
            .await?
            .page())
    }

    pub async fn children(&self, id: &str) -> Result<PageItems> {
        Ok(self
            .container(&format!("/library/metadata/{id}/children"), None)
            .await?
            .page())
    }

    /// `/children` does not answer for playlists, so this cannot share the route above.
    pub async fn playlist(&self, id: &str, page: Option<Page>) -> Result<PageItems> {
        Ok(self
            .container(&format!("/playlists/{id}/items"), page)
            .await?
            .page())
    }

    pub async fn children_described(&self, id: &str) -> Result<PageItems> {
        Ok(self
            .container(
                &format!("/library/metadata/{id}/children?includeElements=Stream"),
                None,
            )
            .await?
            .page())
    }

    pub async fn sessions(&self) -> Result<PageItems> {
        Ok(self.container(SESSIONS, None).await?.page())
    }

    /// The documented path answers with the hub wrapper, not its contents; unwrapped here.
    pub async fn continue_watching(&self) -> Result<PageItems> {
        let mut container = self.container("/hubs/continueWatching", None).await?;
        if let Some(hub) = container.hubs.drain(..).next() {
            container.items = hub.items;
        }
        Ok(container.page())
    }

    pub async fn promoted(&self, count: i64) -> Result<Vec<Shelf>> {
        let path = format!("/hubs/promoted?count={count}");
        let (container, sections) = tokio::join!(self.container(&path, None), self.sections());
        let mut container = container?;
        if let Ok(sections) = sections {
            in_library_order(&mut container.hubs, &sections);
        }
        Ok(container.shelves())
    }

    pub async fn search(&self, query: &str) -> Result<Vec<Shelf>> {
        let path = format!("/hubs/search?query={}&limit=30", encode(query));
        Ok(self.container(&path, None).await?.shelves())
    }

    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn photo(&self, art: &Art, width: u32, height: u32) -> Result<Vec<u8>> {
        let path = format!(
            "/photo/:/transcode?width={width}&height={height}&minSize=1&upscale=1&url={}",
            encode(art.as_str())
        );
        let bytes = self
            .get(&path)?
            .send()
            .await
            .with_context(|| format!("GET {path}"))?
            .error_for_status()?
            .bytes()
            .await?;
        Ok(bytes.to_vec())
    }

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

        self.request(Verb::PUT, &format!("/library/parts/{part_id}"))?
            .query(&query)
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    /// Header rather than url, so the token stays out of mpv's log and window title.
    pub fn auth_header(&self) -> String {
        format!("X-Plex-Token: {}", self.token)
    }
}

fn refined_path(refine: &Refine) -> String {
    // A letter passed as a query parameter is quietly ignored - the whole section comes back.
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
        if sort.descending_by_default {
            path.push_str(":desc");
        }
    }
    path
}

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

// `plex.direct` names spell out their own address (`192-168-1-5.<hash>.plex.direct` is
// 192.168.1.5), so they can be answered without DNS - which routers guarding against
// DNS rebinding refuse. TLS still checks the certificate against the name.
struct PlexDirect;

impl reqwest::dns::Resolve for PlexDirect {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let name = name.as_str().to_string();
        Box::pin(async move {
            if let Some(ip) = plex_direct(&name) {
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

        let untouched = Decision {
            code: Some(DIRECT_PLAY_OK),
            text: None,
        };
        assert!(untouched.allows(&"4 Mbps".parse().unwrap()));
        assert!(untouched.allows(&Quality::Original));
    }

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
            "offset=0",
            "path=%2Flibrary%2Fmetadata%2F10137",
            "mediaIndex=1",
            "partIndex=0",
            "protocol=hls",
            "maxVideoBitrate=4000",
            "videoResolution=1280x720",
            "subtitles=burn",
            "subtitleStreamID=14403",
        ] {
            assert!(url.contains(expected), "{expected} missing from {url}");
        }
    }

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
    fn a_plex_origin_includes_the_scheme_and_effective_port() {
        let base = Url::parse("https://plex.example:443/a").unwrap();
        let allowed = |url| same_origin(&base, &Url::parse(url).unwrap());
        assert!(allowed("https://plex.example/b"));
        assert!(!allowed("http://plex.example:443/b"));
        assert!(!allowed("https://plex.example:8443/b"));
        assert!(!allowed("https://other.example/b"));
    }

    #[test]
    fn plex_playback_keeps_media_and_subtitles_on_the_server() {
        let server = somewhere();
        let mut wanted = asking("video", "901", 0, 0, Quality::Original);
        wanted.sidecar = Some("https://other.example/sub.srt");
        assert!(server.settle(&wanted).is_err());
        wanted.sidecar = Some("http://server:32400/library/streams/1");
        assert!(server.settle(&wanted).is_ok());
        wanted.file = Some("https://other.example/film.mkv");
        assert!(server.settle(&wanted).is_err());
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
            server.url("/library/parts/1/2/file.mkv").unwrap(),
            "https://example.plex.direct:32400/library/parts/1/2/file.mkv"
        );
        assert_eq!(server.auth_header(), "X-Plex-Token: SECRET");
    }
}
