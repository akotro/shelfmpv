use anyhow::Result;
use shelfmpv::connect::{reach, Reached};
use shelfmpv::plex::Http;
use shelfmpv::state::{PlexAccount, State};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn http(plex_tv: &MockServer) -> Http {
    Http::new("test-client")
        .expect("client builds")
        .with_plex_tv(plex_tv.uri())
}

fn signed_in(server_uri: Option<&str>, server_token: Option<&str>) -> State {
    State {
        client_id: "test-client".into(),
        server: None,
        plex: PlexAccount {
            token: Some("ACCOUNT".into()),
            server_id: Some("server-id".into()),
            server_uri: server_uri.map(str::to_string),
            server_token: server_token.map(str::to_string),
        },
        jellyfin: Vec::new(),
    }
}

// Port 1 needs privileges to bind, so nothing answers; a dropped mock server would flake.
const DEAD: &str = "http://127.0.0.1:1";

fn failed(result: Result<Reached>) -> String {
    match result {
        Err(e) => format!("{e:#}"),
        Ok(_) => panic!("this should not have reached a server"),
    }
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

async fn resources(plex_tv: &MockServer, body: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path("/api/v2/resources"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(plex_tv)
        .await;
}

async fn one_server(plex_tv: &MockServer, uri: &str) {
    resources(
        plex_tv,
        serde_json::json!([{
            "name": "poemu",
            "clientIdentifier": "server-id",
            "provides": "server",
            "accessToken": "SERVER",
            "connections": [
                { "uri": uri, "protocol": "http", "local": true }
            ],
        }]),
    )
    .await;
}

#[tokio::test]
async fn a_remembered_address_is_used_without_asking_plex_tv() {
    let server = MockServer::start().await;
    identity_ok(&server).await;
    let plex_tv = MockServer::start().await;

    let state = signed_in(Some(&server.uri()), Some("SERVER"));
    let reached = reach(&http(&plex_tv), &state).await.expect("reaches");

    match reached {
        Reached::Cache(found) => assert_eq!(found.base(), server.uri()),
        Reached::Discovery { .. } => panic!("should not have gone to plex.tv"),
        Reached::Given(_) => panic!("a Plex server is never simply given"),
    }

    let asked = plex_tv.received_requests().await.expect("recorded");
    assert!(
        asked.is_empty(),
        "plex.tv was contacted {} time(s) despite a good cached address",
        asked.len()
    );
}

#[tokio::test]
async fn a_cached_identity_probe_never_carries_the_token() {
    let server = MockServer::start().await;
    identity_ok(&server).await;
    let plex_tv = MockServer::start().await;

    let state = signed_in(Some(&server.uri()), Some("SERVER"));
    reach(&http(&plex_tv), &state).await.expect("reaches");

    let probe = &server.received_requests().await.expect("recorded")[0];
    assert!(!probe.headers.contains_key("X-Plex-Token"));
}

#[tokio::test]
async fn a_different_server_at_the_cached_address_triggers_rediscovery() {
    let old = MockServer::start().await;
    Mock::given(path("/identity"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": {"machineIdentifier": "somebody-else"}
        })))
        .mount(&old)
        .await;
    let right = MockServer::start().await;
    identity_ok(&right).await;
    let plex_tv = MockServer::start().await;
    one_server(&plex_tv, &right.uri()).await;

    let state = signed_in(Some(&old.uri()), Some("OLD"));
    let reached = reach(&http(&plex_tv), &state).await.unwrap();
    assert!(matches!(reached, Reached::Discovery { server, .. } if server.base() == right.uri()));
    let requests = old.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert!(!requests[0].headers.contains_key("X-Plex-Token"));
}

#[tokio::test]
async fn a_cache_without_a_saved_identity_is_not_probed() {
    let old = MockServer::start().await;
    identity_ok(&old).await;
    let right = MockServer::start().await;
    identity_ok(&right).await;
    let plex_tv = MockServer::start().await;
    one_server(&plex_tv, &right.uri()).await;
    let mut state = signed_in(Some(&old.uri()), Some("OLD"));
    state.plex.server_id = None;
    let reached = reach(&http(&plex_tv), &state).await.unwrap();
    assert!(
        matches!(reached, Reached::Discovery { server, id, .. } if server.base() == right.uri() && id == "server-id")
    );
    assert!(old.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_stale_remembered_address_falls_back_to_plex_tv() {
    let moved_to = MockServer::start().await;
    identity_ok(&moved_to).await;
    let plex_tv = MockServer::start().await;
    one_server(&plex_tv, &moved_to.uri()).await;

    let state = signed_in(Some(DEAD), Some("OLD"));
    let reached = reach(&http(&plex_tv), &state).await.expect("rediscovers");

    match reached {
        Reached::Discovery { server, token, .. } => {
            assert_eq!(server.base(), moved_to.uri());
            assert_eq!(
                token, "SERVER",
                "the refreshed server token should come back"
            );
        }
        Reached::Cache(_) => panic!("the dead address should not have been accepted"),
        Reached::Given(_) => panic!("a Plex server is never simply given"),
    }
}

#[tokio::test]
async fn with_nothing_remembered_the_address_comes_from_plex_tv() {
    let server = MockServer::start().await;
    identity_ok(&server).await;
    let plex_tv = MockServer::start().await;
    one_server(&plex_tv, &server.uri()).await;

    let reached = reach(&http(&plex_tv), &signed_in(None, None))
        .await
        .expect("discovers");

    match reached {
        Reached::Discovery { server: found, .. } => assert_eq!(found.base(), server.uri()),
        Reached::Cache(_) => panic!("nothing was remembered, so there was nothing to reuse"),
        Reached::Given(_) => panic!("a Plex server is never simply given"),
    }
}

#[tokio::test]
async fn an_address_without_its_token_is_not_reused() {
    let server = MockServer::start().await;
    identity_ok(&server).await;
    let plex_tv = MockServer::start().await;
    one_server(&plex_tv, &server.uri()).await;

    let state = signed_in(Some(&server.uri()), None);
    let reached = reach(&http(&plex_tv), &state).await.expect("discovers");

    assert!(
        matches!(reached, Reached::Discovery { .. }),
        "an address is useless without the token that goes with it"
    );
}

#[tokio::test]
async fn a_configured_server_that_has_left_the_account_is_reported() {
    let plex_tv = MockServer::start().await;
    resources(
        &plex_tv,
        serde_json::json!([{
            "name": "somewhere else",
            "clientIdentifier": "other-id",
            "provides": "server",
            "accessToken": "T",
        }]),
    )
    .await;

    let failure = failed(reach(&http(&plex_tv), &signed_in(None, None)).await);

    assert!(
        failure.contains("saved server server-id is no longer available"),
        "unhelpful error: {failure}"
    );
}

#[tokio::test]
async fn signing_in_with_no_servers_says_so() {
    let plex_tv = MockServer::start().await;
    resources(&plex_tv, serde_json::json!([])).await;

    let mut state = signed_in(None, None);
    state.plex.server_id = None;

    let failure = failed(reach(&http(&plex_tv), &state).await);

    assert!(
        failure.contains("no servers on this account"),
        "unhelpful error: {failure}"
    );
}

#[tokio::test]
async fn several_servers_and_no_choice_asks_the_user_to_pick() {
    let plex_tv = MockServer::start().await;
    resources(
        &plex_tv,
        serde_json::json!([
            { "name": "one", "clientIdentifier": "a", "provides": "server", "accessToken": "T" },
            { "name": "two", "clientIdentifier": "b", "provides": "server", "accessToken": "T" },
        ]),
    )
    .await;

    let mut state = signed_in(None, None);
    state.plex.server_id = None;

    let failure = failed(reach(&http(&plex_tv), &state).await);

    assert!(
        failure.contains("use-server"),
        "the error should say how to choose: {failure}"
    );
}

#[tokio::test]
async fn reaching_out_at_all_requires_being_signed_in() {
    let plex_tv = MockServer::start().await;

    let mut state = signed_in(None, None);
    state.plex.token = None;

    let failure = failed(reach(&http(&plex_tv), &state).await);

    assert!(
        failure.contains("shelfmpv login"),
        "unhelpful error: {failure}"
    );
}
