use serde_json::json;
use shelfmpv::connect::{reach, Reached};
use shelfmpv::event::{Narrowing, Refine};
use shelfmpv::jellyfin::{auth, Http, Server};
use shelfmpv::media::progress::{Picked, Placed, Playing, Report, State};
use shelfmpv::media::{
    Art, Choice, Follow, Kind, Letter, Listing, Method, Page, Pick, Queue, Wanted,
};
use shelfmpv::quality::Quality;
use shelfmpv::state::{self, Chosen, JellyfinServer, PlexAccount};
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

#[tokio::test]
async fn every_request_says_who_is_asking_in_one_header() {
    let stub = MockServer::start().await;
    answer(&stub, "GET", "/UserViews", json!({ "Items": [] })).await;

    server(&stub).sections().await.expect("lists");

    let request = only_request(&stub).await;
    let header = request.headers["authorization"].to_str().expect("ascii");
    assert!(header.starts_with("MediaBrowser "), "{header}");
    assert!(header.contains(r#"Client="shelfmpv""#), "{header}");
    assert!(header.contains(r#"DeviceId="test-client""#), "{header}");
    assert!(header.contains(r#"Token="TOKEN""#), "{header}");
    assert_eq!(query(&request, "userId").as_deref(), Some("user-1"));
}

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
async fn the_server_is_named_as_its_administrator_named_it() {
    let stub = MockServer::start().await;
    answer(
        &stub,
        "GET",
        "/System/Info/Public",
        json!({ "Id": "server-id", "ServerName": "pharos" }),
    )
    .await;

    assert_eq!(
        server(&stub).name().await.expect("answers").as_deref(),
        Some("pharos")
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

#[tokio::test]
async fn an_error_names_the_server_without_the_credentials_in_its_address() {
    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&stub)
        .await;

    for uri in ["http://127.0.0.1:1".to_string(), stub.uri()] {
        let base = uri.replace("//", "//user:secret@");
        let error = http().info(&base).await.expect_err("not jellyfin");
        let error = format!("{error:#}");
        assert!(error.contains(&uri), "{error}");
        assert!(
            !error.contains("user") && !error.contains("secret"),
            "{error}"
        );
    }

    let error = http().info("user:sec://ret@host").await;
    let error = format!("{:#}", error.expect_err("no host"));
    assert!(!error.contains("sec://ret"), "{error}");
}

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
    assert!(
        query(&request, "fields")
            .unwrap_or_default()
            .contains("Overview"),
        "the detail pane has a summary to show"
    );
}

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

#[tokio::test]
async fn artwork_is_asked_for_at_a_rounded_height() {
    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/Items/m1/Images/Primary"))
        .and(query_param("tag", "abc"))
        .and(query_param("maxHeight", "480"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"jpeg".to_vec()))
        .expect(1)
        .mount(&stub)
        .await;

    let photo = server(&stub)
        .photo(&Art::new("/Items/m1/Images/Primary?tag=abc"), 300, 450)
        .await
        .expect("fetches");
    assert_eq!(photo.bytes().await.expect("read").as_ref(), b"jpeg");
}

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
async fn a_failed_quick_connect_poll_keeps_its_secret_out_of_the_log() {
    use tracing_subscriber::layer::SubscriberExt;

    let records = shelfmpv::logging::Records::default();
    let _logging =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(records.clone()));
    let pending = serde_json::from_value(json!({ "Code": "123456", "Secret": "s3cret" })).unwrap();

    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        auth::wait(&http(), "http://127.0.0.1:1", &pending),
    )
    .await;

    let logged = format!("{:?}", records.all());
    assert!(logged.contains("QuickConnect poll failed"), "{logged}");
    assert!(!logged.contains("s3cret"), "{logged}");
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

fn signed_in_to(stub: &MockServer, id: &str) -> state::State {
    state::State {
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
    }
}

#[tokio::test]
async fn jellyfin_login_reuses_a_token_only_at_the_saved_base() {
    let saved = MockServer::start().await;
    let moved = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state.json");
    let mut signed_in = signed_in_to(&saved, "5e33");
    signed_in.jellyfin[0].base.push_str("/proxy");
    std::fs::write(&state, serde_json::to_vec(&signed_in).unwrap()).unwrap();

    for (stub, prefix, trusted) in [
        (&saved, "/proxy", true),
        (&saved, "/another", false),
        (&moved, "/proxy", false),
    ] {
        answer(
            stub,
            "GET",
            &format!("{prefix}/System/Info/Public"),
            json!({"Id":"5e33", "ServerName":"pharos"}),
        )
        .await;
        Mock::given(path(format!("{prefix}/System/Info")))
            .respond_with(ResponseTemplate::new(200))
            .expect(if trusted { 1 } else { 0 })
            .mount(stub)
            .await;
        let result = tokio::process::Command::new(env!("CARGO_BIN_EXE_shelfmpv"))
            .args(["login", "jellyfin", &format!("{}{prefix}/", stub.uri())])
            .env("SHELFMPV_CONFIG", dir.path().join("config.json"))
            .env("SHELFMPV_STATE", &state)
            .output()
            .await
            .unwrap();
        assert_eq!(result.status.success(), trusted);
        assert_eq!(
            serde_json::from_slice::<state::State>(&std::fs::read(&state).unwrap()).unwrap(),
            signed_in
        );
    }
}

#[tokio::test]
async fn login_does_not_follow_redirects_with_credentials() {
    let stub = MockServer::start().await;
    Mock::given(path("/Users/AuthenticateByName"))
        .respond_with(ResponseTemplate::new(307).insert_header("Location", "/another/login"))
        .mount(&stub)
        .await;
    let login = Http::for_login("test-client").unwrap();
    assert!(auth::by_name(&login, &stub.uri(), "ana", "test")
        .await
        .is_err());
    only_request(&stub).await;
}

#[tokio::test]
async fn a_changed_jellyfin_identity_during_login_does_not_replace_the_saved_session() {
    let stub = MockServer::start().await;
    answer(&stub, "GET", "/System/Info/Public", json!({"Id":"5e33"})).await;
    answer(
        &stub,
        "POST",
        "/Users/AuthenticateByName",
        json!({
            "AccessToken": "NEW", "User": {"Id":"u2"}, "ServerId":"other"
        }),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state.json");
    let saved = serde_json::to_vec(&signed_in_to(&stub, "5e33")).unwrap();
    std::fs::write(&state, &saved).unwrap();
    let result = tokio::process::Command::new(env!("CARGO_BIN_EXE_shelfmpv"))
        .args([
            "login",
            "jellyfin",
            &stub.uri(),
            "--user",
            "ana",
            "--password",
            "test",
        ])
        .env("SHELFMPV_CONFIG", dir.path().join("config.json"))
        .env("SHELFMPV_STATE", &state)
        .output()
        .await
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("identity changed"));
    assert_eq!(std::fs::read(state).unwrap(), saved);
}

#[tokio::test]
async fn a_chosen_jellyfin_server_is_reached_at_its_address() {
    let stub = MockServer::start().await;
    answer(&stub, "GET", "/System/Info/Public", json!({ "Id": "5e33" })).await;
    let plex_tv = MockServer::start().await;
    let plex = shelfmpv::plex::Http::new("test-client")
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
    let plex = shelfmpv::plex::Http::new("test-client").expect("client");

    let error = match reach(&plex, &signed_in_to(&stub, "5e33")).await {
        Err(e) => format!("{e:#}"),
        Ok(_) => panic!("reached a server that is not the one signed in to"),
    };
    assert!(error.contains("different Jellyfin server"), "{error}");
}

fn wanted(id: &str) -> Wanted<'_> {
    Wanted {
        kind: Kind::Video,
        id,
        media_index: 0,
        chosen: false,
        part_index: 0,
        source: Some("src"),
        quality: Quality::Original,
        file: None,
        start_ms: 90_000,
        tracks_known: true,
        audio: None,
        subtitle: None,
        sidecar: None,
    }
}

fn body(request: &Request) -> serde_json::Value {
    serde_json::from_slice(&request.body).expect("a json body")
}

#[tokio::test]
async fn playing_asks_with_the_profile_and_pins_a_track_with_its_version() {
    let stub = MockServer::start().await;
    answer(
        &stub,
        "POST",
        "/Items/m1/PlaybackInfo",
        json!({
            "PlaySessionId": "ps-1",
            "MediaSources": [{ "Id": "src", "SupportsDirectPlay": true, "Bitrate": 8_000_000 }]
        }),
    )
    .await;

    let playable = server(&stub)
        .resolve(&Wanted {
            audio: Some("2".into()),
            ..wanted("m1")
        })
        .await
        .expect("plays");

    let sent = body(&only_request(&stub).await);
    assert_eq!(sent["UserId"], "user-1");
    assert_eq!(sent["StartTimeTicks"], 900_000_000i64);
    assert_eq!(sent["MediaSourceId"], "src");
    assert_eq!(sent["AudioStreamIndex"], 2);
    assert!(sent["DeviceProfile"]["DirectPlayProfiles"].is_array());

    assert_eq!(
        playable.url,
        format!(
            "{}/Videos/m1/stream?static=true&MediaSourceId=src",
            stub.uri()
        )
    );
    assert_eq!(playable.method, Method::Direct);
    assert_eq!(playable.source.as_deref(), Some("src"));
    assert_eq!(playable.session.as_ref().map(|s| s.id()), Some("ps-1"));
    assert!(
        playable.headers[0].starts_with("Authorization: MediaBrowser "),
        "{:?}",
        playable.headers
    );
}

#[tokio::test]
async fn a_conversion_is_played_from_the_url_the_server_handed_back() {
    let stub = MockServer::start().await;
    let path = "/videos/m1/master.m3u8?MediaSourceId=src&VideoCodec=h264&AudioCodec=aac\
                &TranscodeReasons=ContainerBitrateExceedsLimit&ApiKey=TOKEN";
    answer(
        &stub,
        "POST",
        "/Items/m1/PlaybackInfo",
        json!({
            "PlaySessionId": "ps-2",
            "MediaSources": [{
                "Id": "src", "SupportsDirectPlay": false, "SupportsDirectStream": false,
                "SupportsTranscoding": true, "TranscodingUrl": path,
                "MediaStreams": [
                    { "Type": "Video", "Index": 0, "Codec": "h264" },
                    { "Type": "Audio", "Index": 1, "Codec": "aac" }
                ]
            }]
        }),
    )
    .await;

    let playable = server(&stub)
        .resolve(&Wanted {
            quality: "4 Mbps".parse().unwrap(),
            ..wanted("m1")
        })
        .await
        .expect("plays");

    let sent = body(&only_request(&stub).await);
    assert_eq!(sent["MaxStreamingBitrate"], 4_000_000);
    assert_eq!(sent["SubtitleStreamIndex"], -1);
    assert!(sent.get("MediaSourceId").is_none(), "{sent}");

    assert_eq!(
        playable.url,
        format!("{}{}", stub.uri(), path.trim_end_matches("&ApiKey=TOKEN"))
    );
    assert!(playable.headers[0].contains("Token=\"TOKEN\""));
    assert_eq!(playable.method, Method::Transcode);
    assert_eq!(playable.reasons, ["ContainerBitrateExceedsLimit"]);
}

#[tokio::test]
async fn a_foreign_subtitle_never_gets_the_media_credentials() {
    let jf = MockServer::start().await;
    let subs = MockServer::start().await;
    let text = "1\n00:00:00,000 --> 00:00:02,000\nHello\n";
    Mock::given(path("/film.srt"))
        .respond_with(ResponseTemplate::new(200).set_body_string(text))
        .mount(&subs)
        .await;
    let url = format!("{}/film.srt?ApiKey=TOKEN", subs.uri());
    let playable = server(&jf)
        .follower(&Wanted {
            sidecar: Some(&url),
            ..wanted("m1")
        })
        .await
        .unwrap();
    assert!(!playable.url.contains("TOKEN"));
    assert!(playable.headers[0].contains("Token=\"TOKEN\""));
    let request = only_request(&subs).await;
    assert!(!request.headers.contains_key("authorization"));
    assert!(request.url.query().is_none());
    let file = std::path::PathBuf::from(playable.sidecar.as_ref().unwrap().location().unwrap());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
    let copy = playable.clone();
    drop(playable);
    assert!(file.exists());
    drop(copy);
    assert!(!file.exists());
}

#[tokio::test]
async fn a_subtitle_redirect_is_not_followed_and_does_not_stop_playback() {
    let jf = MockServer::start().await;
    let subs = MockServer::start().await;
    Mock::given(path("/redirect"))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", "/elsewhere"))
        .mount(&subs)
        .await;
    let url = format!("{}/redirect", subs.uri());
    let playable = server(&jf)
        .follower(&Wanted {
            sidecar: Some(&url),
            ..wanted("m1")
        })
        .await
        .unwrap();
    assert!(playable.sidecar.is_none());
    assert!(playable.headers[0].contains("Token=\"TOKEN\""));
    only_request(&subs).await;
}

#[tokio::test]
async fn a_refusal_to_play_is_an_error_that_says_why() {
    let stub = MockServer::start().await;
    answer(
        &stub,
        "POST",
        "/Items/m1/PlaybackInfo",
        json!({ "MediaSources": [], "ErrorCode": "NotAllowed" }),
    )
    .await;

    let error = server(&stub)
        .resolve(&wanted("m1"))
        .await
        .expect_err("refused");
    assert!(format!("{error:#}").contains("NotAllowed"), "{error:#}");
}

#[tokio::test]
async fn a_queued_file_played_as_it_stands_costs_no_request() {
    let stub = MockServer::start().await;

    let playable = server(&stub)
        .follower(&Wanted {
            kind: Kind::Music,
            source: None,
            ..wanted("t1")
        })
        .await
        .expect("plays");

    assert!(stub.received_requests().await.unwrap().is_empty());
    assert_eq!(
        playable.url,
        format!("{}/Audio/t1/stream?static=true", stub.uri())
    );
    assert!(playable.session.is_none());
}

#[tokio::test]
async fn reports_go_to_one_route_per_kind_of_news() {
    let stub = MockServer::start().await;
    for route in [
        "/Sessions/Playing",
        "/Sessions/Playing/Progress",
        "/Sessions/Playing/Stopped",
    ] {
        Mock::given(method("POST"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&stub)
            .await;
    }
    let server = server(&stub);
    let mut item = Playing::new("m1".into(), "/Items?ids=m1".into());
    item.settled.play_session = Some("ps-1".into());
    item.settled.source = Some("src".into());
    item.settled.method = Some(Method::Direct);

    for (state, time_ms) in [
        (State::Started, 0),
        (State::Paused, 2_000),
        (State::Stopped, 3_000),
    ] {
        let report = Report {
            state,
            time_ms,
            duration_ms: 10_000,
        };
        server.report(&item, report).await.expect("reported");
    }

    let requests = stub.received_requests().await.unwrap();
    let paused = body(&requests[1]);
    assert_eq!(paused["IsPaused"], true);
    assert_eq!(paused["PositionTicks"], 20_000_000);
    assert_eq!(paused["PlaySessionId"], "ps-1");
    assert_eq!(paused["MediaSourceId"], "src");
    assert_eq!(paused["PlayMethod"], "DirectPlay");
    assert!(requests[1].url.query().is_none(), "a body, not a query");
    assert!(paused.get("NowPlayingQueue").is_none(), "{paused}");
}

#[tokio::test]
async fn reports_carry_the_queue_and_the_slot_playing() {
    let stub = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/Sessions/Playing/Progress"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&stub)
        .await;
    let mut item = Playing::new("b".into(), "/Items?ids=b".into());
    item.slot = Some("playlistItem1".into());
    item.queue = ["a", "b"]
        .iter()
        .enumerate()
        .map(|(n, id)| Placed {
            id: id.to_string(),
            slot: format!("playlistItem{n}"),
        })
        .collect();
    let report = Report {
        state: State::Playing,
        time_ms: 0,
        duration_ms: 10_000,
    };
    server(&stub).report(&item, report).await.expect("reported");

    let requests = stub.received_requests().await.unwrap();
    let said = body(&requests[0]);
    assert_eq!(said["PlaylistItemId"], "playlistItem1");
    assert_eq!(
        said["NowPlayingQueue"],
        json!([
            { "Id": "a", "PlaylistItemId": "playlistItem0" },
            { "Id": "b", "PlaylistItemId": "playlistItem1" },
        ])
    );
}

#[tokio::test]
async fn reports_name_the_tracks_playing() {
    let stub = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/Sessions/Playing/Progress"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&stub)
        .await;
    let server = server(&stub);
    let report = Report {
        state: State::Playing,
        time_ms: 0,
        duration_ms: 10_000,
    };
    let mut item = Playing::new("m1".into(), "/Items?ids=m1".into());
    for picked in [
        Picked {
            audio: Some("2".into()),
            subtitle: Some(Pick::Stream("0".into())),
        },
        Picked {
            audio: Some("1".into()),
            subtitle: Some(Pick::Off),
        },
        Picked::default(),
    ] {
        item.picked = picked;
        server.report(&item, report).await.expect("reported");
    }

    let requests = stub.received_requests().await.unwrap();
    let said: Vec<_> = requests
        .iter()
        .map(body)
        .map(|said| {
            (
                said.get("AudioStreamIndex").cloned(),
                said.get("SubtitleStreamIndex").cloned(),
            )
        })
        .collect();
    assert_eq!(
        said,
        [
            (Some(json!(2)), Some(json!(0))),
            (Some(json!(1)), Some(json!(-1))),
            (None, None),
        ]
    );
}

#[tokio::test]
async fn a_queue_is_ours_in_the_server_s_order_around_the_chosen_item() {
    let stub = MockServer::start().await;
    let order: Vec<String> = (0..150).map(|n| format!("e{n:03}")).collect();
    answer(
        &stub,
        "GET",
        "/Shows/show/Episodes",
        json!({ "Items": order.iter().map(|id| json!({ "Id": id })).collect::<Vec<_>>() }),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/Items"))
        .respond_with(|request: &Request| {
            let ids = query(request, "ids").unwrap_or_default();
            let mut items: Vec<_> = ids
                .split(',')
                .map(|id| json!({ "Id": id, "Type": "Episode", "MediaSources": [] }))
                .collect();
            items.reverse();
            ResponseTemplate::new(200).set_body_json(json!({ "Items": items }))
        })
        .mount(&stub)
        .await;

    let follow = Follow::Siblings {
        id: "show".into(),
        queue: Queue::Video,
    };
    let queued = server(&stub).queue(&follow, "e120").await.expect("queued");

    let ids: Vec<&str> = queued
        .items
        .iter()
        .filter_map(|item| item.id.as_deref())
        .collect();
    assert_eq!(ids.first(), Some(&"e020"));
    assert_eq!(ids.last(), Some(&"e149"));
    assert!(ids.windows(2).all(|pair| pair[0] < pair[1]), "in order");
    assert_eq!(queued.items[0].queue_id.as_deref(), Some("playlistItem0"));
    assert!(queued.named.is_none());

    let requests = stub.received_requests().await.unwrap();
    let listing = &requests[0];
    assert_eq!(query(listing, "isMissing").as_deref(), Some("false"));
    for fill in &requests[1..] {
        let named = query(fill, "ids").unwrap().split(',').count();
        assert!(named <= 100, "{named} ids in one url");
    }
    assert_eq!(requests.len(), 1 + 2);
}

#[tokio::test]
async fn a_playlist_is_never_resorted_and_keeps_its_repeats() {
    let stub = MockServer::start().await;
    answer(
        &stub,
        "GET",
        "/Playlists/pl/Items",
        json!({ "Items": [{ "Id": "c" }, { "Id": "a" }, { "Id": "c" }] }),
    )
    .await;
    answer(
        &stub,
        "GET",
        "/Items",
        json!({ "Items": [{ "Id": "a", "Type": "Audio" }, { "Id": "c", "Type": "Audio" }] }),
    )
    .await;

    let follow = Follow::Playlist {
        id: "pl".into(),
        queue: Queue::Audio,
    };
    let queued = server(&stub).queue(&follow, "a").await.expect("queued");

    let ids: Vec<&str> = queued
        .items
        .iter()
        .filter_map(|item| item.id.as_deref())
        .collect();
    assert_eq!(ids, ["c", "a", "c"]);
    let places: Vec<&str> = queued
        .items
        .iter()
        .filter_map(|item| item.queue_id.as_deref())
        .collect();
    assert_eq!(places, ["playlistItem0", "playlistItem1", "playlistItem2"]);
}

#[tokio::test]
async fn marked_stretches_are_asked_for_on_their_own() {
    let stub = MockServer::start().await;
    answer(
        &stub,
        "GET",
        "/MediaSegments/m1",
        json!({ "Items": [
            { "Type": "Intro", "StartTicks": 50_000_000, "EndTicks": 300_000_000 },
            { "Type": "Outro", "StartTicks": 21_450_000_000i64, "EndTicks": 23_520_000_000i64 },
            { "Type": "Unknown", "StartTicks": 0, "EndTicks": 1 }
        ]}),
    )
    .await;

    let markers = server(&stub).markers("m1").await.expect("read");

    let read: Vec<(&str, Option<i64>, Option<i64>)> = markers
        .iter()
        .map(|m| (m.kind.as_deref().unwrap(), m.start_ms, m.end_ms))
        .collect();
    assert_eq!(
        read,
        [
            ("intro", Some(5_000), Some(30_000)),
            ("credits", Some(2_145_000), Some(2_352_000))
        ]
    );
}

const MOVIES: &str = "movies:lib";
const SHOWS: &str = "tvshows:lib";

async fn empty_filters(stub: &MockServer) {
    answer(stub, "GET", "/Items/Filters", json!({})).await;
    answer(stub, "GET", "/Items/Filters2", json!({})).await;
}

#[tokio::test]
async fn a_show_library_orders_by_arrival_and_by_its_latest_episode_separately() {
    let stub = MockServer::start().await;
    let keys: Vec<String> = server(&stub)
        .sorts(SHOWS)
        .await
        .expect("sorts")
        .into_iter()
        .map(|sort| sort.key)
        .collect();
    assert!(keys.contains(&"DateCreated".to_string()), "{keys:?}");
    assert!(
        keys.contains(&"DateLastContentAdded".to_string()),
        "{keys:?}"
    );
    assert!(keys.contains(&"SeriesDatePlayed".to_string()), "{keys:?}");
    assert!(stub.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn facets_come_from_both_filter_routes_and_empty_ones_are_left_off() {
    let stub = MockServer::start().await;
    answer(
        &stub,
        "GET",
        "/Items/Filters",
        json!({ "Years": [1999, 2024], "OfficialRatings": [], "Tags": null }),
    )
    .await;
    answer(
        &stub,
        "GET",
        "/Items/Filters2",
        json!({
            "Genres": [{ "Name": "Drama", "Id": "g1" }],
            "AudioLanguages": [{ "Name": "Japanese (jpn)", "Value": "jpn" }],
            "SubtitleLanguages": []
        }),
    )
    .await;

    let facets = server(&stub).filters(SHOWS).await.expect("facets");

    let params: Vec<&str> = facets.iter().map(|facet| facet.param.as_str()).collect();
    assert_eq!(
        params,
        [
            "unplayed",
            "played",
            "resumable",
            "favorite",
            "genreIds",
            "years",
            "seriesStatus",
            "audioLanguages"
        ]
    );
    let requests = stub.received_requests().await.unwrap();
    for request in &requests {
        assert_eq!(query(request, "parentId").as_deref(), Some("lib"));
        assert_eq!(
            query(request, "includeItemTypes").as_deref(),
            Some("Series")
        );
    }
}

#[tokio::test]
async fn a_facet_s_values_are_what_the_server_is_told_and_what_is_shown() {
    let stub = MockServer::start().await;
    answer(
        &stub,
        "GET",
        "/Items/Filters",
        json!({ "Years": [1999, 2024] }),
    )
    .await;
    answer(
        &stub,
        "GET",
        "/Items/Filters2",
        json!({ "Genres": [{ "Name": "Drama", "Id": "g1" }] }),
    )
    .await;
    let server = server(&stub);
    let facets = server.filters(MOVIES).await.expect("facets");
    let listing = |param: &str| {
        facets
            .iter()
            .find(|facet| facet.param == param)
            .and_then(|facet| facet.values.clone())
            .expect("has values")
    };

    let genres = server.values(&listing("genreIds")).await.expect("genres");
    let years = server.values(&listing("years")).await.expect("years");

    let read = |choices: Vec<Choice>| -> Vec<(String, String)> {
        choices.into_iter().map(|c| (c.value, c.label)).collect()
    };
    assert_eq!(read(genres), [("g1".into(), "Drama".into())]);
    assert_eq!(
        read(years),
        [
            ("2024".into(), "2024".into()),
            ("1999".into(), "1999".into())
        ]
    );
}

#[tokio::test]
async fn a_refinement_is_one_query_with_the_title_breaking_ties() {
    let stub = MockServer::start().await;
    answer(&stub, "GET", "/Items", json!({ "Items": [] })).await;
    let server = server(&stub);
    let sort = server
        .sorts(MOVIES)
        .await
        .unwrap()
        .into_iter()
        .find(|sort| sort.key == "ProductionYear")
        .unwrap();
    let mut refine = Refine::new(MOVIES.into(), "Movies".into());
    refine.sort = Some(sort);
    refine.filter = Some(Narrowing {
        param: "unplayed".into(),
        value: "1".into(),
        label: "Unplayed".into(),
    });
    refine.letter = server.letters(MOVIES).await.unwrap().into_iter().next();

    server.refined(&refine, None).await.expect("listed");

    let request = only_request(&stub).await;
    assert_eq!(
        query(&request, "sortBy").as_deref(),
        Some("ProductionYear,SortName")
    );
    assert_eq!(
        query(&request, "sortOrder").as_deref(),
        Some("Descending,Ascending")
    );
    assert_eq!(query(&request, "isPlayed").as_deref(), Some("false"));
    assert_eq!(query(&request, "nameLessThan").as_deref(), Some("A"));
    assert_eq!(
        query(&request, "includeItemTypes").as_deref(),
        Some("Movie")
    );
}

#[tokio::test]
async fn a_picked_value_is_sent_as_it_was_listed() {
    let stub = MockServer::start().await;
    answer(
        &stub,
        "GET",
        "/Artists/AlbumArtists",
        json!({ "Items": [] }),
    )
    .await;
    let mut refine = Refine::new("music:lib".into(), "Music".into());
    refine.filter = Some(Narrowing {
        param: "genreIds".into(),
        value: "g1".into(),
        label: "Rock".into(),
    });
    refine.letter = Some(Letter {
        key: "B".into(),
        label: "B".into(),
    });

    server(&stub).refined(&refine, None).await.expect("listed");

    let request = only_request(&stub).await;
    assert_eq!(query(&request, "genreIds").as_deref(), Some("g1"));
    assert_eq!(query(&request, "nameStartsWith").as_deref(), Some("B"));
    assert_eq!(query(&request, "sortBy").as_deref(), Some("SortName"));
}

#[tokio::test]
async fn each_kind_of_library_is_offered_what_makes_sense_of_it() {
    let stub = MockServer::start().await;
    empty_filters(&stub).await;
    let server = server(&stub);
    let params = |facets: Vec<shelfmpv::media::Facet>| -> Vec<String> {
        facets.into_iter().map(|facet| facet.param).collect()
    };

    let music = params(server.filters("music:lib").await.expect("facets"));
    let movies = params(server.filters(MOVIES).await.expect("facets"));

    assert_eq!(music, ["favorite"]);
    assert_eq!(
        movies,
        ["unplayed", "played", "resumable", "favorite", "resolution"]
    );
    let asked: Vec<String> = stub
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter_map(|request| query(request, "includeItemTypes"))
        .collect();
    assert!(asked.contains(&"MusicArtist".to_string()), "{asked:?}");
}

#[tokio::test]
async fn a_resolution_is_asked_as_the_widths_that_bound_it() {
    let stub = MockServer::start().await;
    answer(&stub, "GET", "/Items", json!({ "Items": [] })).await;
    let server = server(&stub);
    let listing = Listing::new(format!("resolution:{MOVIES}"));
    let buckets: Vec<String> = server
        .values(&listing)
        .await
        .expect("buckets")
        .into_iter()
        .map(|choice| choice.value)
        .collect();
    assert_eq!(buckets, ["4k", "hd", "sd"]);

    for (bucket, min, max) in [
        ("hd", Some("1200"), Some("3799")),
        ("sd", None, Some("1199")),
    ] {
        let mut refine = Refine::new(MOVIES.into(), "Movies".into());
        refine.filter = Some(Narrowing {
            param: "resolution".into(),
            value: bucket.into(),
            label: bucket.into(),
        });
        server.refined(&refine, None).await.expect("listed");
        let requests = stub.received_requests().await.unwrap();
        let request = requests.last().unwrap();
        assert_eq!(query(request, "minWidth").as_deref(), min, "{bucket}");
        assert_eq!(query(request, "maxWidth").as_deref(), max, "{bucket}");
        assert_eq!(query(request, "isHd"), None);
    }
}

#[tokio::test]
async fn artists_are_not_ordered_by_plays_they_never_have() {
    let stub = MockServer::start().await;
    let keys: Vec<String> = server(&stub)
        .sorts("music:lib")
        .await
        .expect("sorts")
        .into_iter()
        .map(|sort| sort.key)
        .collect();
    assert_eq!(keys, ["SortName", "DateCreated", "Random"]);
}

#[tokio::test]
#[allow(clippy::result_large_err)]
async fn the_event_socket_signs_in_keeps_alive_and_passes_on_news() {
    use futures_util::{SinkExt, StreamExt};
    use shelfmpv::event::Msg;
    use std::time::Duration;
    use tokio_tungstenite::tungstenite::handshake::server::{Request as Upgrade, Response};
    use tokio_tungstenite::tungstenite::Message;

    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("shelfmpv.log");
    shelfmpv::logging::in_app("trace", shelfmpv::logging::Sink::File(log.clone())).unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/jf", listener.local_addr().unwrap());
    let server = Server::new(
        http(),
        base,
        "server-id".into(),
        "user-1".into(),
        "TOKEN".into(),
    );
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let listening =
        tokio::spawn(shelfmpv::server::Server::from(server).listen(Default::default(), tx));

    let (stream, _) = listener.accept().await.unwrap();
    let (asked_path, asked_auth) = (
        std::sync::Arc::new(std::sync::Mutex::new(String::new())),
        std::sync::Arc::new(std::sync::Mutex::new(String::new())),
    );
    let (path_seen, auth_seen) = (asked_path.clone(), asked_auth.clone());
    let mut socket = tokio_tungstenite::accept_hdr_async(
        stream,
        move |request: &Upgrade, response: Response| {
            *path_seen.lock().unwrap() = request.uri().path().to_string();
            *auth_seen.lock().unwrap() = request
                .headers()
                .get("Authorization")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_string();
            Ok(response)
        },
    )
    .await
    .expect("upgraded");
    assert_eq!(*asked_path.lock().unwrap(), "/jf/socket");
    let auth = asked_auth.lock().unwrap().clone();
    assert!(
        auth.starts_with("MediaBrowser ") && auth.contains("Token=\"TOKEN\""),
        "{auth}"
    );

    let first = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .expect("said something")
        .expect("still open")
        .expect("readable");
    let first: serde_json::Value = serde_json::from_str(first.to_text().unwrap()).unwrap();
    assert_eq!(first["MessageType"], "SessionsStart");
    assert_eq!(first["Data"], "0,1500");

    let say = |kind: &str| Message::text(json!({ "MessageType": kind, "Data": {} }).to_string());
    socket
        .send(Message::text(
            json!({ "MessageType": "ForceKeepAlive", "Data": 2 }).to_string(),
        ))
        .await
        .unwrap();
    let kept = tokio::time::timeout(Duration::from_secs(3), socket.next())
        .await
        .expect("kept alive at the pace asked for")
        .unwrap()
        .unwrap();
    assert!(
        kept.to_text().unwrap().contains("\"KeepAlive\""),
        "{kept:?}"
    );

    socket.send(say("UserDataChanged")).await.unwrap();
    socket.send(say("Sessions")).await.unwrap();
    let mut news = Vec::new();
    for _ in 0..2 {
        let msg = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("passed on")
            .expect("open");
        news.push(match msg {
            Msg::Refresh(_) => "refresh",
            Msg::Sessions(_) => "sessions",
            _ => "something else",
        });
    }
    assert_eq!(news, ["refresh", "sessions"]);

    listening.abort();

    let logged = std::fs::read_to_string(log).unwrap();
    assert!(logged.contains("Sending frame"), "{logged}");
    assert!(!logged.contains("TOKEN"), "{logged}");
}

async fn one_request(listener: &tokio::net::TcpListener) -> (String, serde_json::Value) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut stream, _) =
        tokio::time::timeout(std::time::Duration::from_secs(5), listener.accept())
            .await
            .expect("asked something")
            .unwrap();
    let mut read = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = stream.read(&mut chunk).await.unwrap();
        read.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&read).to_string();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            if body.len() >= length {
                stream
                    .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                    .await
                    .unwrap();
                let body = serde_json::from_str(body).unwrap_or_default();
                return (head.to_string(), body);
            }
        }
        assert!(n > 0, "the request ended early");
    }
}

async fn socket_on(
    listener: &tokio::net::TcpListener,
) -> tokio_tungstenite::WebSocketStream<tokio::net::TcpStream> {
    let (stream, _) = listener.accept().await.unwrap();
    tokio_tungstenite::accept_async(stream)
        .await
        .expect("upgraded")
}

fn said(kind: &str, data: serde_json::Value) -> tokio_tungstenite::tungstenite::Message {
    tokio_tungstenite::tungstenite::Message::text(
        json!({ "MessageType": kind, "Data": data }).to_string(),
    )
}

#[tokio::test]
async fn a_castable_player_offers_itself_and_takes_commands_off_its_socket() {
    use futures_util::{SinkExt, StreamExt};
    use shelfmpv::cast::Remote;
    use shelfmpv::event::Msg;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/jf", listener.local_addr().unwrap());
    let server =
        Server::new(http(), base, "s".into(), "user-1".into(), "TOKEN".into()).castable("Den TV");
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let listening =
        tokio::spawn(shelfmpv::server::Server::from(server).listen(Default::default(), tx));

    let mut socket = socket_on(&listener).await;
    let first = socket.next().await.unwrap().unwrap();
    assert!(first.to_text().unwrap().contains("SessionsStart"));

    let (head, body) = one_request(&listener).await;
    assert!(
        head.starts_with("POST /jf/Sessions/Capabilities/Full "),
        "{head}"
    );
    assert!(head.contains("Device=\"Den+TV\""), "{head}");
    assert_eq!(body["SupportsMediaControl"], true);
    let commands = body["SupportedCommands"].as_array().unwrap();
    assert!(
        commands.contains(&json!("SetAudioStreamIndex")),
        "{commands:?}"
    );

    socket
        .send(said(
            "Play",
            json!({ "ItemIds": ["a", "b"], "StartIndex": 1, "PlayCommand": "PlayNow" }),
        ))
        .await
        .unwrap();
    socket
        .send(said("Playstate", json!({ "Command": "Stop" })))
        .await
        .unwrap();
    let mut heard = Vec::new();
    for _ in 0..2 {
        let msg = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
            .await
            .expect("passed on")
            .expect("open");
        heard.push(match msg {
            Msg::Cast(Remote::Play(chosen)) => format!("play {} of {:?}", chosen.key, chosen.queue),
            Msg::Cast(Remote::Stop) => "stop".to_string(),
            _ => "something else".to_string(),
        });
    }
    assert_eq!(
        heard,
        [
            r#"play b of Some((["a", "b"], 1))"#.to_string(),
            "stop".into()
        ]
    );

    listening.abort();
}

#[tokio::test]
async fn a_player_not_offered_says_nothing_of_itself_and_obeys_no_one() {
    use futures_util::{SinkExt, StreamExt};
    use shelfmpv::event::Msg;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = Server::new(http(), base, "s".into(), "user-1".into(), "TOKEN".into());
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let listening =
        tokio::spawn(shelfmpv::server::Server::from(server).listen(Default::default(), tx));

    let mut socket = socket_on(&listener).await;
    socket.next().await.unwrap().unwrap();
    socket
        .send(said("Playstate", json!({ "Command": "Stop" })))
        .await
        .unwrap();
    socket
        .send(said("UserDataChanged", json!({})))
        .await
        .unwrap();

    let msg = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
        .await
        .expect("passed on")
        .expect("open");
    assert!(matches!(msg, Msg::Refresh(_)), "the stop was not passed on");
    let asked =
        tokio::time::timeout(std::time::Duration::from_millis(300), listener.accept()).await;
    assert!(asked.is_err(), "no capabilities were posted");

    listening.abort();
}

#[tokio::test]
async fn a_controllers_list_is_the_queue_and_names_the_slot_chosen() {
    let stub = MockServer::start().await;
    answer(
        &stub,
        "GET",
        "/Items",
        json!({ "Items": [{ "Id": "a", "Type": "Episode" }, { "Id": "c", "Type": "Episode" }] }),
    )
    .await;

    let follow = Follow::Given {
        ids: vec!["c".into(), "a".into(), "c".into()],
        at: 2,
    };
    let queued = server(&stub).queue(&follow, "c").await.expect("queued");

    let ids: Vec<&str> = queued
        .items
        .iter()
        .filter_map(|item| item.id.as_deref())
        .collect();
    assert_eq!(ids, ["c", "a", "c"]);
    assert_eq!(queued.chosen.as_deref(), Some("playlistItem2"));
    let requests = stub.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
}
