//! Integration tests for the Jellyfin HTTP layer, against a stub server.

use plexmpv::config::{Chosen, Config, JellyfinServer, PlexAccount};
use plexmpv::connect::{reach, Reached};
use plexmpv::jellyfin::{auth, Http, Server};
use plexmpv::media::{Art, Page};
use serde_json::json;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn http() -> Http {
    Http::new("test-client").expect("client builds")
}

fn server(stub: &MockServer) -> Server {
    Server::new(
        http(),
        stub.uri(),
        "server-id".into(),
        "user-1".into(),
        "TOKEN".into(),
    )
}

async fn answer(stub: &MockServer, verb: &str, route: &str, body: serde_json::Value) {
    Mock::given(method(verb))
        .and(path(route))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(stub)
        .await;
}

fn query(request: &Request, key: &str) -> Option<String> {
    request
        .url
        .query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

async fn only_request(stub: &MockServer) -> Request {
    let mut requests = stub.received_requests().await.expect("recorded");
    assert_eq!(requests.len(), 1, "expected exactly one request");
    requests.remove(0)
}

/// Everything about the client rides on one header, token included. `DeviceId` is the
/// installation's id, which is what the server attributes sessions and watch state to.
#[tokio::test]
async fn every_request_says_who_is_asking_in_one_header() {
    let stub = MockServer::start().await;
    answer(&stub, "GET", "/UserViews", json!({ "Items": [] })).await;

    server(&stub).sections().await.expect("lists");

    let request = only_request(&stub).await;
    let header = request.headers["authorization"].to_str().expect("ascii");
    assert!(header.starts_with("MediaBrowser "), "{header}");
    assert!(header.contains(r#"Client="plexmpv""#), "{header}");
    assert!(header.contains(r#"DeviceId="test-client""#), "{header}");
    assert!(header.contains(r#"Token="TOKEN""#), "{header}");
    assert_eq!(query(&request, "userId").as_deref(), Some("user-1"));
}

/// The address the server reports for itself is where it bound, which behind a proxy is
/// loopback. The address that just answered is the one kept.
#[tokio::test]
async fn the_public_info_names_the_server_and_its_own_address_is_ignored() {
    let stub = MockServer::start().await;
    answer(
        &stub,
        "GET",
        "/System/Info/Public",
        json!({
            "Id": "5e33", "ServerName": "pharos", "Version": "12.1.0",
            "LocalAddress": "http://127.0.0.1:8096"
        }),
    )
    .await;

    let info = http().info(&stub.uri()).await.expect("answers");

    assert_eq!(info.id, "5e33");
    assert_eq!(info.server_name.as_deref(), Some("pharos"));
    let header = only_request(&stub).await.headers["authorization"]
        .to_str()
        .expect("ascii")
        .to_string();
    assert!(
        !header.contains("Token="),
        "nobody is signed in yet: {header}"
    );
}

#[tokio::test]
async fn something_that_is_not_jellyfin_says_so() {
    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&stub)
        .await;

    let error = http().info(&stub.uri()).await.expect_err("not jellyfin");
    assert!(
        format!("{error:#}").contains("not as a Jellyfin server"),
        "{error:#}"
    );
}

/// Only libraries there is something to browse in are listed, and each carries what it
/// holds so a page of it never has to ask again.
#[tokio::test]
async fn libraries_carry_what_they_hold_and_the_unbrowsable_are_left_out() {
    let stub = MockServer::start().await;
    answer(
        &stub,
        "GET",
        "/UserViews",
        json!({ "Items": [
            { "Id": "m", "Name": "Films", "CollectionType": "movies" },
            { "Id": "t", "Name": "Television", "CollectionType": "tvshows" },
            { "Id": "a", "Name": "Music", "CollectionType": "music" },
            { "Id": "p", "Name": "Playlists", "CollectionType": "playlists" },
            { "Id": "l", "Name": "Live TV", "CollectionType": "livetv" }
        ]}),
    )
    .await;

    let sections = server(&stub).sections().await.expect("lists");

    let seen: Vec<_> = sections
        .iter()
        .map(|s| (s.id.as_str(), s.title.as_str(), s.kind.as_str()))
        .collect();
    assert_eq!(
        seen,
        [
            ("movies:m", "Films", "movie"),
            ("tvshows:t", "Television", "show"),
            ("music:a", "Music", "artist"),
        ]
    );
}

/// An untyped library query costs the server seconds, and a recursive one with no type
/// answers with every episode. So a library page always names its type.
#[tokio::test]
async fn a_library_page_names_its_type_and_pages_in_the_query() {
    let stub = MockServer::start().await;
    answer(
        &stub,
        "GET",
        "/Items",
        json!({
            "Items": [{ "Id": "9", "Type": "Series", "Name": "Andor" }],
            "TotalRecordCount": 168, "StartIndex": 50
        }),
    )
    .await;

    let page = server(&stub)
        .section_items(
            "tvshows:t",
            Page {
                start: 50,
                size: 25,
            },
        )
        .await
        .expect("pages");

    assert_eq!(page.total(), 168);
    assert_eq!(page.items[0].kind.as_deref(), Some("show"));
    let request = only_request(&stub).await;
    assert_eq!(query(&request, "parentId").as_deref(), Some("t"));
    assert_eq!(
        query(&request, "includeItemTypes").as_deref(),
        Some("Series")
    );
    assert_eq!(query(&request, "recursive").as_deref(), Some("true"));
    assert_eq!(query(&request, "startIndex").as_deref(), Some("50"));
    assert_eq!(query(&request, "limit").as_deref(), Some("25"));
    // The tags have to cover the whole fallback chain, or a missing poster cannot fall
    // back to a backdrop that the server simply did not mention.
    assert_eq!(
        query(&request, "enableImageTypes").as_deref(),
        Some("Primary,Backdrop,Thumb")
    );
    assert!(
        !query(&request, "fields")
            .unwrap_or_default()
            .contains("MediaSources"),
        "a listing never pays for every file being resolved"
    );
}

/// Artists sit outside any library folder, so a music library lists through the artists
/// route rather than by parent.
#[tokio::test]
async fn a_music_library_lists_its_artists() {
    let stub = MockServer::start().await;
    answer(
        &stub,
        "GET",
        "/Artists/AlbumArtists",
        json!({ "Items": [{ "Id": "ar", "Type": "MusicArtist", "Name": "Sine" }], "TotalRecordCount": 1 }),
    )
    .await;

    let page = server(&stub)
        .section_items("music:a", Page { start: 0, size: 50 })
        .await
        .expect("pages");

    assert_eq!(page.items[0].kind.as_deref(), Some("artist"));
    assert_eq!(
        query(&only_request(&stub).await, "parentId").as_deref(),
        Some("a")
    );
}

/// Television goes through `/Shows`, which knows aired order. A season needs its series'
/// id for that, which the season itself is asked for.
#[tokio::test]
async fn a_season_opens_through_its_series() {
    let stub = MockServer::start().await;
    answer(
        &stub,
        "GET",
        "/Items/se1",
        json!({ "Id": "se1", "Type": "Season", "Name": "Season 1", "SeriesId": "s1", "SeriesName": "Andor" }),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/Shows/s1/Episodes"))
        .and(query_param("seasonId", "se1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "Items": [{ "Id": "e1", "Type": "Episode", "Name": "Kassa", "IndexNumber": 1 }]
        })))
        .expect(1)
        .mount(&stub)
        .await;

    let page = server(&stub).children("se1").await.expect("opens");

    assert_eq!(page.title.as_deref(), Some("Season 1"));
    assert_eq!(page.parent_title.as_deref(), Some("Andor"));
    assert_eq!(page.items[0].title.as_deref(), Some("Kassa"));
}

#[tokio::test]
async fn a_series_opens_onto_its_seasons() {
    let stub = MockServer::start().await;
    answer(
        &stub,
        "GET",
        "/Items/s1",
        json!({ "Id": "s1", "Type": "Series", "Name": "Andor" }),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/Shows/s1/Seasons"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "Items": [{ "Id": "se1", "Type": "Season", "Name": "Season 1" }]
        })))
        .expect(1)
        .mount(&stub)
        .await;

    let page = server(&stub).children("s1").await.expect("opens");
    assert_eq!(page.items[0].kind.as_deref(), Some("season"));
}

/// Only an album's own children are ever asked to describe their files - a bounded list,
/// which is the one place that is affordable.
#[tokio::test]
async fn an_album_described_asks_for_its_tracks_files() {
    let stub = MockServer::start().await;
    answer(
        &stub,
        "GET",
        "/Items/al",
        json!({ "Id": "al", "Type": "MusicAlbum", "Name": "Tones" }),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/Items"))
        .and(query_param("parentId", "al"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "Items": [{ "Id": "t1", "Type": "Audio", "Name": "One",
                "MediaSources": [{ "Id": "src", "Container": "flac", "MediaStreams": [
                    { "Type": "Audio", "Index": 0, "Codec": "flac", "BitDepth": 24 }
                ]}] }]
        })))
        .mount(&stub)
        .await;

    let page = server(&stub).children_described("al").await.expect("opens");

    assert_eq!(
        page.items[0].audio_stream().and_then(|s| s.bit_depth),
        Some(24)
    );
    let requests = stub.received_requests().await.expect("recorded");
    let fields = query(&requests[1], "fields").unwrap_or_default();
    assert!(fields.contains("MediaSources"), "{fields}");
}

#[tokio::test]
async fn several_items_are_one_request() {
    let stub = MockServer::start().await;
    answer(
        &stub,
        "GET",
        "/Items",
        json!({ "Items": [{ "Id": "1", "Type": "Movie" }, { "Id": "2", "Type": "Movie" }] }),
    )
    .await;

    let page = server(&stub)
        .metadata_many(&["1", "2"])
        .await
        .expect("fetches");

    assert_eq!(page.items.len(), 2);
    let request = only_request(&stub).await;
    assert_eq!(query(&request, "ids").as_deref(), Some("1,2"));
    assert!(query(&request, "fields")
        .unwrap_or_default()
        .contains("MediaStreams"));
}

/// Home is ours to compose: Continue Watching's place, Next Up, then what is new in each
/// library - except the ones the viewer asked the server to keep off home, which the
/// per-library query does not apply by itself.
#[tokio::test]
async fn home_is_composed_and_honours_the_viewers_exclusions() {
    let stub = MockServer::start().await;
    answer(
        &stub,
        "GET",
        "/UserViews",
        json!({ "Items": [
            { "Id": "m", "Name": "Films", "CollectionType": "movies" },
            { "Id": "k", "Name": "Kids", "CollectionType": "movies" }
        ]}),
    )
    .await;
    answer(
        &stub,
        "GET",
        "/Users/Me",
        json!({ "Configuration": { "LatestItemsExcludes": ["k"] } }),
    )
    .await;
    answer(
        &stub,
        "GET",
        "/Shows/NextUp",
        json!({ "Items": [{ "Id": "e2", "Type": "Episode", "Name": "Next" }], "TotalRecordCount": 1 }),
    )
    .await;
    // A bare array, not a query result.
    Mock::given(method("GET"))
        .and(path("/Items/Latest"))
        .and(query_param("parentId", "m"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!([{ "Id": "n1", "Type": "Movie", "Name": "New" }])),
        )
        .expect(1)
        .mount(&stub)
        .await;

    Mock::given(method("GET"))
        .and(path("/Items/Latest"))
        .and(query_param("parentId", "k"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!([{ "Id": "k1", "Type": "Movie" }])),
        )
        .expect(0)
        .mount(&stub)
        .await;

    let shelves = server(&stub).promoted(12).await.expect("composes");

    let titles: Vec<_> = shelves.iter().filter_map(|s| s.title.as_deref()).collect();
    assert_eq!(titles, ["Continue Watching", "Next Up", "Latest in Films"]);
    assert!(
        shelves[0].is_called("home.continue"),
        "the gap home fills itself"
    );
    assert!(shelves[1].is_called("nextup"));
    assert!(shelves[2].is_called("latest.films"));
    assert_eq!(shelves[2].items[0].title.as_deref(), Some("New"));
    assert!(
        shelves[2].key.is_some(),
        "a heading opens the whole library, newest first"
    );
}

/// A kind that matched nothing is not a heading over nothing.
#[tokio::test]
async fn search_asks_per_kind_and_drops_empty_ones() {
    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/Items"))
        .and(query_param("includeItemTypes", "Movie"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "Items": [{ "Id": "1", "Type": "Movie", "Name": "Stalker" }]
        })))
        .mount(&stub)
        .await;
    Mock::given(method("GET"))
        .and(path("/Items"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "Items": [] })))
        .mount(&stub)
        .await;

    let shelves = server(&stub).search("stalker").await.expect("searches");

    assert_eq!(shelves.len(), 1);
    assert_eq!(shelves[0].title.as_deref(), Some("Movies"));
    let requests = stub.received_requests().await.expect("recorded");
    assert_eq!(requests.len(), 7, "one request per kind");
    assert!(requests
        .iter()
        .all(|r| query(r, "searchTerm").as_deref() == Some("stalker")));
}

#[tokio::test]
async fn an_idle_client_is_not_listed_as_playing() {
    let stub = MockServer::start().await;
    answer(
        &stub,
        "GET",
        "/Sessions",
        json!([
            { "UserName": "ana", "DeviceName": "Firefox", "Client": "Jellyfin Web",
              "NowPlayingItem": { "Id": "m1", "Type": "Movie", "Name": "Stalker" } },
            { "UserName": "bo", "DeviceName": "Phone", "Client": "Android" }
        ]),
    )
    .await;

    let page = server(&stub).sessions().await.expect("lists");

    assert_eq!(page.items.len(), 1);
    assert!(page.items[0].is_session());
}

#[tokio::test]
async fn marking_is_a_post_and_unmarking_a_delete() {
    let stub = MockServer::start().await;
    for verb in ["POST", "DELETE"] {
        Mock::given(method(verb))
            .and(path("/UserPlayedItems/m1"))
            .and(query_param("userId", "user-1"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({ "Played": verb == "POST" })),
            )
            .expect(1)
            .mount(&stub)
            .await;
    }

    server(&stub).mark("m1", true).await.expect("marks");
    server(&stub).mark("m1", false).await.expect("unmarks");
}

/// The server keeps a copy of every exact size asked for, so sizes are rounded to a few.
#[tokio::test]
async fn artwork_is_asked_for_at_a_rounded_width() {
    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/Items/m1/Images/Primary"))
        .and(query_param("tag", "abc"))
        .and(query_param("maxWidth", "480"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"jpeg".to_vec()))
        .expect(1)
        .mount(&stub)
        .await;

    let bytes = server(&stub)
        .photo(&Art::new("/Items/m1/Images/Primary?tag=abc"), 300, 450)
        .await
        .expect("fetches");
    assert_eq!(bytes, b"jpeg");
}

/// QuickConnect is polled until approved, then traded for a token.
#[tokio::test]
async fn quick_connect_waits_for_approval_then_signs_in() {
    let stub = MockServer::start().await;
    answer(
        &stub,
        "POST",
        "/QuickConnect/Initiate",
        json!({ "Code": "123456", "Secret": "s3cret" }),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/QuickConnect/Connect"))
        .and(query_param("secret", "s3cret"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "Authenticated": false })))
        .up_to_n_times(1)
        .mount(&stub)
        .await;
    answer(
        &stub,
        "GET",
        "/QuickConnect/Connect",
        json!({ "Authenticated": true }),
    )
    .await;
    answer(
        &stub,
        "POST",
        "/Users/AuthenticateWithQuickConnect",
        json!({ "AccessToken": "TOKEN", "User": { "Id": "u1", "Name": "ana" }, "ServerId": "5e33" }),
    )
    .await;

    let pending = auth::initiate(&http(), &stub.uri()).await.expect("starts");
    assert_eq!(pending.code, "123456");
    let account = auth::wait(&http(), &stub.uri(), &pending)
        .await
        .expect("approved");

    assert_eq!(account.token, "TOKEN");
    assert_eq!(account.user_id, "u1");
}

#[tokio::test]
async fn a_wrong_password_is_named_as_one() {
    let stub = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/Users/AuthenticateByName"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&stub)
        .await;

    let error = auth::by_name(&http(), &stub.uri(), "ana", "nope")
        .await
        .expect_err("refused");
    assert!(
        format!("{error:#}").contains("name and password"),
        "{error:#}"
    );
}

/// An API key belongs to nobody, so the user it browses as is found by name.
#[tokio::test]
async fn an_api_key_browses_as_the_named_user() {
    let stub = MockServer::start().await;
    answer(
        &stub,
        "GET",
        "/Users",
        json!([{ "Id": "u1", "Name": "Ana" }, { "Id": "u2", "Name": "Bo" }]),
    )
    .await;

    let account = auth::by_key(&http(), &stub.uri(), "KEY", "bo")
        .await
        .expect("finds");
    assert_eq!(
        (account.user_id.as_str(), account.token.as_str()),
        ("u2", "KEY")
    );
}

/// Only the server saying no throws a token away. A server in trouble says nothing about
/// the token.
#[tokio::test]
async fn a_token_is_only_rejected_by_the_server_saying_so() {
    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/System/Info"))
        .respond_with(ResponseTemplate::new(401))
        .up_to_n_times(1)
        .mount(&stub)
        .await;
    Mock::given(method("GET"))
        .and(path("/System/Info"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&stub)
        .await;

    assert!(!auth::validate(&http(), &stub.uri(), "T")
        .await
        .expect("answers"));
    assert!(auth::validate(&http(), &stub.uri(), "T").await.is_err());
}

fn signed_in_to(stub: &MockServer, id: &str) -> Config {
    Config {
        client_id: "test-client".into(),
        server: Some(Chosen::Jellyfin(id.into())),
        plex: PlexAccount::default(),
        jellyfin: vec![JellyfinServer {
            id: id.into(),
            name: "pharos".into(),
            base: stub.uri(),
            user_id: "u1".into(),
            token: "TOKEN".into(),
        }],
        cast: Default::default(),
        settings: Default::default(),
    }
}

/// A Jellyfin server is reached at the address it was signed in to, once it has said it
/// is the same server - and plex.tv is never asked.
#[tokio::test]
async fn a_chosen_jellyfin_server_is_reached_at_its_address() {
    let stub = MockServer::start().await;
    answer(&stub, "GET", "/System/Info/Public", json!({ "Id": "5e33" })).await;
    let plex_tv = MockServer::start().await;
    let plex = plexmpv::plex::Http::new("test-client")
        .expect("client")
        .with_plex_tv(plex_tv.uri());

    let reached = reach(&plex, &signed_in_to(&stub, "5e33"))
        .await
        .expect("reaches");

    match reached {
        Reached::Given(server) => assert_eq!(server.base(), stub.uri()),
        _ => panic!("a Jellyfin server is neither cached nor discovered"),
    }
    assert!(plex_tv
        .received_requests()
        .await
        .expect("recorded")
        .is_empty());
}

#[tokio::test]
async fn a_different_server_at_the_same_address_is_not_trusted_with_the_token() {
    let stub = MockServer::start().await;
    answer(
        &stub,
        "GET",
        "/System/Info/Public",
        json!({ "Id": "someone-else" }),
    )
    .await;
    let plex = plexmpv::plex::Http::new("test-client").expect("client");

    let error = match reach(&plex, &signed_in_to(&stub, "5e33")).await {
        Err(e) => format!("{e:#}"),
        Ok(_) => panic!("reached a server that is not the one signed in to"),
    };
    assert!(error.contains("different Jellyfin server"), "{error}");
}
