use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT};
use reqwest::{Method, RequestBuilder};
use serde::Deserialize;

use super::models::{Envelope, MediaContainer};

pub const PLEX_TV: &str = "https://plex.tv";
pub const PRODUCT: &str = "plexmpv";

/// Intro and credit markers are left out unless asked for. Undocumented, and honoured
/// only on `/library/metadata/{ids}` - the same parameter on `/children` is ignored
/// silently, which is why markers cannot be collected while loading a season.
const MARKERS: &str = "?includeMarkers=1";

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// A LAN address either answers at once or is not there at all, so waiting the full probe
/// timeout on one only delays reaching the remote address that does work.
const LOCAL_PROBE_TIMEOUT: Duration = Duration::from_millis(500);
/// Deliberately shorter than a fresh probe: if a remembered address has gone away,
/// rediscovering costs about a second, so waiting longer than that to find out is worse
/// than just asking plex.tv again.
const CACHED_TIMEOUT: Duration = Duration::from_millis(1500);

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
    pub async fn reachable(&self, base: &str, token: &str) -> bool {
        self.get(&format!("{base}/identity"))
            .header("X-Plex-Token", token)
            .timeout(CACHED_TIMEOUT)
            .send()
            .await
            .is_ok_and(|response| response.status().is_success())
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
                    Ok(response) if response.status().is_success() => Ok(base),
                    Ok(response) => Err(anyhow!("{base} returned HTTP {}", response.status())),
                    Err(e) => Err(anyhow!("{base}: {e}")),
                }
            }));
        }

        let mut last_error = None;
        for index in 0..probes.len() {
            let settled = (&mut probes[index]).await;
            match settled {
                Ok(Ok(base)) => {
                    for outstanding in &probes[index + 1..] {
                        outstanding.abort();
                    }
                    tracing::debug!(uri = %base, "connected");
                    return Ok(Server::new(self.clone(), base, token));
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

/// A reachable Plex Media Server, bound to the token that server accepts.
#[derive(Debug, Clone)]
pub struct Server {
    http: Http,
    pub base: String,
    token: String,
}

/// Slice of a paginated container, sent via `X-Plex-Container-*` request headers.
#[derive(Debug, Clone, Copy)]
pub struct Page {
    pub start: i64,
    pub size: i64,
}

impl Server {
    pub fn new(http: Http, base: String, token: String) -> Self {
        Self { http, base, token }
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

        let body = request
            .send()
            .await
            .with_context(|| format!("GET {path}"))?
            .error_for_status()?
            .text()
            .await?;

        let envelope: Envelope = serde_json::from_str(&body)
            .with_context(|| format!("parsing MediaContainer from {path}"))?;
        Ok(envelope.media_container)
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
        );

        assert_eq!(
            server.part_url("/library/parts/1/2/file.mkv"),
            "https://example.plex.direct:32400/library/parts/1/2/file.mkv"
        );
        assert_eq!(server.auth_header(), "X-Plex-Token: SECRET");
    }
}
