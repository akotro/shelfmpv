//! Being cast to from Plex.
//!
//! Two halves, and the UDP one is what makes the web UI work as well. A browser cannot
//! speak UDP, so it never finds a player by itself: it asks the Plex server, and the
//! server knows about players because they announce themselves over GDM. Announcing
//! once therefore covers phones, other Plex apps and the web UI alike, with no
//! per-client arrangement.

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

use super::{Nav, Remote};
use crate::event::Msg;
use crate::playback::Kind;
use crate::plex::timeline::Slot;
use crate::plex::Http;

/// The port real Plex players listen on. Controllers will try it without being told.
pub const DEFAULT_PORT: u16 = 32500;

/// How long a `poll?wait=1` is held open before answering anyway. Plex clients expect
/// to be answered well inside their own read timeout, so this stays under 30s.
const POLL_WAIT: Duration = Duration::from_secs(25);

/// How long to give a controller that has stopped listening. It is one of several, and
/// none of them may hold up the others.
const PUSH_TIMEOUT: Duration = Duration::from_secs(5);

/// How long after its last command a controller that never subscribed still counts as
/// driving this player. Plex's own web client long-polls the timeline while its remote
/// is open, so this only lapses once someone has really gone away.
const RECENT: Duration = Duration::from_secs(60);
/// How long the goodbye is given before the exit carries on without it.
const GOODBYE_TIMEOUT: Duration = Duration::from_secs(1);

/// How shelfmpv describes itself, in GDM and over HTTP alike. The two have to agree:
/// a controller that finds one identity by UDP and another by HTTP treats them as two
/// different players.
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
    /// What we will actually do when asked. `playqueues` is left out: a queue handed to
    /// us is played as the item it names, not as a queue we keep in step with the
    /// server, and claiming otherwise makes controllers offer controls that do nothing.
    pub const CAPABILITIES: &'static str = "timeline,playback,navigation";
}

/// Where the media being played comes from. A controller needs this to know which
/// server the item on our timeline belongs to.
#[derive(Debug, Clone)]
pub struct Target {
    pub machine_identifier: String,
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
            protocol,
            address,
            port,
        }
    }
}

/// The direction names a Plex controller sends.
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

/// The current item, as far as a controller is concerned.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub kind: Kind,
    pub id: String,
    pub key: String,
    pub time_ms: i64,
    pub duration_ms: i64,
    pub paused: bool,
    /// Where this sits in the server's play queue, once there is one to sit in.
    pub queued: Option<Slot>,
}

#[derive(Debug, Clone)]
struct Controller {
    /// What the controller calls itself, for showing on screen. Controllers are known
    /// to the protocol by an opaque identifier, which is no use to a person.
    name: String,
    /// Where to push the timeline, for those that asked to be pushed to. Subscribing is
    /// optional, and plenty of controllers only ever poll, so this is often nothing.
    url: Option<String>,
    command_id: i64,
    seen: Instant,
}

#[derive(Debug, Default)]
struct Now {
    snapshot: Option<Snapshot>,
    /// mpv is never asked what its volume is, so this is only ever what we last set it
    /// to. That is still the truth, and a controller with no volume at all is worse.
    volume: i64,
}

/// The bit of cast state the rest of the program touches: what is playing, and who
/// wants to be told about it.
pub struct Shared {
    target: Mutex<Target>,
    player: Player,
    now: Mutex<Now>,
    controllers: Mutex<HashMap<String, Controller>>,
    /// Bumped on every change. Pollers and the pusher both wait on it rather than
    /// sampling, so a pause shows up on a phone at once instead of on the next tick.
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

    /// Attach the play queue to whatever is already playing. Building a queue is a
    /// round trip, so it turns up after the item it belongs to.
    pub fn queued(&self, queued: Option<Slot>) {
        if let Some(snapshot) = self.now.lock().unwrap().snapshot.as_mut() {
            snapshot.queued = queued;
        }
    }

    pub fn started(&self, snapshot: Snapshot) {
        self.now.lock().unwrap().snapshot = Some(snapshot);
        self.changed();
    }

    /// A position report. Anything arriving after playback ended is ignored rather
    /// than resurrecting a stopped timeline, since the two race on the way in.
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

    /// Remember a controller and where to push timelines to. Re-subscribing replaces
    /// the old entry: a client that restarted keeps its identifier but not its port.
    fn subscribe(&self, id: String, name: String, url: String, command_id: i64) {
        self.saw(id, name, Some(url), Some(command_id));
    }

    /// Remember whoever just gave us an order. Subscribing is optional in this
    /// protocol - a controller that only ever posts commands, as Plex's own web client
    /// does, is still driving this player and is still worth naming on screen.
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

    /// Controllers currently listening to us, by the name each gave for itself.
    pub fn controllers(&self) -> Vec<String> {
        let mut names: Vec<_> = self
            .controllers
            .lock()
            .unwrap()
            .values()
            // A subscriber stays until it says otherwise; anyone else is only driving
            // for as long as they keep asking for things.
            .filter(|controller| controller.url.is_some() || controller.seen.elapsed() < RECENT)
            .map(|controller| controller.name.clone())
            .collect();
        names.sort();
        names.dedup();
        names
    }

    /// The timeline document controllers poll for. Rendering it is `xml`'s job; this
    /// is only about handing over the state to render.
    pub fn timeline(&self, command_id: Option<i64>) -> String {
        let (snapshot, volume) = self.snapshot();
        xml::timeline(
            &self.target.lock().unwrap(),
            snapshot.as_ref(),
            volume,
            command_id,
        )
    }

    /// The host of the server we are pointed at, so we can announce ourselves straight
    /// to it rather than trusting multicast to carry us there.
    fn server_host(&self) -> String {
        self.target.lock().unwrap().address.clone()
    }

    /// Point remote controllers at a different server. Whatever they are told to play
    /// next has to be looked up somewhere that actually holds it.
    pub(crate) fn retarget(&self, target: Target) {
        *self.target.lock().unwrap() = target;
        self.changed();
    }

    /// What shelfmpv is, for `/resources`.
    fn resources(&self) -> String {
        xml::resources(&self.player)
    }
}

/// Everything cast needs kept alive. Dropping it stops announcing and stops listening.
pub struct Cast {
    pub shared: Arc<Shared>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    /// Held separately from the other tasks because saying goodbye has to be waited
    /// for, and aborting it would be the one thing that skips the goodbye.
    goodbye: Option<(oneshot::Sender<()>, tokio::task::JoinHandle<()>)>,
}

impl Cast {
    /// Stop announcing and leave the cast menus of everything on the network. Worth
    /// waiting for, but not worth hanging an exit on.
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

/// Who we are and where to listen: everything cast needs that is decided before the UI
/// exists. Where the media comes from is not part of it, because that changes whenever
/// the viewer switches server, and a target is started afresh on switching back to Plex.
#[derive(Debug, Clone)]
pub struct Setup {
    pub player: Player,
    pub bind: IpAddr,
    pub interface: Ipv4Addr,
}

/// Casting as it stands at launch: how to be a cast target, and - when the server in use
/// is Plex and known - which server the controllers that find us are to be sent to.
/// Without a target there is nothing worth announcing yet, but the setup is kept for
/// whenever a switch to a Plex server supplies one.
#[derive(Debug, Clone)]
pub struct Launch {
    pub setup: Setup,
    pub target: Option<Target>,
}

/// Start announcing and listening. The bound address is returned so a test can talk to
/// the server without guessing, and so the port actually in use is the one announced.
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
    let goodbye = match gdm::bind(interface).await {
        Ok(socket) => {
            let (signal, shutdown) = oneshot::channel();
            Some((
                signal,
                tokio::spawn(gdm::announce(socket, player, shared.clone(), shutdown)),
            ))
        }
        // Without GDM we are still reachable by anyone told where we are, which is
        // what the browser script does, so this is a reduction and not a failure.
        Err(e) => {
            tracing::warn!("not discoverable on the network: {e:#}");
            None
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

/// `start` for where a failure costs only casting, never what was being started.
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

/// Push the timeline to every subscribed controller whenever something changes.
async fn push(shared: Arc<Shared>, http: Http) {
    let mut revision = shared.revision.subscribe();
    while revision.changed().await.is_ok() {
        let targets: Vec<_> = shared
            .controllers
            .lock()
            .unwrap()
            .values()
            .filter_map(|controller| {
                let url = controller.url.clone()?;
                Some((url, controller.command_id))
            })
            .collect();
        if targets.is_empty() {
            continue;
        }
        for (target, command_id) in targets {
            let body = shared.timeline(Some(command_id));
            let url = format!("{target}/:/timeline");
            let request = http
                .request(reqwest::Method::POST, &url)
                .header("Content-Type", "application/x-www-form-urlencoded")
                .timeout(PUSH_TIMEOUT)
                .body(body);
            // Fired and forgotten on purpose: a controller that has gone away must not
            // delay the ones that are still there, nor the next change.
            tokio::spawn(async move {
                if let Err(e) = request.send().await {
                    tracing::debug!("could not push a timeline to {url}: {e}");
                }
            });
        }
    }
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

    fn snapshot(kind: Kind) -> Snapshot {
        Snapshot {
            kind,
            id: "20472".into(),
            key: "/library/metadata/20472".into(),
            time_ms: 61_000,
            duration_ms: 2_700_000,
            paused: false,
            queued: None,
        }
    }

    /// The one `Timeline` element for this media type, as raw text.
    fn line(document: &str, kind: &str) -> String {
        document
            .split("<Timeline ")
            .find(|part| part.starts_with(&format!("type=\"{kind}\"")))
            .unwrap_or_else(|| panic!("no {kind} timeline in {document}"))
            .to_string()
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

    /// Someone who only ever fired one command is not still at the controls an hour
    /// later, but a subscriber stays until it says it has gone.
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
