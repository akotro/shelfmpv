use std::time::Duration;

use anyhow::{bail, Context, Result};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT};
use reqwest::{Method as Verb, RequestBuilder};
use serde::de::DeserializeOwned;
use serde::Deserialize;

use super::shown;
use super::wire::{self, Me, PublicInfo, QueryResult};
use crate::media::{Art, Listing, Page, PageItems, Section, Shelf};

pub const CLIENT: &str = "shelfmpv";

const LISTING_FIELDS: &str = "RecursiveItemCount,ChildCount,DateCreated,Overview";
// `MediaSources` makes the server resolve every item's files; only for bounded lists.
pub(super) const DESCRIBED_FIELDS: &str =
    "RecursiveItemCount,ChildCount,DateCreated,MediaSources,MediaStreams";
const FULL_FIELDS: &str =
    "RecursiveItemCount,ChildCount,DateCreated,MediaSources,MediaStreams,Overview,Path,Genres,Studios";
// A type left out looks exactly like an image that does not exist, so the whole
// fallback chain has to be named.
const IMAGE_TYPES: &str = "Primary,Backdrop,Thumb";

const PLAYLISTS: &str = "/Items?includeItemTypes=Playlist&recursive=true&sortBy=SortName";
const SESSIONS: &str = "/Sessions";
const ACTIVE_WITHIN_SECS: &str = "960";

// The server caches every exact size asked for; rounding up keeps a resize free.
const SIZES: [u32; 8] = [160, 240, 320, 480, 640, 960, 1280, 1920];

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

const SEARCH_LIMIT: &str = "10";
const SEARCHED: [(&str, &str); 7] = [
    ("Movie", "Movies"),
    ("Series", "Shows"),
    ("Episode", "Episodes"),
    ("MusicArtist", "Artists"),
    ("MusicAlbum", "Albums"),
    ("Audio", "Tracks"),
    ("Playlist", "Playlists"),
];

#[derive(Debug, Clone)]
pub struct Http {
    client: reqwest::Client,
    client_id: String,
    device: String,
}

impl Http {
    pub fn new(client_id: &str) -> Result<Self> {
        Self::build(client_id, reqwest::redirect::Policy::default())
    }

    pub fn for_login(client_id: &str) -> Result<Self> {
        Self::build(client_id, reqwest::redirect::Policy::none())
    }

    fn build(client_id: &str, redirects: reqwest::redirect::Policy) -> Result<Self> {
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let client = reqwest::Client::builder()
            .default_headers(headers)
            .redirect(redirects)
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            client,
            client_id: client_id.to_string(),
            device: crate::cast::hostname(),
        })
    }

    pub(super) fn device_id(&self) -> &str {
        &self.client_id
    }

    // Percent-encoded, as Jellyfin's own clients do: a quote in a hostname must not end
    // the field.
    pub fn authorization(&self, token: Option<&str>) -> String {
        let quoted = |value: &str| -> String {
            url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
        };
        let mut header = format!(
            "MediaBrowser Client=\"{CLIENT}\", Device=\"{}\", DeviceId=\"{}\", Version=\"{}\"",
            quoted(&self.device),
            quoted(&self.client_id),
            env!("CARGO_PKG_VERSION"),
        );
        if let Some(token) = token {
            header.push_str(&format!(", Token=\"{}\"", quoted(token)));
        }
        header
    }

    pub fn request(&self, method: Verb, url: &str, token: Option<&str>) -> RequestBuilder {
        self.client
            .request(method, url)
            .header("Authorization", self.authorization(token))
    }

    #[tracing::instrument(level = "debug", skip_all, fields(base = %shown(base)))]
    pub async fn info(&self, base: &str) -> Result<PublicInfo> {
        let url = format!("{base}/System/Info/Public");
        self.request(Verb::GET, &url, None)
            .timeout(PROBE_TIMEOUT)
            .send()
            .await
            // An address without a host is in the error whole, credentials included.
            .map_err(reqwest::Error::without_url)
            .with_context(|| format!("no Jellyfin server answered at {}", shown(base)))?
            .error_for_status()
            .with_context(|| format!("{} answered, but not as a Jellyfin server", shown(base)))?
            .json()
            .await
            .with_context(|| format!("{} answered, but not as a Jellyfin server", shown(base)))
    }
}

#[derive(Debug, Clone)]
pub struct Server {
    http: Http,
    pub base: String,
    pub id: String,
    pub(super) user_id: String,
    pub(super) token: String,
    pub(crate) casting: bool,
}

pub(super) struct Library<'a> {
    pub(super) collection: &'a str,
    pub(super) id: &'a str,
}

impl<'a> Library<'a> {
    fn id(collection: &str, id: &str) -> String {
        format!("{collection}:{id}")
    }

    pub(super) fn parse(section: &'a str) -> Self {
        match section.split_once(':') {
            Some((collection, id)) => Self { collection, id },
            None => Self {
                collection: "",
                id: section,
            },
        }
    }
}

pub(super) enum Shape {
    Typed(&'static str),
    Artists,
}

pub(super) fn shape(collection: &str) -> Option<Shape> {
    Some(match collection {
        "movies" => Shape::Typed("Movie"),
        "tvshows" => Shape::Typed("Series"),
        "music" => Shape::Artists,
        "musicvideos" => Shape::Typed("MusicVideo"),
        "homevideos" => Shape::Typed("Video"),
        "" | "mixed" => Shape::Typed("Movie,Series"),
        _ => return None,
    })
}

fn section_kind(collection: &str) -> &'static str {
    match collection {
        "tvshows" => "show",
        "music" => "artist",
        _ => "movie",
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Answer {
    Result(QueryResult),
    Bare(Vec<wire::Item>),
}

impl Answer {
    fn page(self) -> PageItems {
        match self {
            Answer::Result(result) => result.page(),
            Answer::Bare(items) => QueryResult {
                items,
                ..QueryResult::default()
            }
            .page(),
        }
    }
}

fn quantised(pixels: u32) -> u32 {
    SIZES
        .into_iter()
        .find(|&size| size >= pixels)
        .unwrap_or(SIZES[SIZES.len() - 1])
}

impl Server {
    #[must_use]
    pub fn castable(mut self, name: &str) -> Self {
        self.http.device = name.to_string();
        self.casting = true;
        self
    }

    pub fn new(http: Http, base: String, id: String, user_id: String, token: String) -> Self {
        Self {
            casting: false,
            http,
            base,
            id,
            user_id,
            token,
        }
    }

    pub fn http(&self) -> &Http {
        &self.http
    }

    pub fn request(&self, method: Verb, path: &str) -> RequestBuilder {
        self.http
            .request(method, &format!("{}{}", self.base, path), Some(&self.token))
    }

    pub(super) fn get(&self, path: &str) -> RequestBuilder {
        self.request(Verb::GET, path)
    }

    pub(super) fn device_id(&self) -> &str {
        self.http.device_id()
    }

    pub(super) fn authorization(&self) -> String {
        self.http.authorization(Some(&self.token))
    }

    pub(super) fn listing_request(
        &self,
        path: &str,
        fields: &str,
        page: Option<Page>,
    ) -> RequestBuilder {
        let mut request = self.get(path).query(&[
            ("userId", self.user_id.as_str()),
            ("fields", fields),
            ("enableImageTypes", IMAGE_TYPES),
            ("imageTypeLimit", "1"),
        ]);
        if let Some(page) = page {
            request = request.query(&[("startIndex", page.start), ("limit", page.size)]);
        }
        request
    }

    #[tracing::instrument(level = "debug", skip_all, fields(%path))]
    pub(super) async fn read<T: DeserializeOwned>(
        request: RequestBuilder,
        path: &str,
    ) -> Result<T> {
        let body = request
            .send()
            .await
            .with_context(|| format!("GET {path}"))?
            .error_for_status()?
            .text()
            .await?;
        serde_json::from_str(&body).with_context(|| format!("parsing the answer from {path}"))
    }

    async fn page(&self, path: &str, fields: &str, page: Option<Page>) -> Result<PageItems> {
        let answer: Answer = Self::read(self.listing_request(path, fields, page), path).await?;
        Ok(answer.page())
    }

    async fn item(&self, id: &str) -> Result<wire::Item> {
        let path = format!("/Items/{id}");
        Self::read(self.get(&path).query(&[("userId", &self.user_id)]), &path).await
    }

    pub async fn raw(&self, path: &str) -> Result<serde_json::Value> {
        Self::read(self.get(path), path).await
    }

    pub async fn name(&self) -> Result<Option<String>> {
        Ok(self.http.info(&self.base).await?.server_name)
    }

    pub async fn sections(&self) -> Result<Vec<Section>> {
        let views: QueryResult = Self::read(
            self.get("/UserViews").query(&[("userId", &self.user_id)]),
            "/UserViews",
        )
        .await?;
        Ok(views
            .items
            .into_iter()
            .filter_map(|view| {
                let collection = view.collection_type.unwrap_or_default();
                shape(&collection)?;
                Some(Section {
                    id: Library::id(&collection, view.id.as_deref()?),
                    title: view.name.unwrap_or_else(|| "Untitled".into()),
                    kind: section_kind(&collection).into(),
                    home_videos: false,
                })
            })
            .collect())
    }

    pub async fn section_items(&self, section: &str, page: Page) -> Result<PageItems> {
        let request = self.library(section, Some(page), ("SortName", "Ascending"))?;
        let result: QueryResult = Self::read(request, "/Items").await?;
        Ok(result.page())
    }

    pub(super) fn library(
        &self,
        section: &str,
        page: Option<Page>,
        (sort_by, sort_order): (&str, &str),
    ) -> Result<RequestBuilder> {
        let library = Library::parse(section);
        let Some(shape) = shape(library.collection) else {
            bail!(
                "there is nothing to browse in a {} library yet",
                library.collection
            );
        };
        let sort = [("sortBy", sort_by), ("sortOrder", sort_order)];
        Ok(match shape {
            // Recursive only ever with a type: without one, a TV library answers with every
            // episode it holds.
            Shape::Typed(types) => self
                .listing_request("/Items", LISTING_FIELDS, page)
                .query(&[
                    ("parentId", library.id),
                    ("includeItemTypes", types),
                    ("recursive", "true"),
                ])
                .query(&sort),
            Shape::Artists => self
                .listing_request("/Artists/AlbumArtists", LISTING_FIELDS, page)
                .query(&[("parentId", library.id)])
                .query(&sort),
        })
    }

    pub async fn section_hubs(&self, _section: &str) -> Result<Vec<Shelf>> {
        Ok(Vec::new())
    }

    pub async fn listing(&self, listing: &Listing, page: Option<Page>) -> Result<PageItems> {
        self.page(listing.as_str(), LISTING_FIELDS, page).await
    }

    pub fn playlists_listing(&self) -> Listing {
        Listing::new(PLAYLISTS)
    }

    pub fn sessions_listing(&self) -> Listing {
        Listing::new(SESSIONS)
    }

    pub async fn at(&self, path: &str) -> Result<PageItems> {
        self.page(path, LISTING_FIELDS, None).await
    }

    pub async fn metadata(&self, id: &str) -> Result<PageItems> {
        let item = self.item(id).await?;
        Ok(PageItems {
            items: vec![item.into()],
            size: Some(1),
            ..PageItems::default()
        })
    }

    /// The route to trust after marking something: the per-item routes have been seen
    /// answering with user data from before a mark.
    pub async fn metadata_many(&self, ids: &[&str]) -> Result<PageItems> {
        let ids = ids.join(",");
        let request = self
            .listing_request("/Items", FULL_FIELDS, None)
            .query(&[("ids", &ids)]);
        let result: QueryResult = Self::read(request, "/Items").await?;
        Ok(result.page())
    }

    pub async fn children(&self, id: &str) -> Result<PageItems> {
        self.children_with(id, LISTING_FIELDS).await
    }

    pub async fn children_described(&self, id: &str) -> Result<PageItems> {
        self.children_with(id, DESCRIBED_FIELDS).await
    }

    /// `/Shows` knows aired order and where the specials go; a `parentId` listing does not.
    async fn children_with(&self, id: &str, fields: &str) -> Result<PageItems> {
        let parent = self.item(id).await?;
        let request = match parent.kind.as_deref() {
            Some("Series") => self.listing_request(&format!("/Shows/{id}/Seasons"), fields, None),
            Some("Season") => {
                let series = parent.series_id.as_deref().unwrap_or_default();
                self.listing_request(&format!("/Shows/{series}/Episodes"), fields, None)
                    .query(&[("seasonId", id)])
            }
            Some("MusicArtist") => self.listing_request("/Items", fields, None).query(&[
                ("albumArtistIds", id),
                ("includeItemTypes", "MusicAlbum"),
                ("recursive", "true"),
                ("sortBy", "ProductionYear,SortName"),
            ]),
            Some("Playlist") => {
                self.listing_request(&format!("/Playlists/{id}/Items"), fields, None)
            }
            _ => self.listing_request("/Items", fields, None).query(&[
                ("parentId", id),
                ("sortBy", "ParentIndexNumber,IndexNumber,SortName"),
            ]),
        };
        let result: QueryResult = Self::read(request, "/Items").await?;
        let mut page = result.page();
        page.parent_title = parent.series_name.clone().or(parent.album_artist.clone());
        page.title = parent.name;
        Ok(page)
    }

    pub async fn playlist(&self, id: &str, page: Option<Page>) -> Result<PageItems> {
        self.page(&format!("/Playlists/{id}/Items"), LISTING_FIELDS, page)
            .await
    }

    pub async fn sessions(&self) -> Result<PageItems> {
        let request = self
            .get(SESSIONS)
            .query(&[("activeWithinSeconds", ACTIVE_WITHIN_SECS)]);
        let sessions: Vec<wire::Session> = Self::read(request, SESSIONS).await?;
        let items: Vec<_> = sessions
            .into_iter()
            .filter_map(wire::Session::playing)
            .collect();
        Ok(PageItems {
            size: Some(items.len() as i64),
            items,
            ..PageItems::default()
        })
    }

    pub async fn continue_watching(&self) -> Result<PageItems> {
        let request = self
            .listing_request("/UserItems/Resume", LISTING_FIELDS, None)
            .query(&[("mediaTypes", "Video"), ("limit", "24")]);
        let result: QueryResult = Self::read(request, "/UserItems/Resume").await?;
        Ok(result.page())
    }

    pub async fn promoted(&self, count: i64) -> Result<Vec<Shelf>> {
        let limit = count.to_string();
        let next_up_key = "/Shows/NextUp?enableResumable=false";
        let (views, me, next_up) = tokio::join!(
            Self::read::<QueryResult>(
                self.get("/UserViews").query(&[("userId", &self.user_id)]),
                "/UserViews",
            ),
            Self::read::<Me>(self.get("/Users/Me"), "/Users/Me"),
            Self::read::<QueryResult>(
                self.listing_request(next_up_key, LISTING_FIELDS, None)
                    .query(&[("limit", &limit)]),
                "/Shows/NextUp",
            ),
        );
        let excluded = me
            .ok()
            .and_then(|me| me.configuration)
            .map(|config| config.latest_items_excludes)
            .unwrap_or_default();

        let mut shelves = vec![Shelf {
            title: Some("Continue Watching".into()),
            key: None,
            more: false,
            items: Vec::new(),
            names: vec!["home.continue".into(), "continue".into()],
        }];
        let next_up = next_up?.page();
        shelves.push(Shelf {
            title: Some("Next Up".into()),
            key: Some(Listing::new(next_up_key)),
            more: next_up.total() > count,
            items: next_up.items,
            names: vec!["nextup".into()],
        });

        let libraries: Vec<_> = views?
            .items
            .into_iter()
            .filter_map(|view| {
                let types = match shape(view.collection_type.as_deref().unwrap_or_default())? {
                    Shape::Typed(types) => types,
                    Shape::Artists => "MusicAlbum",
                };
                Some((view.id?, view.name, types))
            })
            .filter(|(id, _, _)| !excluded.contains(id))
            .collect();

        let latest = libraries.iter().map(|(id, _, _)| {
            let request = self
                .listing_request("/Items/Latest", LISTING_FIELDS, None)
                .query(&[
                    ("parentId", id.as_str()),
                    ("limit", &limit),
                    ("groupItems", "true"),
                ]);
            Self::read::<Answer>(request, "/Items/Latest")
        });
        let latest = join_all(latest).await;

        for ((id, name, types), answer) in libraries.into_iter().zip(latest) {
            let items = match answer {
                Ok(answer) => answer.page().items,
                Err(e) => {
                    tracing::debug!(library = %id, error = format!("{e:#}"), "latest failed");
                    continue;
                }
            };
            let name = name.unwrap_or_default();
            let key = format!(
                "/Items?parentId={id}&includeItemTypes={types}&recursive=true\
                 &sortBy=DateCreated&sortOrder=Descending"
            );
            shelves.push(Shelf {
                title: Some(format!("Latest in {name}")),
                key: Some(Listing::new(key)),
                more: true,
                items,
                names: vec![format!("latest.{name}"), format!("latest.{id}")],
            });
        }
        Ok(shelves)
    }

    pub async fn search(&self, query: &str) -> Result<Vec<Shelf>> {
        let asks = SEARCHED.iter().map(|(kind, _)| {
            let request = self
                .listing_request("/Items", LISTING_FIELDS, None)
                .query(&[
                    ("searchTerm", query),
                    ("includeItemTypes", kind),
                    ("recursive", "true"),
                    ("limit", SEARCH_LIMIT),
                ]);
            Self::read::<QueryResult>(request, "/Items")
        });
        let answers = join_all(asks).await;

        let mut shelves = Vec::new();
        for ((kind, title), answer) in SEARCHED.iter().zip(answers) {
            let items = answer?.page().items;
            if items.is_empty() {
                continue;
            }
            shelves.push(Shelf {
                title: Some((*title).into()),
                key: None,
                more: false,
                items,
                names: vec![kind.to_ascii_lowercase()],
            });
        }
        Ok(shelves)
    }

    pub fn file_url(&self, path: &str) -> String {
        if path.contains("://") {
            return path.to_string();
        }
        format!("{}{path}", self.base)
    }

    /// Only a height: giving both makes the server re-encode the whole image. The larger
    /// side is asked for, so the picture covers the box whichever way it is turned, as Plex's does.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn photo(&self, art: &Art, width: u32, height: u32) -> Result<reqwest::Response> {
        let path = art.as_str();
        let response = self
            .get(path)
            .query(&[("maxHeight", quantised(width.max(height))), ("quality", 90)])
            .send()
            .await;
        Ok(response
            .with_context(|| format!("GET {path}"))?
            .error_for_status()?)
    }

    pub async fn mark(&self, id: &str, watched: bool) -> Result<()> {
        let method = if watched { Verb::POST } else { Verb::DELETE };
        self.request(method, &format!("/UserPlayedItems/{id}"))
            .query(&[("userId", &self.user_id)])
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }
}

// Spawned, not merely created: a request is not sent until its future is polled, so
// awaiting them in turn would send them in turn.
pub(super) async fn join_all<T, F>(futures: impl IntoIterator<Item = F>) -> Vec<Result<T>>
where
    T: Send + 'static,
    F: std::future::Future<Output = Result<T>> + Send + 'static,
{
    let running: Vec<_> = futures.into_iter().map(tokio::spawn).collect();
    let mut results = Vec::with_capacity(running.len());
    for task in running {
        results.push(task.await.unwrap_or_else(|e| Err(e.into())));
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_round_up_to_a_few_widths() {
        assert_eq!(quantised(1), 160);
        assert_eq!(quantised(160), 160);
        assert_eq!(quantised(161), 240);
        assert_eq!(quantised(5000), 1920);
    }

    #[test]
    fn a_library_id_carries_its_kind_and_survives_a_hand_typed_one() {
        let id = Library::id("tvshows", "abc");
        let library = Library::parse(&id);
        assert_eq!((library.collection, library.id), ("tvshows", "abc"));

        let bare = Library::parse("abc");
        assert_eq!((bare.collection, bare.id), ("", "abc"));
    }
}
