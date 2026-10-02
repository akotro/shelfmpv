use std::time::Duration;

use anyhow::{bail, Context, Result};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT};
use reqwest::{Method as Verb, RequestBuilder};
use serde::de::DeserializeOwned;
use serde::Deserialize;

use super::wire::{self, Me, PublicInfo, QueryResult};
use crate::media::{Art, Listing, Page, PageItems, Section, Shelf};

/// What the server is told this client is called. Jellyfin shows it in its dashboard
/// beside the device name, and keys nothing on it.
pub const CLIENT: &str = "shelfmpv";

/// What a listing asks for beyond what every item carries. Cheap things only: the
/// counts a row shows, and when the item arrived, which a list query leaves out and a
/// single-item route would have sent. Nothing is named that nothing reads: every field
/// is work for the server on every row.
///
/// `UserData` is deliberately not named. It is not a field at all but its own parameter,
/// on by default, and naming it here would read as if it were doing something.
const LISTING_FIELDS: &str = "RecursiveItemCount,ChildCount,DateCreated";
/// A listing that also says what each file is. `MediaSources` forces the server to resolve
/// every item's files, which on a long list turns one query into hundreds - so this is only
/// ever asked for a bounded list, never as the shape of a listing.
pub(super) const DESCRIBED_FIELDS: &str =
    "RecursiveItemCount,ChildCount,DateCreated,MediaSources,MediaStreams";
/// Everything the detail panel draws.
const FULL_FIELDS: &str =
    "RecursiveItemCount,ChildCount,DateCreated,MediaSources,MediaStreams,Overview,Path,Genres,Studios";
/// Which image tags to send. This whitelists the *tags*, so it has to name the whole of
/// the fallback chain: a type left out looks exactly like an image that does not exist.
const IMAGE_TYPES: &str = "Primary,Backdrop,Thumb";

/// Where every playlist is listed, as home's way in to them.
const PLAYLISTS: &str = "/Items?includeItemTypes=Playlist&recursive=true&sortBy=SortName";
/// Everything playing on the server. A key rather than only a route because
/// `src/app/keys.rs` recognises home's heading by comparing against it.
const SESSIONS: &str = "/Sessions";
/// How recently a client must have been heard from to count as a session. The server's
/// own dashboard uses the same window.
const ACTIVE_WITHIN_SECS: &str = "960";

/// Widths posters are asked for at. The server caches every exact size it is asked for, so
/// asking for whatever the terminal happens to measure would store a fresh copy of every
/// poster at every step of a resize. Rounding up to one of these keeps a resize free.
const WIDTHS: [u32; 8] = [160, 240, 320, 480, 640, 960, 1280, 1920];

/// A server that is there answers `/System/Info/Public` at once. Waiting long on one that
/// does not only delays telling the viewer so.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// How many of each kind of thing a search brings back. Asked per kind, because the
/// server does not interleave kinds and one shared budget is spent on whichever matches
/// most - a term matching many episodes would push every film off the end.
const SEARCH_LIMIT: &str = "10";
/// What a search looks among, and what each group is called.
const SEARCHED: [(&str, &str); 7] = [
    ("Movie", "Movies"),
    ("Series", "Shows"),
    ("Episode", "Episodes"),
    ("MusicArtist", "Artists"),
    ("MusicAlbum", "Albums"),
    ("Audio", "Tracks"),
    ("Playlist", "Playlists"),
];

/// The shared HTTP client, and what this installation says it is on every request.
#[derive(Debug, Clone)]
pub struct Http {
    client: reqwest::Client,
    client_id: String,
    device: String,
}

impl Http {
    pub fn new(client_id: &str) -> Result<Self> {
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let client = reqwest::Client::builder()
            .default_headers(headers)
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            client,
            client_id: client_id.to_string(),
            device: gethostname::gethostname().to_string_lossy().into_owned(),
        })
    }

    /// What the server knows this player by, and files its conversions under.
    pub(super) fn device_id(&self) -> &str {
        &self.client_id
    }

    /// The one header Jellyfin reads everything about a client off, token included.
    ///
    /// `DeviceId` is the same stable id Plex is given, because Jellyfin attributes
    /// sessions and watch state to it the same way. Values are percent-encoded, as
    /// Jellyfin's own clients do, so a hostname with a quote in it cannot end the field.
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

    /// What the server at `base` says it is, which is also the proof that it is there.
    /// Answers without signing in.
    ///
    /// The address it reports for itself is not read: behind a proxy it is loopback, and
    /// the only address known to work is the one that was just used.
    pub async fn info(&self, base: &str) -> Result<PublicInfo> {
        let url = format!("{base}/System/Info/Public");
        self.request(Verb::GET, &url, None)
            .timeout(PROBE_TIMEOUT)
            .send()
            .await
            .with_context(|| format!("no Jellyfin server answered at {base}"))?
            .error_for_status()
            .with_context(|| format!("{base} answered, but not as a Jellyfin server"))?
            .json()
            .await
            .with_context(|| format!("{base} answered, but not as a Jellyfin server"))
    }
}

/// A Jellyfin server, signed in to as one user.
#[derive(Debug, Clone)]
pub struct Server {
    http: Http,
    pub base: String,
    /// The server's own id, from `/System/Info/Public`.
    pub id: String,
    pub(super) user_id: String,
    pub(super) token: String,
    /// Whether to offer this player to controllers. Off until the server is made
    /// castable, so a player run with casting turned off is in nobody's cast menu.
    pub(crate) casting: bool,
}

/// A library's id, carrying what the library holds.
///
/// Only a library's root says what it holds, and a query that names no type costs the
/// server seconds - it builds a folder's user data by walking everything underneath. So
/// the kind is learned once, from `/UserViews`, and travels in the id the app hands back
/// rather than being asked for again on every page.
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
            // An id somebody typed by hand, without the kind. Treated as a mixed library,
            // which names both types rather than none.
            None => Self {
                collection: "",
                id: section,
            },
        }
    }
}

/// How a library of a given kind is listed: by the one type it holds, or - for music,
/// whose artists live outside any library folder - through the artists route.
pub(super) enum Shape {
    Typed(&'static str),
    Artists,
}

/// What a library holds, from its `CollectionType`. `None` for the kinds there is nothing
/// to browse in here yet: playlists (home has its own way in), collections, live TV,
/// books and photos.
pub(super) fn shape(collection: &str) -> Option<Shape> {
    Some(match collection {
        "movies" => Shape::Typed("Movie"),
        "tvshows" => Shape::Typed("Series"),
        "music" => Shape::Artists,
        "musicvideos" => Shape::Typed("MusicVideo"),
        "homevideos" => Shape::Typed("Video"),
        // A library with no collection type holds whatever was put in it.
        "" | "mixed" => Shape::Typed("Movie,Series"),
        _ => return None,
    })
}

/// The kind a library is shown as, in the words Plex's libraries use.
fn section_kind(collection: &str) -> &'static str {
    match collection {
        "tvshows" => "show",
        "music" => "artist",
        _ => "movie",
    }
}

/// Either shape a list comes back in. Most routes answer with a query result, but
/// `/Items/Latest` answers with a bare array.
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

/// Round a requested size up to one the server has probably already made.
fn quantised(pixels: u32) -> u32 {
    WIDTHS
        .into_iter()
        .find(|&width| width >= pixels)
        .unwrap_or(WIDTHS[WIDTHS.len() - 1])
}

impl Server {
    /// Offer this player to controllers, under this name. The name is the device's own,
    /// which is what Jellyfin shows a session as, so it is also what every other request
    /// from here now calls itself.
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

    /// The header every request is let in by, for handing to mpv.
    pub(super) fn authorization(&self) -> String {
        self.http.authorization(Some(&self.token))
    }

    /// A GET scoped to this user, asking for what a listing row draws.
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
            // Items routinely carry five or ten backdrops, and one is all anyone draws.
            ("imageTypeLimit", "1"),
        ]);
        if let Some(page) = page {
            request = request.query(&[("startIndex", page.start), ("limit", page.size)]);
        }
        request
    }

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

    /// One item, as the server describes it alone. Single-item routes send every field
    /// without being asked.
    async fn item(&self, id: &str) -> Result<wire::Item> {
        let path = format!("/Items/{id}");
        Self::read(self.get(&path).query(&[("userId", &self.user_id)]), &path).await
    }

    pub async fn raw(&self, path: &str) -> Result<serde_json::Value> {
        Self::read(self.get(path), path).await
    }

    /// What the server's administrator named it.
    pub async fn name(&self) -> Result<Option<String>> {
        Ok(self.http.info(&self.base).await?.server_name)
    }

    /// The viewer's libraries, each carrying in its id what it holds.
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
                })
            })
            .collect())
    }

    pub async fn section_items(&self, section: &str, page: Page) -> Result<PageItems> {
        let request = self.library(section, Some(page), ("SortName", "Ascending"))?;
        let result: QueryResult = Self::read(request, "/Items").await?;
        Ok(result.page())
    }

    /// A library's items in the order named, as `sortBy` and `sortOrder` spell it, ready
    /// for a narrowing to be added.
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

    /// Jellyfin has no shelves of its own on a library, only the items. The library screen
    /// shows those alone, which is also what it does for a Plex library with no hubs.
    pub async fn section_hubs(&self, _section: &str) -> Result<Vec<Shelf>> {
        Ok(Vec::new())
    }

    /// Open a list this backend named. What is inside the handle is a path and query of
    /// our own making, so it is sent back as it is, with the user and paging added.
    pub async fn listing(&self, listing: &Listing, page: Option<Page>) -> Result<PageItems> {
        self.page(listing.as_str(), LISTING_FIELDS, page).await
    }

    pub fn playlists_listing(&self) -> Listing {
        Listing::new(PLAYLISTS)
    }

    pub fn sessions_listing(&self) -> Listing {
        Listing::new(SESSIONS)
    }

    /// Whatever sits at an address this server handed out.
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

    /// Several items in one request. Also the route to trust after marking something:
    /// the per-item routes have been seen answering with user data from before a mark
    /// that the list routes already show.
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

    /// The same, saying what each file is. For an album, whose tracks' files are the only
    /// way to say what it is made of. Bounded by being one item's children.
    pub async fn children_described(&self, id: &str) -> Result<PageItems> {
        self.children_with(id, DESCRIBED_FIELDS).await
    }

    /// What sits under an item. Which route that is depends on what the item is, so it is
    /// asked for first; the answer also titles the page.
    ///
    /// Television goes through `/Shows`, which knows aired order and where the specials go
    /// - a generic listing sorted by hand would not.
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
            // An album's tracks, a folder's contents. Sorted by disc and track, since a
            // generic listing has no order of its own.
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

    /// A playlist's items, in the playlist's order - which is the playlist, so nothing
    /// here sorts it.
    pub async fn playlist(&self, id: &str, page: Option<Page>) -> Result<PageItems> {
        self.page(&format!("/Playlists/{id}/Items"), LISTING_FIELDS, page)
            .await
    }

    /// Everything playing on the server, anybody's.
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

    /// Part-watched video. With no `parentId`, so the server applies the viewer's own
    /// choice of which libraries to leave off home.
    pub async fn continue_watching(&self) -> Result<PageItems> {
        let request = self
            .listing_request("/UserItems/Resume", LISTING_FIELDS, None)
            .query(&[("mediaTypes", "Video"), ("limit", "24")]);
        let result: QueryResult = Self::read(request, "/UserItems/Resume").await?;
        Ok(result.page())
    }

    pub async fn recently_added(&self, page: Page) -> Result<PageItems> {
        let request = self
            .listing_request("/Items", LISTING_FIELDS, Some(page))
            .query(&[
                ("includeItemTypes", "Movie,Episode,MusicAlbum"),
                ("recursive", "true"),
                ("sortBy", "DateCreated"),
                ("sortOrder", "Descending"),
            ]);
        let result: QueryResult = Self::read(request, "/Items").await?;
        Ok(result.page())
    }

    /// Home's shelves. Jellyfin has no opinion about what home holds, so this is ours:
    /// Continue Watching, Next Up, and what is new in each library, the way Jellyfin's own
    /// clients lay it out.
    ///
    /// Each shelf answers to a stable name for `hide_shelves`: `continue`, `nextup`, and
    /// `latest.` followed by the library's name or id.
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
        // Home is worth drawing without the list of what to leave off it.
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
                    // What is new in music is albums, which is also what Latest groups
                    // tracks into.
                    Shape::Artists => "MusicAlbum",
                };
                Some((view.id?, view.name, types))
            })
            .filter(|(id, _, _)| !excluded.contains(id))
            .collect();

        // One request per library, all at once, so a slow one delays home by its own time
        // rather than by everyone's.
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

    /// One group per kind of thing, each asked for on its own so no kind crowds out the
    /// others. Real items, unlike `/Search/Hints`.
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

    /// A url mpv can open for a file the server named. Jellyfin names them by path.
    ///
    /// A subtitle held on another server entirely is named by its whole url already.
    pub fn file_url(&self, path: &str) -> String {
        if path.contains("://") {
            return path.to_string();
        }
        format!("{}{path}", self.base)
    }

    /// Artwork at a width the server has probably made before. Only a width: fitting the
    /// frame by filling it forces a re-encode of the whole image, and cropping is done here
    /// anyway. The larger side is what is asked for, so a tall frame is never short.
    pub async fn photo(&self, art: &Art, width: u32, height: u32) -> Result<Vec<u8>> {
        let path = art.as_str();
        let bytes = self
            .get(path)
            .query(&[("maxWidth", quantised(width.max(height))), ("quality", 90)])
            .send()
            .await
            .with_context(|| format!("GET {path}"))?
            .error_for_status()?
            .bytes()
            .await?;
        Ok(bytes.to_vec())
    }

    /// Marking watched also forgets how far in the viewer was, and unmarking clears the
    /// play count and when it was last played too - fuller than either name suggests, but
    /// near enough to Plex's scrobble and unscrobble that one verb serves both.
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

/// Run every request at once and collect the answers in the order asked. Home's Latest
/// rows and search's groups are each several independent requests, and nothing is gained
/// by waiting on one before sending the next.
///
/// Spawned rather than merely created: a request is not sent until something polls it,
/// so awaiting a list of them in turn would send them in turn.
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
