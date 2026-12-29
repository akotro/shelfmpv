use std::time::{Duration, Instant};

use shelfmpv::media::Change;
use shelfmpv::plex::client::{Connection, Resource};
use shelfmpv::plex::{auth, Http, Page};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn http(server: &MockServer) -> Http {
    Http::new("test-client")
        .expect("client builds")
        .with_plex_tv(server.uri())
}

fn connection(uri: &str, local: bool) -> Connection {
    Connection {
        uri: uri.into(),
        protocol: "http".into(),
        local,
        relay: false,
        ipv6: false,
    }
}

fn resource(connections: Vec<Connection>, access_token: Option<&str>) -> Resource {
    Resource {
        name: "poemu".into(),
        client_identifier: "server-id".into(),
        provides: "server".into(),
        access_token: access_token.map(str::to_string),
        owned: true,
        connections,
    }
}

async fn closed_port_url() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    drop(listener);
    format!("http://{addr}")
}

async fn identity_ok(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/identity"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": { "machineIdentifier": "server-id" }
        })))
        .mount(server)
        .await;
}

#[tokio::test]
async fn resources_keeps_only_servers_and_sends_the_account_token() {
    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/resources"))
        .and(query_param("includeHttps", "1"))
        .and(query_param("includeRelay", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            { "name": "poemu", "clientIdentifier": "a", "provides": "server", "accessToken": "t1" },
            { "name": "phone", "clientIdentifier": "b", "provides": "player,controller" },
            { "name": "combo", "clientIdentifier": "c", "provides": "server,player" },
        ])))
        .mount(&stub)
        .await;

    let servers = http(&stub)
        .resources("ACCOUNT")
        .await
        .expect("resources should parse");

    let names: Vec<&str> = servers.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["poemu", "combo"]);

    let request = &stub.received_requests().await.expect("recorded")[0];
    assert_eq!(request.headers["X-Plex-Token"], "ACCOUNT");
    assert_eq!(request.headers["X-Plex-Product"], "shelfmpv");
    assert_eq!(request.headers["X-Plex-Client-Identifier"], "test-client");
}

#[tokio::test]
async fn a_provides_substring_does_not_count_as_a_server() {
    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/resources"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            { "name": "nope", "clientIdentifier": "a", "provides": "server-like" },
        ])))
        .mount(&stub)
        .await;

    assert!(http(&stub).resources("ACCOUNT").await.unwrap().is_empty());
}

#[tokio::test]
async fn connect_skips_a_dead_connection_and_keeps_the_next_one() {
    let stub = MockServer::start().await;
    identity_ok(&stub).await;

    let dead = connection(&closed_port_url().await, true);
    let live = connection(&stub.uri(), false);
    let resource = resource(vec![live, dead], Some("SERVER_TOKEN"));

    let (server, _) = http(&stub)
        .connect(&resource)
        .await
        .expect("should fall back to the reachable connection");

    assert_eq!(server.base, stub.uri().trim_end_matches('/'));
}

#[tokio::test]
async fn connect_binds_the_per_server_token_not_the_account_token() {
    let stub = MockServer::start().await;
    identity_ok(&stub).await;

    let resource = resource(vec![connection(&stub.uri(), true)], Some("SERVER_TOKEN"));
    let (server, _) = http(&stub).connect(&resource).await.expect("connects");

    assert_eq!(server.auth_header(), "X-Plex-Token: SERVER_TOKEN");

    let probe = &stub.received_requests().await.expect("recorded")[0];
    assert!(!probe.headers.contains_key("X-Plex-Token"));
}

#[tokio::test]
async fn discovery_skips_unverified_addresses_even_when_ranked_first() {
    let right = MockServer::start().await;
    identity_ok(&right).await;
    for body in [
        "not json",
        r#"{"MediaContainer":{}}"#,
        r#"{"MediaContainer":{"machineIdentifier":"different"}}"#,
    ] {
        let wrong = MockServer::start().await;
        Mock::given(path("/identity"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&wrong)
            .await;
        let candidates = resource(
            vec![
                connection(&wrong.uri(), true),
                connection(&right.uri(), false),
            ],
            Some("SERVER"),
        );
        let (server, _) = http(&right).connect(&candidates).await.unwrap();
        assert_eq!(server.base, right.uri());
        let requests = wrong.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert!(!requests[0].headers.contains_key("X-Plex-Token"));
    }
}

#[tokio::test]
async fn connect_reports_the_server_name_when_nothing_answers() {
    let stub = MockServer::start().await;
    let resource = resource(vec![connection(&closed_port_url().await, true)], Some("t"));

    let error = http(&stub)
        .connect(&resource)
        .await
        .expect_err("no connection should succeed");

    assert!(format!("{error:#}").contains("could not reach server 'poemu'"));
}

#[tokio::test]
async fn connect_refuses_a_resource_with_no_access_token() {
    let stub = MockServer::start().await;
    let resource = resource(vec![connection(&stub.uri(), true)], None);

    let error = http(&stub).connect(&resource).await.expect_err("no token");
    assert!(format!("{error:#}").contains("no accessToken"));
}

#[tokio::test]
async fn connect_refuses_a_resource_with_no_connections() {
    let stub = MockServer::start().await;
    let error = http(&stub)
        .connect(&resource(vec![], Some("t")))
        .await
        .expect_err("no connections");

    assert!(format!("{error:#}").contains("advertises no connections"));
}

#[tokio::test]
async fn a_non_success_probe_is_not_treated_as_reachable() {
    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/identity"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&stub)
        .await;

    let resource = resource(vec![connection(&stub.uri(), true)], Some("t"));
    let error = http(&stub).connect(&resource).await.expect_err("401");
    assert!(format!("{error:#}").contains("401"));
}

async fn connected() -> (MockServer, shelfmpv::plex::Server) {
    let stub = MockServer::start().await;
    identity_ok(&stub).await;
    let resource = resource(vec![connection(&stub.uri(), true)], Some("SERVER_TOKEN"));
    let (server, _) = http(&stub).connect(&resource).await.expect("connects");
    (stub, server)
}

#[tokio::test]
async fn raw_only_accepts_server_paths() {
    let (stub, server) = connected().await;
    for key in [
        "",
        "relative",
        "https://example.invalid/",
        "//example.invalid/",
        r"/\other",
        "/bad\npath",
    ] {
        assert!(server.raw(key).await.is_err(), "{key}");
    }
    let requests = stub.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1, "only the identity probe");
}

#[tokio::test]
async fn raw_keeps_a_proxy_prefix_and_escaped_query() {
    let (stub, mut server) = connected().await;
    server.base.push_str("/plex/");
    Mock::given(path("/plex/library"))
        .and(query_param("title", "A&B"))
        .and(header("X-Plex-Token", "SERVER_TOKEN"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
        .mount(&stub)
        .await;
    server.raw("/library?title=A%26B").await.unwrap();
}

#[tokio::test]
async fn redirects_keep_the_token_on_the_original_server() {
    let (stub, server) = connected().await;
    let other = MockServer::start().await;
    Mock::given(path("/start"))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", "/next"))
        .mount(&stub)
        .await;
    Mock::given(path("/next"))
        .and(header("X-Plex-Token", "SERVER_TOKEN"))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", other.uri()))
        .expect(1)
        .mount(&stub)
        .await;

    let error = server.raw("/start").await.unwrap_err();
    assert!(format!("{error:#}").contains("cross-origin"));
    assert!(other.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn paginated_requests_carry_the_container_headers() {
    let (stub, server) = connected().await;
    Mock::given(method("GET"))
        .and(path("/library/sections/1/all"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": {
                "size": 1,
                "totalSize": 168,
                "Metadata": [{ "ratingKey": "9", "type": "movie", "title": "Fitzcarraldo" }]
            }
        })))
        .mount(&stub)
        .await;

    let page = Page {
        start: 50,
        size: 25,
    };
    let container = server.section_items("1", page).await.expect("parses");

    assert_eq!(container.total(), 168);
    assert_eq!(container.items[0].title.as_deref(), Some("Fitzcarraldo"));

    let request = stub
        .received_requests()
        .await
        .expect("recorded")
        .into_iter()
        .find(|r| r.url.path() == "/library/sections/1/all")
        .expect("the section request was made");
    assert_eq!(request.headers["X-Plex-Container-Start"], "50");
    assert_eq!(request.headers["X-Plex-Container-Size"], "25");
}

#[tokio::test]
async fn unpaginated_requests_omit_the_container_headers() {
    let (stub, server) = connected().await;
    Mock::given(method("GET"))
        .and(path("/library/sections/all"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "MediaContainer": { "size": 0 } })),
        )
        .mount(&stub)
        .await;

    server.sections().await.expect("parses");

    let request = stub
        .received_requests()
        .await
        .expect("recorded")
        .into_iter()
        .find(|r| r.url.path() == "/library/sections/all")
        .expect("the sections request was made");
    assert!(!request.headers.contains_key("X-Plex-Container-Start"));
}

#[tokio::test]
async fn the_server_is_named_as_its_owner_named_it() {
    let (stub, server) = connected().await;
    Mock::given(method("GET"))
        .and(path("/"))
        .and(header("X-Plex-Token", "SERVER_TOKEN"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": { "friendlyName": "keiko", "machineIdentifier": "server-id" }
        })))
        .mount(&stub)
        .await;

    assert_eq!(
        server.name().await.expect("answers").as_deref(),
        Some("keiko")
    );
}

#[tokio::test]
async fn search_encodes_the_query_and_caps_the_result_count() {
    let (stub, server) = connected().await;
    Mock::given(method("GET"))
        .and(path("/hubs/search"))
        .and(query_param("query", "bear & island"))
        .and(query_param("limit", "30"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "MediaContainer": { "size": 0 } })),
        )
        .mount(&stub)
        .await;

    server.search("bear & island").await.expect("query matched");
}

#[tokio::test]
async fn a_failing_endpoint_names_the_path_it_failed_on() {
    let (stub, server) = connected().await;
    Mock::given(method("GET"))
        .and(path("/library/metadata/404"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&stub)
        .await;

    let error = server.metadata("404").await.expect_err("500 is an error");
    assert!(format!("{error:#}").contains("500"));
}

#[tokio::test]
async fn unparseable_json_names_the_path_it_came_from() {
    let (stub, server) = connected().await;
    Mock::given(method("GET"))
        .and(path("/library/metadata/1"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>not json</html>"))
        .mount(&stub)
        .await;

    let error = server
        .metadata("1")
        .await
        .expect_err("html is not a container");
    assert!(format!("{error:#}").contains("/library/metadata/1"));
}

#[cfg(unix)]
#[tokio::test]
async fn a_new_plex_login_drops_the_old_server_credentials_even_for_the_same_server() {
    let stub = MockServer::start().await;
    Mock::given(path("/api/v2/user"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&stub)
        .await;
    for (route, body) in [
        (
            "/api/v2/pins",
            serde_json::json!({"id": 1, "code": "TEST", "expiresIn": 5}),
        ),
        (
            "/api/v2/pins/1",
            serde_json::json!({"id": 1, "code": "TEST", "authToken": "NEW"}),
        ),
        (
            "/api/v2/resources",
            serde_json::json!([{
                "name": "home", "clientIdentifier": "same", "provides": "server"
            }]),
        ),
    ] {
        Mock::given(path(route))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&stub)
            .await;
    }
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.json");
    std::fs::write(&config, r#"{ "mouse":false }"#).unwrap();
    let state = dir.path().join("state.json");
    std::fs::write(&state, serde_json::json!({
        "client_id": "client", "server": {"kind": "plex"},
        "plex": {"token": "OLD", "server_id": "same", "server_uri": "http://old", "server_token": "STALE"}
    }).to_string()).unwrap();
    let result = tokio::process::Command::new(env!("CARGO_BIN_EXE_shelfmpv"))
        .args(["login", "plex"])
        .env("SHELFMPV_CONFIG", &config)
        .env("SHELFMPV_STATE", &state)
        .env("SHELFMPV_PLEX_TV", stub.uri())
        .env("PATH", dir.path())
        .output()
        .await
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(std::fs::read(config).unwrap(), br#"{ "mouse":false }"#);
    let state: shelfmpv::state::State =
        serde_json::from_slice(&std::fs::read(state).unwrap()).unwrap();
    assert_eq!(state.plex.token().unwrap(), "NEW");
    assert_eq!(state.plex.server_id.as_deref(), Some("same"));
    assert!(state.plex.connection().is_none());
}

#[tokio::test]
async fn creating_a_pin_asks_for_a_strong_code() {
    let stub = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/pins"))
        .and(query_param("strong", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 12345, "code": "AB12", "expiresIn": 900
        })))
        .mount(&stub)
        .await;

    let pin = auth::create_pin(&http(&stub)).await.expect("pin created");
    assert_eq!(pin.id, 12345);
    assert_eq!(pin.code, "AB12");
    assert_eq!(pin.expires_in, 900);
    assert!(pin.auth_token.is_none());
}

#[tokio::test]
async fn polling_waits_for_the_user_to_claim_the_pin() {
    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/pins/12345"))
        .and(query_param("code", "AB12"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "id": 12345, "code": "AB12" })),
        )
        .up_to_n_times(1)
        .mount(&stub)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/pins/12345"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 12345, "code": "AB12", "authToken": "CLAIMED"
        })))
        .mount(&stub)
        .await;

    let pin = auth::Pin {
        id: 12345,
        code: "AB12".into(),
        auth_token: None,
        expires_in: 30,
    };

    let token = auth::poll_pin(&http(&stub), &pin).await.expect("claimed");
    assert_eq!(token, "CLAIMED");
}

#[tokio::test]
async fn polling_gives_up_once_the_pin_expires() {
    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/pins/1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": 1, "code": "X" })),
        )
        .mount(&stub)
        .await;

    let pin = auth::Pin {
        id: 1,
        code: "X".into(),
        auth_token: None,
        expires_in: 1,
    };

    let error = auth::poll_pin(&http(&stub), &pin)
        .await
        .expect_err("expired");
    assert!(format!("{error:#}").contains("expired"));
}

#[tokio::test]
async fn a_rejected_token_is_reported_without_being_an_error() {
    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/user"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&stub)
        .await;

    assert!(!auth::validate(&http(&stub), "STALE").await.unwrap());
}

#[tokio::test]
async fn a_good_token_validates() {
    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/user"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": 1 })))
        .mount(&stub)
        .await;

    assert!(auth::validate(&http(&stub), "GOOD").await.unwrap());
}

#[tokio::test]
async fn a_server_error_during_validation_never_discards_the_token() {
    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/user"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&stub)
        .await;

    let error = auth::validate(&http(&stub), "GOOD")
        .await
        .expect_err("503 must not read as invalid");
    assert!(format!("{error:#}").contains("503"));
}

#[tokio::test]
async fn a_librarys_shelves_arrive_with_their_items_inline() {
    let (stub, server) = connected().await;
    Mock::given(method("GET"))
        .and(path("/hubs/sections/2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": { "Hub": [{
                "title": "Recently Added in TV Shows",
                "hubIdentifier": "home.television.recent",
                "type": "show",
                "size": 1,
                "Metadata": [{ "ratingKey": "10135", "type": "show", "title": "Andor" }]
            }]}
        })))
        .mount(&stub)
        .await;

    let shelves = server.section_hubs("2").await.expect("parses");

    let shelf = &shelves[0];
    assert_eq!(shelf.title.as_deref(), Some("Recently Added in TV Shows"));
    assert_eq!(shelf.items[0].title.as_deref(), Some("Andor"));
}

#[tokio::test]
async fn a_whole_season_of_stream_details_costs_one_request() {
    let (mock, server) = connected().await;
    Mock::given(method("GET"))
        .and(path("/library/metadata/20472,20761"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": { "Metadata": [
                { "ratingKey": "20472", "title": "One" },
                { "ratingKey": "20761", "title": "Two" },
            ]}
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let container = server
        .metadata_many(&["20472", "20761"])
        .await
        .expect("batch fetch");

    assert_eq!(container.items.len(), 2);
}

#[tokio::test]
async fn continue_watching_unwraps_the_hub_the_documented_path_returns() {
    let (mock, server) = connected().await;
    Mock::given(method("GET"))
        .and(path("/hubs/continueWatching"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": { "size": 1, "Hub": [{
                "hubIdentifier": "home.continue",
                "title": "Continue Watching",
                "Metadata": [
                    { "ratingKey": "1", "title": "One" },
                    { "ratingKey": "2", "title": "Two" },
                ],
            }]}
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let container = server.continue_watching().await.expect("fetch");

    let titles: Vec<_> = container
        .items
        .iter()
        .map(|item| item.title.as_deref().unwrap_or_default())
        .collect();
    assert_eq!(titles, ["One", "Two"]);
}

#[tokio::test]
async fn continue_watching_with_nothing_in_it_is_empty_rather_than_a_failure() {
    let (mock, server) = connected().await;
    Mock::given(method("GET"))
        .and(path("/hubs/continueWatching"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": { "size": 0 }
        })))
        .mount(&mock)
        .await;

    let container = server.continue_watching().await.expect("fetch");
    assert!(container.items.is_empty());
}

#[tokio::test]
async fn a_metadata_fetch_asks_for_intro_markers_and_reads_them_back() {
    let (mock, server) = connected().await;
    Mock::given(method("GET"))
        .and(path("/library/metadata/20472"))
        .and(query_param("includeMarkers", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": { "Metadata": [{
                "ratingKey": "20472",
                "title": "One",
                "Marker": [
                    { "type": "credits", "startTimeOffset": 2145000, "endTimeOffset": 2352000 },
                    { "type": "intro", "startTimeOffset": 5000, "endTimeOffset": 30000 },
                ],
            }]}
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let container = server.metadata("20472").await.expect("fetch");
    let markers = &container.items[0].markers;
    assert_eq!(markers.len(), 2);
    assert_eq!(markers[1].kind.as_deref(), Some("intro"));
    assert_eq!(markers[1].start_ms, Some(5_000));
    assert_eq!(markers[1].end_ms, Some(30_000));
}

#[tokio::test]
async fn an_item_without_markers_is_not_a_failure() {
    let (mock, server) = connected().await;
    Mock::given(method("GET"))
        .and(path("/library/metadata/1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": { "Metadata": [{ "ratingKey": "1", "title": "Bare" }]}
        })))
        .mount(&mock)
        .await;

    let container = server.metadata("1").await.expect("fetch");
    assert!(container.items[0].markers.is_empty());
}

#[tokio::test]
async fn a_track_choice_is_remembered_against_the_file() {
    let (mock, server) = connected().await;
    Mock::given(method("PUT"))
        .and(path("/library/parts/77"))
        .and(query_param("allParts", "1"))
        .and(query_param("audioStreamID", "102"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&mock)
        .await;

    server
        .select_streams(&Change {
            part_id: "77".into(),
            audio_stream_id: Some("102".into()),
            subtitle_stream_id: None,
        })
        .await
        .expect("the audio choice is saved");
}

#[tokio::test]
async fn a_rejected_track_choice_is_reported_rather_than_swallowed() {
    let (mock, server) = connected().await;
    Mock::given(method("PUT"))
        .and(path("/library/parts/77"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&mock)
        .await;

    assert!(server
        .select_streams(&Change {
            part_id: "77".into(),
            audio_stream_id: None,
            subtitle_stream_id: Some("0".into()),
        })
        .await
        .is_err());
}

#[tokio::test]
async fn a_remembered_address_that_still_answers_needs_no_trip_to_plex_tv() {
    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/identity"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": { "machineIdentifier": "server-id" }
        })))
        .expect(1)
        .mount(&stub)
        .await;

    http(&stub)
        .identify(&stub.uri(), "server-id")
        .await
        .expect("the shortcut should be taken");
}

#[tokio::test]
async fn a_remembered_address_that_refuses_identity_is_not_reused() {
    let stub = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/identity"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&stub)
        .await;

    assert!(
        http(&stub)
            .identify(&stub.uri(), "server-id")
            .await
            .is_err(),
        "a rejected probe has to fall back to discovery"
    );
}

#[tokio::test]
async fn a_remembered_address_that_has_gone_away_is_not_reused() {
    assert!(
        Http::new("test-client")
            .expect("client builds")
            .identify("http://127.0.0.1:1", "server-id")
            .await
            .is_err(),
        "an address that no longer answers has to fall back to discovery"
    );
}

async fn blackhole_url() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
    format!("http://{addr}")
}

async fn identity_after(server: &MockServer, delay: Duration) {
    Mock::given(method("GET"))
        .and(path("/identity"))
        .respond_with(ResponseTemplate::new(200).set_delay(delay).set_body_json(
            serde_json::json!({
                "MediaContainer": { "machineIdentifier": "server-id" }
            }),
        ))
        .mount(server)
        .await;
}

#[tokio::test]
async fn a_slow_local_address_still_wins_over_a_quick_remote_one() {
    let slow = MockServer::start().await;
    identity_after(&slow, Duration::from_millis(300)).await;
    let quick = MockServer::start().await;
    identity_ok(&quick).await;

    let resource = resource(
        vec![
            connection(&quick.uri(), false),
            connection(&slow.uri(), true),
        ],
        Some("SERVER"),
    );

    let stub = MockServer::start().await;
    let (server, _) = http(&stub).connect(&resource).await.expect("connects");

    assert_eq!(
        server.base,
        slow.uri(),
        "the better-ranked address should win even when it answers later"
    );
}

#[tokio::test]
async fn the_best_ranked_answer_returns_without_waiting_for_the_rest() {
    let quick = MockServer::start().await;
    identity_ok(&quick).await;
    let crawling = MockServer::start().await;
    identity_after(&crawling, Duration::from_secs(10)).await;

    let resource = resource(
        vec![
            connection(&quick.uri(), true),
            connection(&crawling.uri(), false),
        ],
        Some("SERVER"),
    );

    let stub = MockServer::start().await;
    let started = Instant::now();
    let (server, _) = http(&stub).connect(&resource).await.expect("connects");
    let waited = started.elapsed();

    assert_eq!(server.base, quick.uri());
    assert!(
        waited < Duration::from_secs(2),
        "should not have waited on the losing probe, took {waited:?}"
    );
}

#[tokio::test]
async fn a_local_address_that_hangs_gives_up_early_and_the_remote_answer_is_already_in() {
    let quick = MockServer::start().await;
    identity_ok(&quick).await;

    let resource = resource(
        vec![
            connection(&blackhole_url().await, true),
            connection(&quick.uri(), false),
        ],
        Some("SERVER"),
    );

    let stub = MockServer::start().await;
    let started = Instant::now();
    let (server, _) = http(&stub).connect(&resource).await.expect("connects");
    let waited = started.elapsed();

    assert_eq!(server.base, quick.uri());
    assert!(
        waited >= Duration::from_millis(300),
        "the local probe should have been waited out to keep the ranking, took {waited:?}"
    );
    assert!(
        waited < Duration::from_millis(1500),
        "a hanging local address should cost its own short timeout, not the remote one's, \
         and the remote probe should have run alongside it; took {waited:?}"
    );
}

#[tokio::test]
async fn no_usable_connection_reports_which_server_could_not_be_reached() {
    let resource = resource(vec![connection(&blackhole_url().await, true)], Some("T"));

    let stub = MockServer::start().await;
    let started = Instant::now();
    let failure = http(&stub)
        .connect(&resource)
        .await
        .expect_err("nothing answers");
    let waited = started.elapsed();

    assert!(
        waited < Duration::from_millis(1500),
        "a local probe should not be given the full remote timeout, took {waited:?}"
    );
    assert!(
        format!("{failure:#}").contains("could not reach server 'poemu'"),
        "unhelpful error: {failure:#}"
    );
}

#[tokio::test]
async fn two_dead_addresses_cost_one_timeout_between_them_not_one_each() {
    let quick = MockServer::start().await;
    identity_ok(&quick).await;

    let resource = resource(
        vec![
            connection(&blackhole_url().await, true),
            connection(&blackhole_url().await, true),
            connection(&quick.uri(), false),
        ],
        Some("SERVER"),
    );

    let stub = MockServer::start().await;
    let started = Instant::now();
    let (server, _) = http(&stub).connect(&resource).await.expect("connects");
    let waited = started.elapsed();

    assert_eq!(server.base, quick.uri());
    assert!(
        waited < Duration::from_millis(800),
        "the two dead probes should have been in flight together, so their timeouts \
         overlap instead of adding up; took {waited:?}"
    );
}
