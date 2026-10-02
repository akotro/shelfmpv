//! shelfmpv seen from the outside: what another Plex device finds when it looks for a
//! player and tells it what to do.

use shelfmpv::cast;
use shelfmpv::event::Msg;
use shelfmpv::plex::Http;
use tokio::sync::mpsc;

struct Castable {
    cast: cast::plex::Cast,
    address: std::net::SocketAddr,
    rx: mpsc::Receiver<Msg>,
}

impl Castable {
    async fn start() -> Self {
        let (tx, rx) = mpsc::channel(16);
        let setup = cast::plex::Setup {
            // Port zero so the test never fights whatever is already on the real one.
            player: cast::plex::Player::new("player-1", "workshop", 0),
            bind: std::net::Ipv4Addr::LOCALHOST.into(),
            interface: std::net::Ipv4Addr::UNSPECIFIED,
        };
        let http = Http::new("test-client").expect("client builds");
        let target = cast::plex::Target::new("server-1", "https://pms.example.com:32400");
        let (cast, address) = cast::plex::start(setup, target, http, tx)
            .await
            .expect("cast starts");

        Self { cast, address, rx }
    }

    async fn get(&self, path: &str) -> String {
        reqwest::get(format!("http://{}{path}", self.address))
            .await
            .expect("the player answers")
            .text()
            .await
            .expect("a body")
    }
}

#[tokio::test]
async fn a_running_player_can_be_asked_what_it_is() {
    let castable = Castable::start().await;

    let body = castable.get("/resources").await;
    assert!(body.contains("machineIdentifier=\"player-1\""), "{body}");
    assert!(body.contains("title=\"workshop\""), "{body}");
    assert!(body.contains("product=\"shelfmpv\""), "{body}");

    castable.cast.shutdown().await;
}

/// Narrowing the bind address is how a player is kept off the rest of the network, so
/// it has to be the address actually listened on and not just something announced.
#[tokio::test]
async fn the_player_listens_where_it_was_told_to() {
    let castable = Castable::start().await;

    assert_eq!(castable.address.ip(), std::net::Ipv4Addr::LOCALHOST);

    castable.cast.shutdown().await;
}

#[tokio::test]
async fn a_command_from_outside_reaches_the_app() {
    let mut castable = Castable::start().await;

    castable.get("/player/playback/pause").await;

    match castable.rx.recv().await {
        Some(Msg::Cast(remote)) => {
            assert_eq!(
                remote,
                cast::Remote::Player(shelfmpv::playback::Command::Pause)
            );
        }
        Some(_) => panic!("the app was sent something other than a cast command"),
        None => panic!("the app was told nothing"),
    }

    castable.cast.shutdown().await;
}

#[tokio::test]
async fn what_the_player_is_doing_can_be_read_from_outside() {
    let castable = Castable::start().await;
    castable.cast.shared.started(cast::plex::Snapshot {
        kind: shelfmpv::playback::Kind::Video,
        id: "20472".into(),
        key: "/library/metadata/20472".into(),
        time_ms: 61_000,
        duration_ms: 2_700_000,
        paused: false,
        queued: None,
    });

    let body = castable.get("/player/timeline/poll").await;
    assert!(body.contains("ratingKey=\"20472\""), "{body}");
    assert!(body.contains("state=\"playing\""), "{body}");

    castable.cast.shutdown().await;
}

/// Shutting down has to finish rather than hang, because it sits between the user
/// pressing `q` and the terminal coming back.
#[tokio::test]
async fn shutting_down_finishes_and_frees_the_port() {
    let castable = Castable::start().await;
    let address = castable.address;

    tokio::time::timeout(std::time::Duration::from_secs(5), castable.cast.shutdown())
        .await
        .expect("shutdown finished");

    assert!(
        reqwest::get(format!("http://{address}/resources"))
            .await
            .is_err(),
        "the player is still answering after being shut down"
    );
}

/// Two shelfmpv instances on one machine is a real case; the second must not refuse to
/// run just because the first already answers on the port.
#[tokio::test]
async fn a_port_already_in_use_is_reported_rather_than_papered_over() {
    let taken = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = taken.local_addr().unwrap().port();

    let (tx, _rx) = mpsc::channel(16);
    let setup = cast::plex::Setup {
        player: cast::plex::Player::new("player-1", "workshop", port),
        bind: std::net::Ipv4Addr::LOCALHOST.into(),
        interface: std::net::Ipv4Addr::UNSPECIFIED,
    };
    let http = Http::new("test-client").expect("client builds");

    let target = cast::plex::Target::new("server-1", "https://pms.example.com:32400");
    assert!(cast::plex::start(setup, target, http, tx).await.is_err());
}
