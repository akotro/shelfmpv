mod gdm;
mod http;
mod xml;

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;

use super::{Nav, Remote};
use crate::event::Msg;
use crate::playback::Kind;
use crate::plex::timeline::Slot;
use crate::plex::Http;

pub const DEFAULT_PORT: u16 = 32500;

fn nearby(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_unique_local() || ip.is_loopback() || ip.is_unicast_link_local(),
    }
}

// Held under 30s: clients expect an answer well inside their own read timeout.
const POLL_WAIT: Duration = Duration::from_secs(25);

const PUSH_TIMEOUT: Duration = Duration::from_secs(5);

const UNREACHABLE: Duration = Duration::from_secs(60);

const BUSY_WAIT: Duration = Duration::from_secs(1);

const RECENT: Duration = Duration::from_secs(60);
const GOODBYE_TIMEOUT: Duration = Duration::from_secs(1);

// The GDM and HTTP identities must agree, or a controller treats them as two players.
#[derive(Debug, Clone)]
pub struct Player {
    pub id: String,
    pub name: String,
    pub port: u16,
}

impl Player {
    pub fn new(id: impl Into<String>, name: impl Into<String>, port: u16) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            port,
        }
    }

    pub const PRODUCT: &'static str = "shelfmpv";
    pub const VERSION: &'static str = env!("CARGO_PKG_VERSION");
    // `playqueues` is left out: we do not keep a server queue in step, and claiming it
    // makes controllers offer controls that do nothing.
    pub const CAPABILITIES: &'static str = "timeline,playback,navigation";
}

#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub machine_identifier: String,
    web_origin: Option<String>,
    pub protocol: String,
    pub address: String,
    pub port: u16,
}

impl Target {
    pub fn new(machine_identifier: impl Into<String>, base: &str) -> Self {
        let parsed = url::Url::parse(base).ok();
        let protocol = parsed
            .as_ref()
            .map(|u| u.scheme().to_string())
            .unwrap_or_else(|| "https".into());
        let port = parsed
            .as_ref()
            .and_then(|u| u.port_or_known_default())
            .unwrap_or(32400);
        let address = parsed
            .as_ref()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_default();
        Self {
            machine_identifier: machine_identifier.into(),
            web_origin: parsed
                .filter(|url| matches!(url.scheme(), "http" | "https"))
                .map(|url| url.origin().ascii_serialization()),
            protocol,
            address,
            port,
        }
    }
}

impl Nav {
    pub fn named(action: &str) -> Option<Self> {
        Some(match action {
            "moveUp" => Self::Up,
            "moveDown" => Self::Down,
            "moveLeft" => Self::Left,
            "moveRight" => Self::Right,
            "select" => Self::Select,
            "back" => Self::Back,
            "home" => Self::Home,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    /// Where the item is, if not on the target.
    pub server: Option<Target>,
    pub kind: Kind,
    pub id: String,
    pub key: String,
    pub time_ms: i64,
    pub duration_ms: i64,
    pub paused: bool,
    pub queued: Option<Slot>,
}

#[derive(Debug, Clone)]
struct Controller {
    name: String,
    url: Option<String>,
    command_id: i64,
    seen: Instant,
}

#[derive(Debug, Default)]
struct Now {
    snapshot: Option<Snapshot>,
    volume: i64,
}

pub struct Shared {
    target: Mutex<Target>,
    player: Player,
    now: Mutex<Now>,
    controllers: Mutex<HashMap<String, Controller>>,
    revision: watch::Sender<u64>,
}

impl Shared {
    pub(crate) fn new(player: Player, target: Target) -> Arc<Self> {
        Arc::new(Self {
            target: Mutex::new(target),
            player,
            now: Mutex::new(Now {
                snapshot: None,
                volume: 100,
            }),
            controllers: Mutex::new(HashMap::new()),
            revision: watch::channel(0).0,
        })
    }

    pub fn queued(&self, queued: Option<Slot>) {
        if let Some(snapshot) = self.now.lock().unwrap().snapshot.as_mut() {
            snapshot.queued = queued;
        }
    }

    pub fn started(&self, snapshot: Snapshot) {
        self.now.lock().unwrap().snapshot = Some(snapshot);
        self.changed();
    }

    // Reports race with the end of playback; late ones are dropped rather than
    // resurrecting a stopped timeline.
    pub fn progress(&self, time_ms: i64, duration_ms: i64, paused: bool) {
        {
            let mut now = self.now.lock().unwrap();
            let Some(snapshot) = now.snapshot.as_mut() else {
                return;
            };
            snapshot.time_ms = time_ms;
            snapshot.paused = paused;
            if duration_ms > 0 {
                snapshot.duration_ms = duration_ms;
            }
        }
        self.changed();
    }

    pub fn stopped(&self) {
        self.now.lock().unwrap().snapshot = None;
        self.changed();
    }

    pub fn volume(&self, percent: i64) {
        self.now.lock().unwrap().volume = percent.clamp(0, 100);
        self.changed();
    }

    fn changed(&self) {
        self.revision.send_modify(|revision| *revision += 1);
    }

    fn snapshot(&self) -> (Option<Snapshot>, i64) {
        let now = self.now.lock().unwrap();
        (now.snapshot.clone(), now.volume)
    }

    // A restarted client keeps its identifier but not its port, so re-subscribing replaces.
    fn subscribe(&self, id: String, name: String, url: String, command_id: i64) {
        self.saw(id, name, Some(url), Some(command_id));
    }

    fn saw(&self, id: String, name: String, url: Option<String>, command_id: Option<i64>) {
        let mut controllers = self.controllers.lock().unwrap();
        if let Some(known) = controllers.get_mut(&id) {
            if known.seen.elapsed() >= RECENT && known.url.is_none() {
                tracing::info!("{name} is controlling this player again");
            }
            known.name = name;
            known.seen = Instant::now();
            known.url = url.or(known.url.take());
            known.command_id = command_id.unwrap_or(known.command_id);
            return;
        }
        tracing::info!("{name} is now controlling this player");
        controllers.insert(
            id,
            Controller {
                name,
                url,
                command_id: command_id.unwrap_or(0),
                seen: Instant::now(),
            },
        );
    }

    fn unsubscribe(&self, id: &str) {
        if let Some(gone) = self.controllers.lock().unwrap().remove(id) {
            tracing::info!("{} has stopped controlling this player", gone.name);
        }
    }

    fn pushed_to(&self, id: &str) -> Option<(String, i64)> {
        let controllers = self.controllers.lock().unwrap();
        let controller = controllers.get(id)?;
        Some((controller.url.clone()?, controller.command_id))
    }

    /// One that has since subscribed from elsewhere is kept, and so is one that only polls.
    fn lose(&self, id: &str, url: &str) {
        let mut controllers = self.controllers.lock().unwrap();
        if let Some(controller) = controllers.get_mut(id) {
            if controller.url.as_deref() == Some(url) {
                tracing::info!("{} can no longer be reached", controller.name);
                controller.url = None;
            }
        }
    }

    pub fn controllers(&self) -> Vec<String> {
        let mut names: Vec<_> = self
            .controllers
            .lock()
            .unwrap()
            .values()
            .filter(|controller| controller.url.is_some() || controller.seen.elapsed() < RECENT)
            .map(|controller| controller.name.clone())
            .collect();
        names.sort();
        names.dedup();
        names
    }

    pub fn timeline(&self, command_id: Option<i64>) -> String {
        let (snapshot, volume) = self.snapshot();
        let elsewhere = snapshot.as_ref().and_then(|now| now.server.as_ref());
        xml::timeline(
            elsewhere.unwrap_or(&self.target.lock().unwrap()),
            snapshot.as_ref(),
            volume,
            command_id,
        )
    }

    pub(crate) fn server_host(&self) -> String {
        self.target.lock().unwrap().address.clone()
    }

    pub(crate) fn retarget(&self, target: Target) {
        *self.target.lock().unwrap() = target;
        self.changed();
    }

    fn resources(&self) -> String {
        xml::resources(&self.player)
    }
}

pub struct Cast {
    pub shared: Arc<Shared>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    // Held separately: saying goodbye has to be waited for, and aborting it would be
    // the one thing that skips the goodbye.
    goodbye: Option<(oneshot::Sender<()>, tokio::task::JoinHandle<()>)>,
}

impl Cast {
    pub async fn shutdown(mut self) {
        let Some((signal, task)) = self.goodbye.take() else {
            return;
        };
        let _ = signal.send(());
        let _ = tokio::time::timeout(GOODBYE_TIMEOUT, task).await;
    }
}

impl Drop for Cast {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        if let Some((_, task)) = &self.goodbye {
            task.abort();
        }
    }
}

#[derive(Debug, Clone)]
pub struct Setup {
    pub player: Player,
    pub bind: IpAddr,
    pub interface: Ipv4Addr,
}

#[derive(Debug, Clone)]
pub struct Launch {
    pub setup: Setup,
    pub target: Option<Target>,
}

pub async fn start(
    setup: Setup,
    target: Target,
    http: Http,
    tx: mpsc::Sender<Msg>,
) -> Result<(Cast, SocketAddr)> {
    let Setup {
        player,
        bind,
        interface,
    } = setup;
    let listener = tokio::net::TcpListener::bind((bind, player.port))
        .await
        .with_context(|| {
            format!(
                "could not listen on {bind} port {} for casting",
                player.port
            )
        })?;
    let address = listener.local_addr()?;

    let player = Player {
        port: address.port(),
        ..player
    };
    let shared = Shared::new(player.clone(), target);

    let tasks = vec![
        tokio::spawn(http::serve(listener, shared.clone(), tx)),
        tokio::spawn(push(shared.clone(), http)),
    ];
    let goodbye = if bind.to_canonical().is_loopback() {
        None
    } else {
        match gdm::bind(interface).await {
            Ok(socket) => {
                let (signal, shutdown) = oneshot::channel();
                Some((
                    signal,
                    tokio::spawn(gdm::announce(socket, player, shared.clone(), shutdown)),
                ))
            }
            Err(e) => {
                tracing::warn!("not discoverable on the network: {e:#}");
                None
            }
        }
    };

    Ok((
        Cast {
            shared,
            tasks,
            goodbye,
        },
        address,
    ))
}

#[tracing::instrument(level = "debug", skip_all)]
pub async fn try_start(
    setup: Setup,
    target: Target,
    http: Http,
    tx: mpsc::Sender<Msg>,
) -> Option<Cast> {
    match start(setup, target, http, tx).await {
        Ok((cast, address)) => {
            tracing::info!("listening for cast commands on {address}");
            Some(cast)
        }
        Err(e) => {
            tracing::warn!("casting is unavailable: {e:#}");
            None
        }
    }
}

struct Pushed {
    id: String,
    url: String,
    arrived: bool,
}

struct Failing {
    url: String,
    since: Instant,
    times: u32,
}

/// One push at a time to each controller. What changes meanwhile is said once it is through,
/// so a slow one hears less often but always ends on how things stand.
async fn push(shared: Arc<Shared>, http: Http) {
    let mut revision = shared.revision.subscribe();
    let mut pushes: JoinSet<Pushed> = JoinSet::new();
    let mut behind: HashMap<String, bool> = HashMap::new();
    let mut failing: HashMap<String, Failing> = HashMap::new();
    loop {
        let due: Vec<_> = tokio::select! {
            changed = revision.changed() => {
                if changed.is_err() {
                    return;
                }
                shared.controllers.lock().unwrap().keys().cloned().collect()
            }
            Some(Ok(pushed)) = pushes.join_next() => {
                let again = behind.remove(&pushed.id) == Some(true);
                let id = pushed.id.clone();
                if lost(&mut failing, pushed, Instant::now()) {
                    shared.lose(&id, &failing.remove(&id).expect("it was failing").url);
                }
                again.then_some(id).into_iter().collect()
            }
        };
        for id in due {
            if let Some(behind) = behind.get_mut(&id) {
                *behind = true;
                continue;
            }
            let Some((url, command_id)) = shared.pushed_to(&id) else {
                continue;
            };
            behind.insert(id.clone(), false);
            let timeline = format!("{url}/:/timeline");
            let request = http
                .request(reqwest::Method::POST, &timeline)
                .header("Content-Type", "application/x-www-form-urlencoded")
                .timeout(PUSH_TIMEOUT)
                .body(shared.timeline(Some(command_id)));
            pushes.spawn(async move {
                let sent = request.send().await;
                if let Err(e) = &sent {
                    tracing::debug!("could not push a timeline to {timeline}: {e}");
                }
                let arrived = sent.is_ok();
                Pushed { id, url, arrived }
            });
        }
    }
}

/// Whether a controller has been out of reach long enough to be taken for gone.
fn lost(failing: &mut HashMap<String, Failing>, pushed: Pushed, now: Instant) -> bool {
    let Pushed { id, url, arrived } = pushed;
    if arrived {
        failing.remove(&id);
        return false;
    }
    let failing = failing
        .entry(id)
        .and_modify(|failing| failing.times += 1)
        .or_insert_with(|| Failing {
            url: url.clone(),
            since: now,
            times: 1,
        });
    if failing.url != url {
        *failing = Failing {
            url,
            since: now,
            times: 1,
        };
    }
    failing.times >= 3 && now.duration_since(failing.since) >= UNREACHABLE
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared() -> Arc<Shared> {
        Shared::new(
            Player::new("player-1", "workshop", 3005),
            Target::new("server-1", "https://pms.example.com:32400"),
        )
    }

    #[tokio::test]
    async fn a_slow_controller_gets_one_push_at_a_time_and_ends_on_the_last_word() {
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let phone = MockServer::start().await;
        Mock::given(wiremock::matchers::path("/:/timeline"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(200)))
            .mount(&phone)
            .await;
        let shared = shared();
        shared.subscribe("phone".into(), "Phone".into(), phone.uri(), 1);
        let pushing = tokio::spawn(push(shared.clone(), Http::new("test").unwrap()));

        shared.started(snapshot(Kind::Video));
        for second in 0..50 {
            shared.progress(second * 1_000, 0, false);
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        shared.stopped();
        tokio::time::sleep(Duration::from_millis(700)).await;
        pushing.abort();

        let heard = phone.received_requests().await.unwrap();
        assert!((2..=3).contains(&heard.len()), "{} pushes", heard.len());
        let last = String::from_utf8(heard.last().unwrap().body.clone()).unwrap();
        assert!(!last.contains("state=\"playing\""), "{last}");
    }

    #[test]
    fn a_controller_is_lost_only_after_a_while_out_of_reach() {
        let start = Instant::now();
        let mut failing = HashMap::new();
        let mut push = |url: &str, arrived, secs| {
            let pushed = Pushed {
                id: "phone".into(),
                url: url.into(),
                arrived,
            };
            lost(&mut failing, pushed, start + Duration::from_secs(secs))
        };
        assert!(!push("a", false, 0));
        assert!(!push("a", false, 1));
        assert!(!push("a", false, 2), "a moment out of reach");
        assert!(!push("a", true, 50), "it came back");
        assert!(!push("a", false, 100));
        assert!(!push("a", false, 170), "not on the second try");
        assert!(!push("b", false, 180), "it moved");
        assert!(!push("b", false, 200));
        assert!(push("b", false, 240));
    }

    #[test]
    fn losing_a_controller_leaves_one_that_moved() {
        let shared = shared();
        shared.subscribe("phone".into(), "Phone".into(), "http://new".into(), 1);
        shared.lose("phone", "http://old");
        assert!(shared.pushed_to("phone").is_some());
        shared.lose("phone", "http://new");
        assert!(shared.pushed_to("phone").is_none());
    }

    fn snapshot(kind: Kind) -> Snapshot {
        Snapshot {
            server: None,
            kind,
            id: "20472".into(),
            key: "/library/metadata/20472".into(),
            time_ms: 61_000,
            duration_ms: 2_700_000,
            paused: false,
            queued: None,
        }
    }

    fn line(document: &str, kind: &str) -> String {
        document
            .split("<Timeline ")
            .find(|part| part.starts_with(&format!("type=\"{kind}\"")))
            .unwrap_or_else(|| panic!("no {kind} timeline in {document}"))
            .to_string()
    }

    #[tokio::test]
    async fn a_loopback_player_does_not_announce_itself_to_the_network() {
        let setup = Setup {
            player: Player::new("player-1", "workshop", 0),
            bind: Ipv4Addr::LOCALHOST.into(),
            interface: Ipv4Addr::UNSPECIFIED,
        };
        let (tx, _rx) = mpsc::channel(1);
        let (cast, _) = start(
            setup,
            Target::new("server-1", "http://localhost:32400"),
            Http::new("client").unwrap(),
            tx,
        )
        .await
        .unwrap();
        assert!(cast.goodbye.is_none());
        cast.shutdown().await;
    }

    #[test]
    fn a_target_is_split_into_the_parts_a_controller_wants() {
        let target = Target::new("abc", "https://192-168-68-80.hash.plex.direct:32400");
        assert_eq!(target.protocol, "https");
        assert_eq!(target.address, "192-168-68-80.hash.plex.direct");
        assert_eq!(target.port, 32400);
        assert_eq!(target.machine_identifier, "abc");
    }

    #[test]
    fn a_target_without_an_explicit_port_takes_the_one_implied_by_the_scheme() {
        assert_eq!(Target::new("abc", "https://plex.example.com").port, 443);
        assert_eq!(Target::new("abc", "http://plex.example.com").port, 80);
    }

    #[test]
    fn retargeting_sends_controllers_to_the_server_we_switched_to() {
        let shared = shared();
        shared.started(snapshot(Kind::Video));
        shared.retarget(Target::new("server-2", "http://spare:32400"));

        let video = line(&shared.timeline(None), "video");
        assert!(video.contains("machineIdentifier=\"server-2\""), "{video}");
        assert!(video.contains("address=\"spare\""), "{video}");
        assert!(video.contains("port=\"32400\""), "{video}");
    }

    #[test]
    fn pausing_shows_up_as_paused_rather_than_stopped() {
        let shared = shared();
        shared.started(snapshot(Kind::Video));
        shared.progress(90_000, 2_700_000, true);

        let video = line(&shared.timeline(None), "video");
        assert!(video.contains("state=\"paused\""), "{video}");
        assert!(video.contains("time=\"90000\""), "{video}");
    }

    #[test]
    fn a_report_arriving_after_the_end_does_not_revive_the_timeline() {
        let shared = shared();
        shared.started(snapshot(Kind::Video));
        shared.stopped();
        shared.progress(120_000, 2_700_000, false);

        assert!(line(&shared.timeline(None), "video").contains("state=\"stopped\""));
    }

    #[test]
    fn a_length_of_zero_does_not_overwrite_a_length_we_already_knew() {
        let shared = shared();
        shared.started(snapshot(Kind::Video));
        shared.progress(90_000, 0, false);

        assert!(line(&shared.timeline(None), "video").contains("duration=\"2700000\""));
    }

    #[test]
    fn the_volume_reported_is_the_one_last_asked_for() {
        let shared = shared();
        shared.started(snapshot(Kind::Video));
        assert!(line(&shared.timeline(None), "video").contains("volume=\"100\""));

        shared.volume(40);
        assert!(line(&shared.timeline(None), "video").contains("volume=\"40\""));
    }

    #[test]
    fn a_volume_outside_the_range_is_brought_back_into_it() {
        let shared = shared();
        shared.started(snapshot(Kind::Video));
        shared.volume(500);
        assert!(line(&shared.timeline(None), "video").contains("volume=\"100\""));

        shared.volume(-20);
        assert!(line(&shared.timeline(None), "video").contains("volume=\"0\""));
    }

    #[test]
    fn every_change_moves_the_revision_on_so_waiters_are_woken() {
        let shared = shared();
        let before = *shared.revision.borrow();
        shared.started(snapshot(Kind::Video));
        shared.progress(1_000, 2_700_000, false);
        shared.stopped();
        assert!(*shared.revision.borrow() > before);
    }

    #[test]
    fn re_subscribing_replaces_the_address_rather_than_adding_a_second_one() {
        let shared = shared();
        shared.subscribe(
            "phone".into(),
            "Pixel".into(),
            "http://10.0.0.1:32400".into(),
            1,
        );
        shared.subscribe(
            "phone".into(),
            "Pixel".into(),
            "http://10.0.0.2:3005".into(),
            2,
        );

        let controllers = shared.controllers.lock().unwrap();
        assert_eq!(controllers.len(), 1);
        assert_eq!(
            controllers["phone"].url.as_deref(),
            Some("http://10.0.0.2:3005")
        );
        assert_eq!(controllers["phone"].command_id, 2);
    }

    #[test]
    fn a_controller_that_has_gone_quiet_stops_being_shown() {
        let shared = shared();
        shared.saw("web".into(), "Plex Web".into(), None, None);
        shared.subscribe(
            "phone".into(),
            "Pixel 7".into(),
            "http://10.0.0.2:3005".into(),
            1,
        );
        assert_eq!(shared.controllers(), ["Pixel 7", "Plex Web"]);

        let mut controllers = shared.controllers.lock().unwrap();
        for controller in controllers.values_mut() {
            controller.seen -= RECENT * 2;
        }
        drop(controllers);

        assert_eq!(shared.controllers(), ["Pixel 7"]);
    }

    #[test]
    fn controllers_are_listed_by_name_for_showing_on_screen() {
        let shared = shared();
        assert!(shared.controllers().is_empty());

        shared.subscribe("b".into(), "Pixel".into(), "http://10.0.0.1:1".into(), 1);
        shared.subscribe("a".into(), "Plex Web".into(), "http://10.0.0.2:1".into(), 1);
        assert_eq!(shared.controllers(), ["Pixel", "Plex Web"]);

        shared.unsubscribe("b");
        assert_eq!(shared.controllers(), ["Plex Web"]);
    }

    #[test]
    fn a_controller_that_has_gone_away_stops_being_pushed_to() {
        let shared = shared();
        shared.subscribe(
            "phone".into(),
            "Pixel".into(),
            "http://10.0.0.1:32400".into(),
            1,
        );
        shared.unsubscribe("phone");
        assert!(shared.controllers.lock().unwrap().is_empty());
    }

    #[test]
    fn the_direction_names_plex_sends_are_understood() {
        assert_eq!(Nav::named("moveDown"), Some(Nav::Down));
        assert_eq!(Nav::named("select"), Some(Nav::Select));
        assert_eq!(Nav::named("back"), Some(Nav::Back));
        assert_eq!(Nav::named("home"), Some(Nav::Home));
        assert_eq!(Nav::named("contextMenu"), None);
    }
}
