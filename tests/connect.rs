use std::time::{Duration, Instant};

use anyhow::Result;
use shelfmpv::connect::{reach, Reached, Reaching};
use shelfmpv::plex::discover::reach_all;
use shelfmpv::plex::{Http, Server};
use shelfmpv::state::{PlexAccount, PlexConnection, PlexServer, Route, State};
use tokio::sync::mpsc;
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
            ..PlexAccount::default()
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
    identity(server, "server-id").await;
}

async fn identity(server: &MockServer, id: &str) {
    Mock::given(method("GET"))
        .and(path("/identity"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "MediaContainer": { "machineIdentifier": id }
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

fn known(id: &str, uri: &str) -> PlexServer {
    PlexServer {
        id: id.into(),
        name: id.into(),
        owned: false,
        connection: Some(PlexConnection {
            uri: uri.into(),
            token: format!("{id}-saved"),
            route: Route::Remote,
        }),
    }
}

fn knowing(servers: Vec<PlexServer>) -> PlexAccount {
    PlexAccount {
        token: Some("ACCOUNT".into()),
        servers,
        ..PlexAccount::default()
    }
}

fn listed(id: &str, owned: bool, uri: &str, local: bool, relay: bool) -> serde_json::Value {
    serde_json::json!({
        "name": id,
        "clientIdentifier": id,
        "provides": "server",
        "accessToken": format!("{id}-fresh"),
        "owned": owned,
        "connections": [{ "uri": uri, "protocol": "http", "local": local, "relay": relay }],
    })
}

async fn everything(http: &Http, account: &PlexAccount) -> (Vec<PlexServer>, Vec<Server>) {
    let (tx, mut rx) = mpsc::channel(8);
    let servers = reach_all(http, account, tx).await.expect("plex.tv answers");
    let mut found = Vec::new();
    while let Some((_, server)) = rx.recv().await {
        found.push(server);
    }
    (servers, found)
}

#[tokio::test]
async fn a_dead_or_silent_server_does_not_hold_up_a_live_one() {
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent = format!("http://{}", silent.local_addr().unwrap());
    let live = MockServer::start().await;
    identity(&live, "live").await;
    let plex_tv = MockServer::start().await;
    Mock::given(path("/api/v2/resources"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&plex_tv)
        .await;
    let account = knowing(vec![
        known("silent", &silent),
        known("dead", DEAD),
        known("live", &live.uri()),
    ]);

    let (tx, mut rx) = mpsc::channel(8);
    let http = http(&plex_tv);
    let reached = reach_all(&http, &account, tx).await;
    assert!(reached.is_err(), "plex.tv failed");
    let (first, server) = rx.recv().await.expect("the live one answers");

    assert_eq!(first.id, "live");
    assert_eq!(server.base, live.uri());
    assert!(
        matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)),
        "it should be handed over while the silent one is still being waited for"
    );
    assert!(rx.recv().await.is_none(), "nothing else answers");
}

#[tokio::test]
async fn a_silent_saved_server_does_not_hold_up_what_plex_tv_lists() {
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent = format!("http://{}", silent.local_addr().unwrap());
    let new = MockServer::start().await;
    identity(&new, "new").await;
    let near = MockServer::start().await;
    identity(&near, "moving").await;
    let far = MockServer::start().await;
    Mock::given(path("/identity"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(200))
                .set_body_json(serde_json::json!({
                    "MediaContainer": { "machineIdentifier": "moving" }
                })),
        )
        .mount(&far)
        .await;
    let plex_tv = MockServer::start().await;
    let list = serde_json::json!([
        listed("silent", false, DEAD, true, false),
        listed("new", false, &new.uri(), true, false),
        listed("moving", false, &near.uri(), true, false),
    ]);
    resources(&plex_tv, list).await;
    let account = knowing(vec![known("silent", &silent), known("moving", &far.uri())]);

    let (tx, mut rx) = mpsc::channel(8);
    let http = http(&plex_tv);
    let started = Instant::now();
    let reaching = tokio::spawn(async move { reach_all(&http, &account, tx).await });
    let mut sent = Vec::new();
    for _ in 0..3 {
        sent.push(rx.recv().await.expect("three answers").1.base);
    }
    let waited = started.elapsed();

    assert_eq!(
        sent,
        [new.uri(), far.uri(), near.uri()],
        "a better address follows the same server's saved one"
    );
    assert!(
        waited < Duration::from_secs(1),
        "the silent server takes 1.5 s to give up on, and nobody should wait for it; took {waited:?}"
    );
    assert_eq!(reaching.await.unwrap().unwrap().len(), 3);
}

#[tokio::test]
async fn another_machine_at_a_saved_address_never_sees_a_token() {
    let stranger = MockServer::start().await;
    identity(&stranger, "stranger").await;
    let moved_to = MockServer::start().await;
    identity(&moved_to, "moved").await;
    let plex_tv = MockServer::start().await;
    let list = serde_json::json!([listed("moved", false, &moved_to.uri(), true, false)]);
    resources(&plex_tv, list).await;
    let account = knowing(vec![known("moved", &stranger.uri())]);

    let (servers, found) = everything(&http(&plex_tv), &account).await;

    let bases: Vec<_> = found.iter().map(|server| server.base.clone()).collect();
    assert_eq!(bases, [moved_to.uri()]);
    let connection = PlexConnection {
        uri: moved_to.uri(),
        token: "moved-fresh".into(),
        route: Route::Local,
    };
    assert_eq!(servers[0].connection, Some(connection));
    let asked = stranger.received_requests().await.unwrap();
    assert_eq!(asked.len(), 1);
    assert!(!asked[0].headers.contains_key("X-Plex-Token"));
}

#[tokio::test]
async fn servers_are_listed_owned_first_then_by_how_they_were_reached() {
    let plex_tv = MockServer::start().await;
    let mut stubs = Vec::new();
    let mut list = vec![
        listed("a-never-reached", false, DEAD, true, false),
        listed("away", false, DEAD, true, false),
    ];
    for (id, owned, local, relay) in [
        ("b-relay", false, false, true),
        ("c-remote", false, false, false),
        ("d-local", false, true, false),
        ("e-owned-relay", true, false, true),
        ("saved", false, true, false),
    ] {
        let stub = MockServer::start().await;
        identity(&stub, id).await;
        list.push(listed(id, owned, &stub.uri(), local, relay));
        stubs.push(stub);
    }
    resources(&plex_tv, list.into()).await;
    let away = known("away", DEAD);
    let mut saved = known("saved", &stubs[4].uri());
    saved.connection.as_mut().unwrap().route = Route::Local;
    let account = knowing(vec![away, saved, known("left-the-account", DEAD)]);

    let (servers, found) = everything(&http(&plex_tv), &account).await;

    let order: Vec<_> = servers.iter().map(|server| server.id.as_str()).collect();
    assert_eq!(
        order,
        [
            "e-owned-relay",
            "d-local",
            "saved",
            "away",
            "c-remote",
            "b-relay",
            "a-never-reached",
        ]
    );
    assert_eq!(found.len(), 5);
    let kept = servers[3].connection.as_ref().expect("its entry is kept");
    assert_eq!((kept.uri.as_str(), kept.route), (DEAD, Route::Remote));
    let asked = stubs[4].received_requests().await.unwrap();
    assert_eq!(
        asked.len(),
        1,
        "one that answered at a local address is not asked again"
    );
}

#[tokio::test]
async fn a_subcommand_that_rediscovers_the_primary_keeps_all_servers_chosen() {
    let server = MockServer::start().await;
    identity_ok(&server).await;
    let plex_tv = MockServer::start().await;
    one_server(&plex_tv, &server.uri()).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.json");
    let mut state = signed_in(Some(DEAD), Some("OLD"));
    state.plex.all_servers = true;
    std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();

    tokio::process::Command::new(env!("CARGO_BIN_EXE_shelfmpv"))
        .arg("sections")
        .env("SHELFMPV_CONFIG", dir.path().join("config.json"))
        .env("SHELFMPV_STATE", &path)
        .env("SHELFMPV_PLEX_TV", plex_tv.uri())
        .output()
        .await
        .unwrap();

    let saved: State = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved.plex.server_uri, Some(server.uri()));
    assert!(saved.plex.all_servers);
}

#[tokio::test]
async fn a_server_that_answered_remotely_is_sent_again_only_if_a_better_route_wins() {
    let mut stubs = Vec::new();
    for id in ["moving", "moving", "staying", "staying", "stuck"] {
        let stub = MockServer::start().await;
        identity(&stub, id).await;
        stubs.push(stub);
    }
    let [far, near, saved, no_better, stuck] = [0, 1, 2, 3, 4].map(|n| stubs[n].uri());
    let plex_tv = MockServer::start().await;
    let list = serde_json::json!([
        listed("moving", false, &near, true, false),
        listed("staying", false, &no_better, false, false),
        listed("stuck", false, DEAD, true, false),
    ]);
    resources(&plex_tv, list).await;
    let account = knowing(vec![
        known("moving", &far),
        known("staying", &saved),
        known("stuck", &stuck),
    ]);

    let (servers, found) = everything(&http(&plex_tv), &account).await;

    let mut sent: Vec<_> = found.iter().map(|server| server.base.clone()).collect();
    sent.sort();
    let mut expected = [far, near.clone(), saved.clone(), stuck.clone()];
    expected.sort();
    assert_eq!(sent, expected, "only the better address is sent as well");

    let returned: Vec<_> = (servers.into_iter())
        .map(|server| server.connection.expect("connected"))
        .collect();
    let connection = |uri, token: &str, route| PlexConnection {
        uri,
        token: token.into(),
        route,
    };
    assert_eq!(
        returned,
        [
            connection(near, "moving-fresh", Route::Local),
            connection(saved, "staying-fresh", Route::Remote),
            connection(stuck, "stuck-fresh", Route::Remote),
        ]
    );
}

#[tokio::test]
async fn choosing_all_servers_leaves_the_subcommands_on_the_primary() {
    let mut stubs = Vec::new();
    for id in ["shared", "owned"] {
        let stub = MockServer::start().await;
        identity(&stub, id).await;
        Mock::given(path("/library/sections/all"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": { "Directory": [{ "key": "1", "title": format!("{id} films") }] }
            })))
            .mount(&stub)
            .await;
        stubs.push(stub);
    }
    let plex_tv = MockServer::start().await;
    let list = serde_json::json!([
        listed("shared", false, &stubs[0].uri(), true, false),
        listed("owned", true, &stubs[1].uri(), false, false),
    ]);
    resources(&plex_tv, list).await;

    for (chosen, primary) in [(Some("shared"), "shared"), (None, "owned")] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut state = signed_in(None, None);
        state.plex.server_id = chosen.map(String::from);
        std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
        let run = async |args: &[&str]| {
            let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_shelfmpv"))
                .args(args)
                .env("SHELFMPV_CONFIG", dir.path().join("config.json"))
                .env("SHELFMPV_STATE", &path)
                .env("SHELFMPV_PLEX_TV", plex_tv.uri())
                .output()
                .await
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap()
        };

        run(&["use-server", "--all"]).await;
        let sections = run(&["sections"]).await;

        assert!(sections.contains(&format!("{primary} films")), "{sections}");
        let saved: State = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(saved.uses_all_plex());
        assert_eq!(saved.plex.server_id.as_deref(), Some(primary));
        let known: Vec<_> = (saved.plex.servers.iter())
            .map(|known| (known.id.as_str(), known.connection.is_some()))
            .collect();
        assert_eq!(known, [("owned", true), ("shared", true)]);
    }
}

#[tokio::test]
async fn a_primary_is_found_without_asking_twice_or_losing_an_answer() {
    // More than the channel holds.
    let ids: Vec<_> = ('a'..='l').map(String::from).collect();
    let servers = MockServer::start().await;
    let mut list = Vec::new();
    for id in &ids {
        Mock::given(path(format!("/{id}/identity")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": { "machineIdentifier": id }
            })))
            .mount(&servers)
            .await;
        let uri = format!("{}/{id}", servers.uri());
        list.push(listed(id, id == "k", &uri, true, false));
    }
    let plex_tv = MockServer::start().await;
    Mock::given(path("/api/v2/resources"))
        .respond_with(ResponseTemplate::new(200).set_body_json(list))
        .up_to_n_times(1)
        .mount(&plex_tv)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.json");
    let mut state = signed_in(None, None);
    state.plex.server_id = None;
    std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    // The other tests here only read this in a process of their own, where they set it.
    std::env::set_var("SHELFMPV_STATE", &path);

    let mut reaching = Reaching::start(http(&plex_tv), state);
    reaching.any().await.expect("one answers");
    tokio::time::timeout(Duration::from_secs(10), reaching.choose())
        .await
        .expect("no answer is left blocking the rest")
        .expect("the list already asked for is enough");

    assert_eq!(reaching.state.plex.server_id.as_deref(), Some("k"));
    let mut answered = Vec::new();
    while let Some((known, _)) = reaching.next().await {
        answered.push(known.id);
    }
    answered.sort();
    assert_eq!(answered, ids);
    let first = &reaching.finish().await.expect("still known")[0];
    assert_eq!(first.id, "k");
}
