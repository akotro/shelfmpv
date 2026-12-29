use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Path, Query, Request, State};
use axum::handler::Handler;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, MethodRouter};
use axum::Router;
use tokio::sync::mpsc;

use super::xml::Element;
use super::{Nav, Remote, Shared, BUSY_WAIT, POLL_WAIT};
use crate::cast::{Chosen, STEP_MS};
use crate::event::Msg;
use crate::playback::{Command, Pick};

#[derive(Clone)]
struct Ctx {
    shared: Arc<Shared>,
    tx: mpsc::Sender<Msg>,
}

pub async fn serve(listener: tokio::net::TcpListener, shared: Arc<Shared>, tx: mpsc::Sender<Msg>) {
    let ctx = Ctx { shared, tx };
    let app = Router::new()
        .route("/resources", endpoint(resources))
        .route("/player/timeline/poll", endpoint(poll))
        .route("/player/timeline/subscribe", endpoint(subscribe))
        .route("/player/timeline/unsubscribe", endpoint(unsubscribe))
        .route("/player/playback/playMedia", endpoint(play_media))
        .route("/player/application/playMedia", endpoint(play_media))
        .route("/player/playback/play", endpoint(play))
        .route("/player/playback/pause", endpoint(pause))
        .route("/player/playback/playPause", endpoint(play_pause))
        .route("/player/playback/stop", endpoint(stop))
        .route("/player/playback/seekTo", endpoint(seek_to))
        .route("/player/playback/stepForward", endpoint(step_forward))
        .route("/player/playback/stepBack", endpoint(step_back))
        .route("/player/playback/skipNext", endpoint(skip_next))
        .route("/player/playback/skipPrevious", endpoint(skip_previous))
        .route("/player/playback/setParameters", endpoint(set_parameters))
        .route("/player/playback/setStreams", endpoint(set_streams))
        .route("/player/navigation/{action}", endpoint(navigate))
        .fallback(unknown)
        .layer(middleware::from_fn_with_state(
            ctx.shared.clone(),
            local_controller,
        ))
        .with_state(ctx);

    let service = app.into_make_service_with_connect_info::<SocketAddr>();
    if let Err(e) = axum::serve(listener, service).await {
        tracing::warn!("the cast control server stopped: {e}");
    }
}

async fn local_controller(
    State(shared): State<Arc<Shared>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    if !super::nearby(peer.ip()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let headers = request.headers();
    let origin = headers.get("origin").cloned();
    if let Some(value) = &origin {
        let target = shared.target.lock().unwrap();
        if headers.get_all("origin").iter().count() != 1
            || !(value == "https://app.plex.tv"
                || target.web_origin.as_deref().is_some_and(|web| value == web))
        {
            return StatusCode::FORBIDDEN.into_response();
        }
    } else if headers.contains_key("sec-fetch-site") || headers.contains_key("referer") {
        return StatusCode::FORBIDDEN.into_response();
    }

    let mut response = next.run(request).await;
    let out = response.headers_mut();
    out.append("vary", HeaderValue::from_static("Origin"));
    if let Some(origin) = origin {
        out.insert("access-control-allow-origin", origin);
        out.insert(
            "access-control-expose-headers",
            HeaderValue::from_static("X-Plex-Client-Identifier"),
        );
    }
    response
}

// Plex sends GETs, the browser script POSTs, and pages preflight, so every endpoint
// answers all three.
fn endpoint<H, T>(handler: H) -> MethodRouter<Ctx>
where
    H: Handler<T, Ctx> + Clone,
    T: 'static,
{
    get(handler.clone()).post(handler).options(preflight)
}

async fn preflight(headers: HeaderMap) -> Response {
    let allowed = headers
        .get("access-control-request-headers")
        .cloned()
        .unwrap_or_else(|| HeaderValue::from_static("x-plex-client-identifier"));
    let mut response = StatusCode::OK.into_response();
    let out = response.headers_mut();
    out.insert(
        "access-control-allow-methods",
        HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    out.insert("access-control-allow-headers", allowed);
    out.insert(
        "access-control-max-age",
        HeaderValue::from_static("1209600"),
    );
    response
}

fn xml(body: String) -> Response {
    let mut response = body.into_response();
    let headers = response.headers_mut();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("text/xml;charset=utf-8"),
    );
    response
}

// A controller reads the code, not the HTTP status, so a refusal is still a 200.
fn ack() -> Response {
    xml(Element::new("Response")
        .attr("code", 200)
        .attr("status", "OK")
        .document())
}

fn client(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-plex-client-identifier")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

fn device(headers: &HeaderMap, id: &str) -> String {
    for name in ["x-plex-device-name", "x-plex-product", "x-plex-device"] {
        if let Some(value) = headers.get(name).and_then(|value| value.to_str().ok()) {
            if !value.is_empty() {
                return value.to_string();
            }
        }
    }
    id.to_string()
}

type Params = HashMap<String, String>;

fn number(params: &Params, name: &str) -> Option<i64> {
    params.get(name)?.parse().ok()
}

fn note(ctx: &Ctx, headers: &HeaderMap, params: &Params) {
    let Some(id) = client(headers) else {
        return;
    };
    let name = device(&headers.clone(), &id);
    ctx.shared.saw(id, name, None, number(params, "commandID"));
}

async fn ask(ctx: &Ctx, remote: Remote) -> Response {
    if let Err(e) = ctx.tx.send_timeout(Msg::Cast(remote), BUSY_WAIT).await {
        tracing::warn!("dropped a cast command: the app is not keeping up ({e})");
        return xml(Element::new("Response")
            .attr("code", 503)
            .attr("status", "Player is busy")
            .document());
    }
    ack()
}

async fn resources(State(ctx): State<Ctx>) -> Response {
    xml(ctx.shared.resources())
}

async fn poll(
    State(ctx): State<Ctx>,
    headers: HeaderMap,
    Query(params): Query<Params>,
) -> Response {
    note(&ctx, &headers, &params);
    let command_id = number(&params, "commandID");

    if params.get("wait").map(String::as_str) == Some("1") {
        let mut revision = ctx.shared.revision.subscribe();
        let _ = tokio::time::timeout(POLL_WAIT, revision.changed()).await;
    }
    xml(ctx.shared.timeline(command_id))
}

async fn subscribe(
    State(ctx): State<Ctx>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(params): Query<Params>,
) -> Response {
    let Some(id) = client(&headers) else {
        return ack();
    };
    let Some(port) = number(&params, "port") else {
        return ack();
    };
    let protocol = match params.get("protocol").map(String::as_str) {
        Some("https") => "https",
        _ => "http",
    };
    // Pushes go back to where the request came from, never to an address it names,
    // so a controller cannot aim our traffic at a third party.
    let host = peer.ip();
    let name = device(&headers, &id);
    ctx.shared.subscribe(
        id,
        name,
        format!("{protocol}://{host}:{port}"),
        number(&params, "commandID").unwrap_or(0),
    );
    xml(ctx.shared.timeline(number(&params, "commandID")))
}

async fn unsubscribe(State(ctx): State<Ctx>, headers: HeaderMap) -> Response {
    if let Some(id) = client(&headers) {
        ctx.shared.unsubscribe(&id);
    }
    ack()
}

async fn play_media(
    State(ctx): State<Ctx>,
    headers: HeaderMap,
    Query(params): Query<Params>,
) -> Response {
    let Some(key) = params.get("key").filter(|key| {
        key.strip_prefix("/library/metadata/")
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
    }) else {
        return xml(Element::new("Response")
            .attr("code", 400)
            .attr("status", "Invalid media key")
            .document());
    };
    note(&ctx, &headers, &params);
    ask(
        &ctx,
        Remote::Play(Chosen {
            server: params.get("machineIdentifier").cloned(),
            ..Chosen::new(key, number(&params, "offset").unwrap_or(0).max(0))
        }),
    )
    .await
}

macro_rules! simple {
    ($name:ident => $remote:expr) => {
        async fn $name(
            State(ctx): State<Ctx>,
            headers: HeaderMap,
            Query(params): Query<Params>,
        ) -> Response {
            note(&ctx, &headers, &params);
            ask(&ctx, $remote).await
        }
    };
}

simple!(play => Remote::Player(Command::Play));
simple!(pause => Remote::Player(Command::Pause));
simple!(play_pause => Remote::Player(Command::TogglePause));
simple!(stop => Remote::Stop);
simple!(skip_next => Remote::Player(Command::Next));
simple!(skip_previous => Remote::Player(Command::Previous));
simple!(step_forward => Remote::Player(Command::SeekBy(STEP_MS)));
simple!(step_back => Remote::Player(Command::SeekBy(-STEP_MS)));

async fn seek_to(
    State(ctx): State<Ctx>,
    headers: HeaderMap,
    Query(params): Query<Params>,
) -> Response {
    note(&ctx, &headers, &params);
    let Some(offset) = number(&params, "offset") else {
        return ack();
    };
    ask(&ctx, Remote::Player(Command::SeekTo(offset.max(0)))).await
}

async fn set_parameters(
    State(ctx): State<Ctx>,
    headers: HeaderMap,
    Query(params): Query<Params>,
) -> Response {
    note(&ctx, &headers, &params);
    let Some(volume) = number(&params, "volume") else {
        return ack();
    };
    ask(&ctx, Remote::Player(Command::Volume(volume))).await
}

async fn set_streams(
    State(ctx): State<Ctx>,
    headers: HeaderMap,
    Query(params): Query<Params>,
) -> Response {
    note(&ctx, &headers, &params);
    let audio = params.get("audioStreamID").cloned();
    // Plex's way of saying none: there is no stream 0.
    let subtitle = params.get("subtitleStreamID").map(|id| match id.as_str() {
        "0" => Pick::Off,
        _ => Pick::Stream(id.clone()),
    });
    if audio.is_none() && subtitle.is_none() {
        return ack();
    }
    ask(
        &ctx,
        Remote::Player(Command::SetStreams { audio, subtitle }),
    )
    .await
}

async fn navigate(
    State(ctx): State<Ctx>,
    Path(action): Path<String>,
    headers: HeaderMap,
    Query(params): Query<Params>,
) -> Response {
    note(&ctx, &headers, &params);
    let Some(nav) = Nav::named(&action) else {
        return ack();
    };
    ask(&ctx, Remote::Navigate(nav)).await
}

async fn unknown(method: axum::http::Method, uri: axum::http::Uri) -> Response {
    // Not the query: controllers put their Plex token in it.
    let path = uri.path();
    tracing::debug!("a controller asked for something we do not do: {method} {path}");
    (
        StatusCode::NOT_FOUND,
        xml(Element::new("Response")
            .attr("code", 404)
            .attr("status", "Not implemented")
            .document()),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cast::plex::{Player, Snapshot, Target};
    use crate::playback::Kind;
    use std::time::Duration;

    struct Harness {
        address: SocketAddr,
        shared: Arc<Shared>,
        rx: mpsc::Receiver<Msg>,
        client: reqwest::Client,
    }

    impl Harness {
        async fn start() -> Self {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let address = listener.local_addr().unwrap();
            let shared = Shared::new(
                Player::new("player-1", "workshop", address.port()),
                Target::new("server-1", "https://pms.example.com:32400"),
            );
            let (tx, rx) = mpsc::channel(16);
            tokio::spawn(serve(listener, shared.clone(), tx));

            Self {
                address,
                shared,
                rx,
                client: reqwest::Client::new(),
            }
        }

        fn url(&self, path: &str) -> String {
            format!("http://{}{path}", self.address)
        }

        async fn get(&self, path: &str) -> reqwest::Response {
            self.client
                .get(self.url(path))
                .header("X-Plex-Client-Identifier", "phone-1")
                .send()
                .await
                .unwrap()
        }

        async fn body(&self, path: &str) -> String {
            self.get(path).await.text().await.unwrap()
        }

        fn asked(&mut self) -> Remote {
            match self.rx.try_recv() {
                Ok(Msg::Cast(remote)) => remote,
                Ok(_) => panic!("the app was sent something other than a cast command"),
                Err(e) => panic!("the app was asked for nothing: {e}"),
            }
        }

        fn asked_nothing(&mut self) {
            assert!(
                self.rx.try_recv().is_err(),
                "the app was asked to do something it should have ignored"
            );
        }
    }

    #[tokio::test]
    async fn resources_describes_this_player() {
        let harness = Harness::start().await;
        let body = harness.body("/resources").await;
        assert!(body.contains("machineIdentifier=\"player-1\""), "{body}");
        assert!(body.contains("title=\"workshop\""), "{body}");
    }

    #[tokio::test]
    async fn a_command_is_acknowledged_and_passed_to_the_app() {
        let mut harness = Harness::start().await;
        let response = harness.get("/player/playback/playPause?commandID=3").await;

        assert_eq!(response.status(), 200);
        assert!(response.text().await.unwrap().contains("code=\"200\""));
        assert_eq!(harness.asked(), Remote::Player(Command::TogglePause));
    }

    #[tokio::test]
    async fn a_command_there_is_no_room_for_is_not_acknowledged() {
        let mut harness = Harness::start().await;
        for _ in 0..harness.rx.max_capacity() {
            harness.get("/player/playback/pause").await;
        }
        let refused = harness.body("/player/playback/play").await;
        assert!(refused.contains("code=\"503\""), "{refused}");

        while harness.rx.try_recv().is_ok() {}
        let taken = harness.body("/player/playback/play").await;
        assert!(taken.contains("code=\"200\""), "{taken}");
        assert_eq!(harness.asked(), Remote::Player(Command::Play));
    }

    #[tokio::test]
    async fn each_playback_endpoint_maps_to_its_own_command() {
        let mut harness = Harness::start().await;
        for (path, expected) in [
            ("play", Remote::Player(Command::Play)),
            ("pause", Remote::Player(Command::Pause)),
            ("stop", Remote::Stop),
            ("skipNext", Remote::Player(Command::Next)),
            ("skipPrevious", Remote::Player(Command::Previous)),
            ("stepForward", Remote::Player(Command::SeekBy(STEP_MS))),
            ("stepBack", Remote::Player(Command::SeekBy(-STEP_MS))),
        ] {
            harness.get(&format!("/player/playback/{path}")).await;
            assert_eq!(harness.asked(), expected, "{path}");
        }
    }

    #[tokio::test]
    async fn seeking_carries_the_position_asked_for() {
        let mut harness = Harness::start().await;
        harness.get("/player/playback/seekTo?offset=90000").await;
        assert_eq!(harness.asked(), Remote::Player(Command::SeekTo(90_000)));
    }

    #[tokio::test]
    async fn a_seek_to_nowhere_is_ignored_rather_than_guessed_at() {
        let mut harness = Harness::start().await;
        harness.get("/player/playback/seekTo").await;
        harness.asked_nothing();

        harness.get("/player/playback/seekTo?offset=later").await;
        harness.asked_nothing();
    }

    #[tokio::test]
    async fn a_negative_seek_lands_at_the_beginning_instead_of_before_it() {
        let mut harness = Harness::start().await;
        harness.get("/player/playback/seekTo?offset=-5000").await;
        assert_eq!(harness.asked(), Remote::Player(Command::SeekTo(0)));
    }

    #[tokio::test]
    async fn playing_something_carries_its_server_its_key_and_where_to_start() {
        let mut harness = Harness::start().await;
        harness
            .get("/player/playback/playMedia?key=%2Flibrary%2Fmetadata%2F20472&offset=61000&machineIdentifier=server-2")
            .await;

        assert_eq!(
            harness.asked(),
            Remote::Play(Chosen {
                server: Some("server-2".into()),
                ..Chosen::new("/library/metadata/20472", 61_000)
            })
        );
    }

    #[tokio::test]
    async fn playing_without_an_offset_starts_from_the_beginning() {
        let mut harness = Harness::start().await;
        harness
            .get("/player/playback/playMedia?key=%2Flibrary%2Fmetadata%2F20472")
            .await;

        assert_eq!(
            harness.asked(),
            Remote::Play(Chosen::new("/library/metadata/20472", 0))
        );
    }

    #[tokio::test]
    async fn the_other_play_path_does_the_same_thing() {
        let mut harness = Harness::start().await;
        harness
            .get("/player/application/playMedia?key=%2Flibrary%2Fmetadata%2F1")
            .await;
        assert!(matches!(harness.asked(), Remote::Play(_)));
    }

    #[tokio::test]
    async fn play_media_only_accepts_a_single_library_item() {
        let mut harness = Harness::start().await;
        for query in [
            "offset=1000",
            "key=/library/metadata/",
            "key=/library/metadata/abc",
            "key=/library/metadata/1,2",
            "key=/library/metadata/1%2Fchildren",
            "key=/library/metadata/1%3Fextra=1",
            "key=/status/sessions",
            "key=https://example.invalid/library/metadata/1",
        ] {
            let response = harness
                .body(&format!("/player/playback/playMedia?{query}"))
                .await;
            harness.asked_nothing();
            assert!(response.contains(r#"code="400""#), "{response}");
        }
        assert!(harness.shared.controllers().is_empty());
    }

    #[tokio::test]
    async fn the_volume_is_taken_from_the_parameters() {
        let mut harness = Harness::start().await;
        harness
            .get("/player/playback/setParameters?volume=40")
            .await;
        assert_eq!(harness.asked(), Remote::Player(Command::Volume(40)));
    }

    #[tokio::test]
    async fn parameters_we_do_not_handle_are_acknowledged_and_left_alone() {
        let mut harness = Harness::start().await;
        let response = harness
            .get("/player/playback/setParameters?shuffle=1")
            .await;
        assert_eq!(response.status(), 200);
        harness.asked_nothing();
    }

    #[tokio::test]
    async fn either_stream_can_be_chosen_on_its_own() {
        let mut harness = Harness::start().await;
        harness
            .get("/player/playback/setStreams?audioStreamID=52722")
            .await;
        assert_eq!(
            harness.asked(),
            Remote::Player(Command::SetStreams {
                audio: Some("52722".into()),
                subtitle: None,
            })
        );

        harness
            .get("/player/playback/setStreams?subtitleStreamID=0")
            .await;
        assert_eq!(
            harness.asked(),
            Remote::Player(Command::SetStreams {
                audio: None,
                subtitle: Some(Pick::Off),
            })
        );
    }

    #[tokio::test]
    async fn a_direction_becomes_a_move_through_the_list() {
        let mut harness = Harness::start().await;
        harness.get("/player/navigation/moveDown").await;
        assert_eq!(harness.asked(), Remote::Navigate(Nav::Down));
    }

    #[tokio::test]
    async fn a_direction_we_do_not_have_is_acknowledged_but_dropped() {
        let mut harness = Harness::start().await;
        let response = harness.get("/player/navigation/contextMenu").await;
        assert_eq!(response.status(), 200);
        harness.asked_nothing();
    }

    #[tokio::test]
    async fn polling_answers_straight_away_with_what_is_happening_now() {
        let harness = Harness::start().await;
        harness.shared.started(Snapshot {
            server: None,
            kind: Kind::Video,
            id: "20472".into(),
            key: "/library/metadata/20472".into(),
            time_ms: 61_000,
            duration_ms: 2_700_000,
            queued: None,
            paused: false,
        });

        let body = harness.body("/player/timeline/poll?commandID=4").await;
        assert!(body.contains("commandID=\"4\""), "{body}");
        assert!(body.contains("ratingKey=\"20472\""), "{body}");
        assert!(body.contains("state=\"playing\""), "{body}");
    }

    #[tokio::test]
    async fn a_waiting_poll_is_answered_as_soon_as_playback_changes() {
        let harness = Harness::start().await;
        let url = harness.url("/player/timeline/poll?wait=1&commandID=1");
        let client = harness.client.clone();
        let waiting =
            tokio::spawn(async move { client.get(url).send().await.unwrap().text().await });

        // Long enough for the request to have reached the handler and started waiting.
        tokio::time::sleep(Duration::from_millis(100)).await;
        harness.shared.started(Snapshot {
            server: None,
            kind: Kind::Music,
            id: "31000".into(),
            key: "/library/metadata/31000".into(),
            time_ms: 0,
            duration_ms: 240_000,
            queued: None,
            paused: false,
        });

        let body = tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .expect("the poll was never answered")
            .unwrap()
            .unwrap();
        assert!(body.contains("ratingKey=\"31000\""), "{body}");
    }

    #[tokio::test]
    async fn subscribing_registers_the_controller_and_answers_with_a_timeline() {
        let harness = Harness::start().await;
        let body = harness
            .body("/player/timeline/subscribe?port=3005&protocol=http&commandID=2")
            .await;
        assert!(body.contains("<Timeline"), "{body}");

        let controllers = harness.shared.controllers.lock().unwrap();
        assert_eq!(
            controllers["phone-1"].url.as_deref(),
            Some("http://127.0.0.1:3005")
        );
        assert_eq!(controllers["phone-1"].command_id, 2);
    }

    #[tokio::test]
    async fn a_controller_that_never_subscribes_is_still_named() {
        let mut harness = Harness::start().await;
        assert!(harness.shared.controllers().is_empty());

        harness
            .body("/player/playback/playMedia?key=%2Flibrary%2Fmetadata%2F31000")
            .await;
        harness.asked();

        assert_eq!(harness.shared.controllers(), ["phone-1"]);
    }

    #[tokio::test]
    async fn a_subscriber_is_pushed_to_where_it_called_from_not_where_it_says() {
        let harness = Harness::start().await;
        harness
            .body("/player/timeline/subscribe?port=3005&address=10.9.9.9")
            .await;

        let controllers = harness.shared.controllers.lock().unwrap();
        assert_eq!(
            controllers["phone-1"].url.as_deref(),
            Some("http://127.0.0.1:3005")
        );
    }

    #[tokio::test]
    async fn subscribing_without_saying_who_or_where_registers_nobody() {
        let harness = Harness::start().await;
        harness.body("/player/timeline/subscribe").await;
        harness
            .client
            .get(harness.url("/player/timeline/subscribe?port=3005"))
            .send()
            .await
            .unwrap();

        assert!(harness.shared.controllers.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn unsubscribing_stops_the_pushes() {
        let harness = Harness::start().await;
        harness.body("/player/timeline/subscribe?port=3005").await;
        harness.body("/player/timeline/unsubscribe").await;
        assert!(harness.shared.controllers.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_later_command_number_is_the_one_pushes_are_numbered_with() {
        let harness = Harness::start().await;
        harness
            .body("/player/timeline/subscribe?port=3005&commandID=2")
            .await;
        harness.body("/player/playback/pause?commandID=9").await;

        assert_eq!(
            harness.shared.controllers.lock().unwrap()["phone-1"].command_id,
            9
        );
    }

    #[tokio::test]
    async fn a_preflight_lets_a_plex_page_talk_to_us() {
        let harness = Harness::start().await;
        let response = harness
            .client
            .request(
                reqwest::Method::OPTIONS,
                harness.url("/player/playback/playPause"),
            )
            .header("Origin", "https://app.plex.tv")
            .header("Access-Control-Request-Headers", "x-plex-client-identifier")
            .send()
            .await
            .unwrap();

        assert_eq!(response.status(), 200);
        let headers = response.headers();
        assert_eq!(
            headers["access-control-allow-origin"],
            "https://app.plex.tv"
        );
        assert_eq!(headers["vary"], "Origin");
        assert!(headers["access-control-allow-methods"]
            .to_str()
            .unwrap()
            .contains("POST"));
        assert_eq!(
            headers["access-control-allow-headers"],
            "x-plex-client-identifier"
        );
    }

    #[tokio::test]
    async fn a_command_sent_as_a_post_works_the_same_as_a_get() {
        let mut harness = Harness::start().await;
        harness
            .client
            .post(harness.url("/player/playback/pause"))
            .send()
            .await
            .unwrap();
        assert_eq!(harness.asked(), Remote::Player(Command::Pause));
    }

    #[tokio::test]
    async fn browser_commands_follow_the_current_plex_server() {
        let mut harness = Harness::start().await;
        let url = harness.url("/player/playback/play");
        let client = harness.client.clone();
        let command = |origin: &str| client.get(&url).header("Origin", origin);
        let first = "https://pms.example.com:32400";
        let response = command(first).send().await.unwrap();
        assert_eq!(response.headers()["access-control-allow-origin"], first);
        assert_eq!(harness.asked(), Remote::Player(Command::Play));

        harness
            .shared
            .retarget(Target::new("other", "https://other.example.com/plex"));
        assert_eq!(command(first).send().await.unwrap().status(), 403);
        harness.asked_nothing();
        let response = command("https://other.example.com").send().await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(harness.asked(), Remote::Player(Command::Play));
    }

    #[tokio::test]
    async fn unrelated_pages_are_refused_before_any_command_runs() {
        let mut harness = Harness::start().await;
        let url = harness.url("/player/playback/pause");
        for request in [
            harness.client.get(&url).header("Origin", "null"),
            harness
                .client
                .post(&url)
                .header("Origin", "http://app.plex.tv"),
            harness
                .client
                .get(&url)
                .header("Origin", "https://pms.example.com"),
            harness
                .client
                .get(&url)
                .header("Sec-Fetch-Site", "cross-site"),
            harness
                .client
                .get(&url)
                .header("Referer", "https://other.example/"),
            harness
                .client
                .request(reqwest::Method::OPTIONS, &url)
                .header("Origin", "https://other.example"),
            harness
                .client
                .get(&url)
                .header("Origin", "https://app.plex.tv")
                .header("Origin", "null"),
        ] {
            let response = request.send().await.unwrap();
            assert_eq!(response.status(), 403);
            assert!(!response
                .headers()
                .contains_key("access-control-allow-origin"));
        }
        harness.asked_nothing();
        let native = harness.get("/player/playback/pause").await;
        assert!(!native.headers().contains_key("access-control-allow-origin"));
        assert_eq!(harness.asked(), Remote::Player(Command::Pause));
    }

    #[tokio::test]
    async fn something_we_do_not_do_says_so_instead_of_hanging() {
        use tracing_subscriber::layer::SubscriberExt;

        let records = crate::logging::Records::default();
        let _logging =
            tracing::subscriber::set_default(tracing_subscriber::registry().with(records.clone()));
        let harness = Harness::start().await;
        let response = harness
            .get("/player/playback/setAudioStream?X-Plex-Token=SECRET")
            .await;
        assert_eq!(response.status(), 404);
        assert!(response.text().await.unwrap().contains("code=\"404\""));

        let logged = format!("{:?}", records.all());
        assert!(
            logged.contains("GET /player/playback/setAudioStream"),
            "{logged}"
        );
        assert!(!logged.contains("SECRET"), "{logged}");
    }
}
