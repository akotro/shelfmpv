//! The player control API, as much of it as plexmpv can honestly answer.
//!
//! Everything here is a translation: a query string from a controller becomes a
//! [`Remote`] posted to the app. Nothing is acted on in this module, so a misbehaving
//! controller cannot get between the app and mpv.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Path, Query, State};
use axum::handler::Handler;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, MethodRouter};
use axum::Router;
use tokio::sync::mpsc;

use super::xml::Element;
use super::{Nav, Remote, Shared, POLL_WAIT};
use crate::event::Msg;
use crate::playback::{Command, Pick};

/// How far `stepForward` and `stepBack` move. Plex does not say, and the controllers
/// that send it label it as a jump rather than a nudge.
const STEP_MS: i64 = 30_000;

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
        .with_state(ctx);

    let service = app.into_make_service_with_connect_info::<std::net::SocketAddr>();
    if let Err(e) = axum::serve(listener, service).await {
        tracing::warn!("the cast control server stopped: {e}");
    }
}

/// Plex sends GETs, the browser script sends POSTs, and both are preceded by a
/// preflight when they come from a page, so every endpoint answers all three.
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
    cors(out);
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

/// The browser script talks to us from a Plex page, so without these the request never
/// reaches JavaScript even though it succeeded.
fn cors(headers: &mut HeaderMap) {
    headers.insert("access-control-allow-origin", HeaderValue::from_static("*"));
    headers.insert(
        "access-control-expose-headers",
        HeaderValue::from_static("X-Plex-Client-Identifier"),
    );
}

fn xml(body: String) -> Response {
    let mut response = body.into_response();
    let headers = response.headers_mut();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("text/xml;charset=utf-8"),
    );
    cors(headers);
    response
}

/// The envelope Plex expects back from a command. A controller reads the code, not the
/// HTTP status, so a refusal is still a 200.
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

/// What a controller calls itself. Plex senders give a device name, a product name, or
/// in the worst case only the identifier the protocol already needs.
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

/// Note the command number this controller is up to, so pushed timelines carry a
/// number it recognises rather than one from before it restarted.
fn note(ctx: &Ctx, headers: &HeaderMap, params: &Params) {
    let Some(id) = client(headers) else {
        return;
    };
    let name = device(&headers.clone(), &id);
    ctx.shared.saw(id, name, None, number(params, "commandID"));
}

async fn ask(ctx: &Ctx, remote: Remote) -> Response {
    // A full queue means the app is too busy to be driven; dropping the command is
    // better than holding the controller's connection open behind it.
    if ctx.tx.try_send(Msg::Cast(remote)).is_err() {
        tracing::debug!("dropped a cast command: the app is not keeping up");
    }
    ack()
}

async fn resources(State(ctx): State<Ctx>) -> Response {
    xml(ctx.shared.resources())
}

/// Answer with the timeline, holding the request open until something changes when
/// asked to. That is how a controller keeps a scrubber moving without polling in a
/// tight loop.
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
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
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
    // Pushes go back to where the request came from, never to an address the request
    // names, so a controller cannot aim our traffic at a third party.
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
    note(&ctx, &headers, &params);
    let Some(key) = params.get("key").cloned() else {
        return ack();
    };
    ask(
        &ctx,
        Remote::Play {
            key,
            offset_ms: number(&params, "offset").unwrap_or(0).max(0),
        },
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
    tracing::debug!("a controller asked for something we do not do: {method} {uri}");
    let mut response = (
        StatusCode::NOT_FOUND,
        xml(Element::new("Response")
            .attr("code", 404)
            .attr("status", "Not implemented")
            .document()),
    )
        .into_response();
    cors(response.headers_mut());
    response
}

#[cfg(test)]
mod tests {
    use crate::cast::plex::{Player, Snapshot, Target};
    use super::*;
    use crate::playback::Kind;
    use std::net::SocketAddr;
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

        /// The command the app was asked to carry out, or a failure if none arrived.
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
    async fn playing_something_carries_its_key_and_where_to_start() {
        let mut harness = Harness::start().await;
        harness
            .get("/player/playback/playMedia?key=%2Flibrary%2Fmetadata%2F20472&offset=61000")
            .await;

        assert_eq!(
            harness.asked(),
            Remote::Play {
                key: "/library/metadata/20472".into(),
                offset_ms: 61_000,
            }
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
            Remote::Play {
                key: "/library/metadata/20472".into(),
                offset_ms: 0,
            }
        );
    }

    /// Some controllers use the application path for the same thing.
    #[tokio::test]
    async fn the_other_play_path_does_the_same_thing() {
        let mut harness = Harness::start().await;
        harness
            .get("/player/application/playMedia?key=%2Flibrary%2Fmetadata%2F1")
            .await;
        assert!(matches!(harness.asked(), Remote::Play { .. }));
    }

    #[tokio::test]
    async fn being_asked_to_play_nothing_is_ignored() {
        let mut harness = Harness::start().await;
        harness.get("/player/playback/playMedia?offset=1000").await;
        harness.asked_nothing();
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

    /// This is what keeps a phone's scrubber moving: the request is held open until
    /// there is actually something new to say.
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

    /// Subscribing is optional. Plex's own web client drives this player without ever
    /// asking to be pushed to, and was invisible while only subscribers were counted.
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

    /// A controller could otherwise name someone else's address and have us push
    /// traffic at them.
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
            .header("Access-Control-Request-Headers", "x-plex-client-identifier")
            .send()
            .await
            .unwrap();

        assert_eq!(response.status(), 200);
        let headers = response.headers();
        assert_eq!(headers["access-control-allow-origin"], "*");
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
    async fn every_answer_can_be_read_by_a_browser() {
        let harness = Harness::start().await;
        for path in [
            "/resources",
            "/player/timeline/poll",
            "/player/playback/play",
        ] {
            let response = harness.get(path).await;
            assert_eq!(
                response.headers()["access-control-allow-origin"],
                "*",
                "{path}"
            );
        }
    }

    #[tokio::test]
    async fn something_we_do_not_do_says_so_instead_of_hanging() {
        let harness = Harness::start().await;
        let response = harness.get("/player/playback/setAudioStream").await;
        assert_eq!(response.status(), 404);
        assert!(response.text().await.unwrap().contains("code=\"404\""));
    }
}
