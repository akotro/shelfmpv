//! Being something other devices can cast to.
//!
//! Two halves, and the UDP one is what makes the web UI work as well. A browser cannot
//! speak UDP, so it never finds a player by itself: it asks the Plex server, and the
//! server knows about players because they announce themselves over GDM. Announcing
//! once therefore covers phones, other Plex apps and the web UI alike, with no
//! per-client arrangement.
//!
//! Commands arrive from outside but are never carried out here. They are posted to the
//! app as [`Msg::Cast`] and reach mpv by the same route a keypress does, so the task
//! that owns the mpv socket stays the only writer on it.

mod gdm;
mod http;
mod xml;

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::settings::{flag, parsed, text};
use tokio::sync::{mpsc, oneshot, watch};

use crate::event::Msg;
use crate::playback::{self, Kind};
use crate::plex::Http;
use xml::Element;

/// The port real Plex players listen on. Controllers will try it without being told.
pub const DEFAULT_PORT: u16 = 32500;

/// How long a `poll?wait=1` is held open before answering anyway. Plex clients expect
/// to be answered well inside their own read timeout, so this stays under 30s.
const POLL_WAIT: Duration = Duration::from_secs(25);

/// How long to give a controller that has stopped listening. It is one of several, and
/// none of them may hold up the others.
const PUSH_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the goodbye is given before the exit carries on without it.
/// How long after its last command a controller that never subscribed still counts as
/// driving this player. Plex's own web client long-polls the timeline while its remote
/// is open, so this only lapses once someone has really gone away.
const RECENT: Duration = Duration::from_secs(60);
const GOODBYE_TIMEOUT: Duration = Duration::from_secs(1);

/// What can be asked for about casting, at each of the places it can be asked: the
/// config file, the environment, the command line. Nothing is decided here, so a layer
/// with no opinion leaves the layer beneath it alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// What to call this player in cast menus. Defaults to the machine's hostname.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// What the control server listens on. Narrowing this to a loopback or a single
    /// interface is how a player is kept off the rest of the network.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bind: Option<IpAddr>,
    /// `0` asks the operating system for any free port, which is then the port
    /// announced, so two instances on one machine do not fight over it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Address of the interface to be discovered on, for a machine on more than one
    /// network. Defaults to letting the routing table choose.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interface: Option<Ipv4Addr>,
}

impl Options {
    pub fn from_env() -> Result<Self> {
        Ok(Self {
            enabled: flag("PLEXMPV_CAST")?,
            name: text("PLEXMPV_CAST_NAME"),
            bind: parsed("PLEXMPV_CAST_BIND")?,
            port: parsed("PLEXMPV_CAST_PORT")?,
            interface: parsed("PLEXMPV_CAST_INTERFACE")?,
        })
    }

    /// Anything `top` has an opinion about wins; the rest is left as it was.
    #[must_use]
    pub fn overridden_by(self, top: Self) -> Self {
        Self {
            enabled: top.enabled.or(self.enabled),
            name: top.name.or(self.name),
            bind: top.bind.or(self.bind),
            port: top.port.or(self.port),
            interface: top.interface.or(self.interface),
        }
    }

    pub fn settle(self) -> Settings {
        Settings {
            enabled: self.enabled.unwrap_or(true),
            name: self.name.unwrap_or_else(hostname),
            bind: self.bind.unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
            port: self.port.unwrap_or(DEFAULT_PORT),
            interface: self.interface.unwrap_or(Ipv4Addr::UNSPECIFIED),
        }
    }
}

/// Casting as settled, with every layer consulted and the defaults filled in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub enabled: bool,
    pub name: String,
    pub bind: IpAddr,
    pub port: u16,
    pub interface: Ipv4Addr,
}

fn hostname() -> String {
    gethostname::gethostname().to_string_lossy().into_owned()
}

/// How plexmpv describes itself, in GDM and over HTTP alike. The two have to agree:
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

    pub fn product(&self) -> &'static str {
        "plexmpv"
    }

    pub fn version(&self) -> &'static str {
        env!("CARGO_PKG_VERSION")
    }

    /// What we will actually do when asked. `playqueues` is left out: a queue handed to
    /// us is played as the item it names, not as a queue we keep in step with the
    /// server, and claiming otherwise makes controllers offer controls that do nothing.
    pub fn capabilities(&self) -> &'static str {
        "timeline,playback,navigation"
    }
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

/// A press on a remote's direction pad. Advertising `navigation` and then ignoring it
/// is worse than not advertising it, so these drive the list the same way the keyboard
/// does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nav {
    Up,
    Down,
    Left,
    Right,
    Select,
    Back,
    Home,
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

/// What a remote controller has asked for.
#[derive(Debug, Clone, PartialEq)]
pub enum Remote {
    /// Play the item at this Plex key, from this offset. The queue it came from is not
    /// kept: the item's own siblings are a better playlist than a snapshot of one.
    Play {
        key: String,
        offset_ms: i64,
    },
    Stop,
    Player(playback::Command),
    Navigate(Nav),
}

/// The current item, as far as a controller is concerned.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub kind: Kind,
    pub rating_key: String,
    pub key: String,
    pub time_ms: i64,
    pub duration_ms: i64,
    pub paused: bool,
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
    target: Target,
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
            target,
            player,
            now: Mutex::new(Now {
                snapshot: None,
                volume: 100,
            }),
            controllers: Mutex::new(HashMap::new()),
            revision: watch::channel(0).0,
        })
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

    /// The timeline document, as three `Timeline` elements. Controllers expect one per
    /// media type and read the states together, so the idle ones are stated rather
    /// than omitted.
    pub fn timeline(&self, command_id: Option<i64>) -> String {
        let (snapshot, volume) = self.snapshot();
        let location = match snapshot.as_ref().map(|s| s.kind) {
            Some(Kind::Video) => "fullScreenVideo",
            Some(Kind::Music) => "fullScreenMusic",
            None => "navigation",
        };

        let mut container = Element::new("MediaContainer")
            .maybe("commandID", command_id)
            .attr("location", location);
        for kind in ["video", "music", "photo"] {
            container = container.child(self.line(kind, snapshot.as_ref(), volume));
        }
        container.document()
    }

    fn line(&self, kind: &'static str, snapshot: Option<&Snapshot>, volume: i64) -> Element {
        let line = Element::new("Timeline").attr("type", kind);
        let Some(snapshot) = snapshot.filter(|s| s.kind.as_plex() == kind) else {
            return line.attr("state", "stopped");
        };

        // A duration of zero is not a short item, it is an unknown one, and offering a
        // scrubber for it would let the controller seek somewhere that does not exist.
        let seekable = snapshot.duration_ms > 0;
        let mut controllable = vec![
            "playPause",
            "stop",
            "stepBack",
            "stepForward",
            "skipNext",
            "skipPrevious",
            "volume",
            "audioStream",
            "subtitleStream",
        ];
        if seekable {
            controllable.push("seekTo");
        }

        line.attr("state", if snapshot.paused { "paused" } else { "playing" })
            .attr("time", snapshot.time_ms)
            .attr("ratingKey", &snapshot.rating_key)
            .attr("key", &snapshot.key)
            .attr("containerKey", &snapshot.key)
            .maybe("duration", seekable.then_some(snapshot.duration_ms))
            .maybe(
                "seekRange",
                seekable.then(|| format!("0-{}", snapshot.duration_ms)),
            )
            .attr("machineIdentifier", &self.target.machine_identifier)
            .attr("protocol", &self.target.protocol)
            .attr("address", &self.target.address)
            .attr("port", self.target.port)
            .attr("volume", volume)
            .attr("controllable", controllable.join(","))
    }

    /// What plexmpv is, for `/resources`.
    fn resources(&self) -> String {
        Element::new("MediaContainer")
            .attr("size", 1)
            .child(
                Element::new("Player")
                    .attr("title", &self.player.name)
                    .attr("machineIdentifier", &self.player.id)
                    .attr("product", self.player.product())
                    .attr("platform", "Linux")
                    .attr("platformVersion", self.player.version())
                    .attr("protocol", "plex")
                    .attr("protocolVersion", 1)
                    .attr("protocolCapabilities", self.player.capabilities())
                    .attr("deviceClass", "pc")
                    .attr("version", self.player.version()),
            )
            .document()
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

/// Who we are and where the media comes from: everything cast needs that is decided
/// before the UI exists.
pub struct Setup {
    pub player: Player,
    pub target: Target,
    pub bind: IpAddr,
    pub interface: Ipv4Addr,
}

/// Start announcing and listening. The bound address is returned so a test can talk to
/// the server without guessing, and so the port actually in use is the one announced.
pub async fn start(setup: Setup, http: Http, tx: mpsc::Sender<Msg>) -> Result<(Cast, SocketAddr)> {
    let Setup {
        player,
        target,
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
                tokio::spawn(gdm::announce(socket, player, shutdown)),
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

    fn options(port: u16) -> Options {
        Options {
            port: Some(port),
            ..Default::default()
        }
    }

    #[test]
    fn casting_works_with_nothing_configured_anywhere() {
        let settings = Options::default().settle();

        assert!(settings.enabled, "casting is on unless turned off");
        assert_eq!(settings.port, DEFAULT_PORT);
        assert_eq!(settings.bind, IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        assert_eq!(settings.interface, Ipv4Addr::UNSPECIFIED);
        assert!(
            !settings.name.is_empty(),
            "a player has to be called something"
        );
    }

    #[test]
    fn the_layer_on_top_wins() {
        let settled = options(1)
            .overridden_by(options(2))
            .overridden_by(options(3));

        assert_eq!(settled.port, Some(3));
    }

    #[test]
    fn a_layer_with_nothing_to_say_leaves_the_one_below_it_alone() {
        let settled = options(32501).overridden_by(Options::default());

        assert_eq!(settled.port, Some(32501));
    }

    /// Every field is layered on its own, so naming a player in the config file and
    /// picking a port on the command line do not have to be repeated together.
    #[test]
    fn layers_are_combined_field_by_field_rather_than_replacing_each_other() {
        let config = Options {
            name: Some("workshop".into()),
            port: Some(32501),
            ..Default::default()
        };
        let command_line = Options {
            bind: Some(Ipv4Addr::LOCALHOST.into()),
            ..Default::default()
        };

        let settings = config.overridden_by(command_line).settle();

        assert_eq!(settings.name, "workshop");
        assert_eq!(settings.port, 32501);
        assert_eq!(settings.bind, IpAddr::V4(Ipv4Addr::LOCALHOST));
    }

    #[test]
    fn turning_casting_off_is_not_undone_by_a_layer_that_says_nothing() {
        let off = Options {
            enabled: Some(false),
            ..Default::default()
        };

        assert!(!off.overridden_by(Options::default()).settle().enabled);
    }

    /// Zero is how you ask for any free port, which is not the same as refusing to cast.
    #[test]
    fn a_port_of_zero_is_a_request_not_a_refusal() {
        let settings = options(0).settle();

        assert!(settings.enabled);
        assert_eq!(settings.port, 0);
    }

    #[test]
    fn a_config_file_with_nothing_to_say_about_casting_is_written_back_empty() {
        let written = serde_json::to_string(&Options::default()).unwrap();

        assert_eq!(
            written, "{}",
            "absent settings should not be written as nulls"
        );
    }

    #[test]
    fn casting_is_configured_in_the_config_file_by_name() {
        let options: Options = serde_json::from_str(
            r#"{"enabled":false,"name":"workshop","bind":"127.0.0.1","port":32501,"interface":"192.168.68.81"}"#,
        )
        .expect("a cast section parses");

        assert_eq!(
            options,
            Options {
                enabled: Some(false),
                name: Some("workshop".into()),
                bind: Some(Ipv4Addr::LOCALHOST.into()),
                port: Some(32501),
                interface: Some(Ipv4Addr::new(192, 168, 68, 81)),
            }
        );
    }

    /// One test for all of the environment, because the environment is shared by every
    /// test in this process and cannot be set in two places at once.
    #[test]
    fn casting_is_configured_in_the_environment() {
        for (name, value) in [
            ("PLEXMPV_CAST", "off"),
            ("PLEXMPV_CAST_NAME", "workshop"),
            ("PLEXMPV_CAST_BIND", "127.0.0.1"),
            ("PLEXMPV_CAST_PORT", "32501"),
            ("PLEXMPV_CAST_INTERFACE", "192.168.68.81"),
        ] {
            std::env::set_var(name, value);
        }
        assert_eq!(
            Options::from_env().expect("all of it is usable"),
            Options {
                enabled: Some(false),
                name: Some("workshop".into()),
                bind: Some(Ipv4Addr::LOCALHOST.into()),
                port: Some(32501),
                interface: Some(Ipv4Addr::new(192, 168, 68, 81)),
            }
        );

        for on in ["1", "on", "yes", "true"] {
            std::env::set_var("PLEXMPV_CAST", on);
            assert_eq!(Options::from_env().unwrap().enabled, Some(true), "{on}");
        }
        for off in ["0", "off", "no", "false", "OFF"] {
            std::env::set_var("PLEXMPV_CAST", off);
            assert_eq!(Options::from_env().unwrap().enabled, Some(false), "{off}");
        }

        // A value nobody can act on is worth complaining about, because ignoring it
        // quietly means casting not being where it was asked to be and nobody knowing.
        std::env::set_var("PLEXMPV_CAST", "maybe");
        assert!(Options::from_env()
            .unwrap_err()
            .to_string()
            .contains("on or off"));
        std::env::set_var("PLEXMPV_CAST", "");
        std::env::set_var("PLEXMPV_CAST_PORT", "no");
        assert!(Options::from_env()
            .unwrap_err()
            .to_string()
            .contains("PLEXMPV_CAST_PORT"));
        std::env::set_var("PLEXMPV_CAST_PORT", "70000");
        assert!(Options::from_env().is_err(), "a port has to fit in a port");
        std::env::set_var("PLEXMPV_CAST_BIND", "over there");
        assert!(Options::from_env().is_err());

        // An empty value is a shell saying nothing, not a shell saying "".
        let names = [
            "PLEXMPV_CAST",
            "PLEXMPV_CAST_NAME",
            "PLEXMPV_CAST_BIND",
            "PLEXMPV_CAST_PORT",
            "PLEXMPV_CAST_INTERFACE",
        ];
        for name in names {
            std::env::set_var(name, "");
        }
        assert_eq!(Options::from_env().unwrap(), Options::default());

        for name in names {
            std::env::remove_var(name);
        }
        assert_eq!(Options::from_env().unwrap(), Options::default());
    }

    fn shared() -> Arc<Shared> {
        Shared::new(
            Player::new("player-1", "workshop", 3005),
            Target::new("server-1", "https://pms.example.com:32400"),
        )
    }

    fn snapshot(kind: Kind) -> Snapshot {
        Snapshot {
            kind,
            rating_key: "20472".into(),
            key: "/library/metadata/20472".into(),
            time_ms: 61_000,
            duration_ms: 2_700_000,
            paused: false,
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
    fn nothing_playing_reports_every_type_as_stopped() {
        let document = shared().timeline(None);
        for kind in ["video", "music", "photo"] {
            assert!(
                line(&document, kind).contains("state=\"stopped\""),
                "{kind}"
            );
        }
    }

    #[test]
    fn the_timeline_says_where_the_item_lives_so_a_controller_can_follow_it() {
        let shared = shared();
        shared.started(snapshot(Kind::Video));

        let video = line(&shared.timeline(None), "video");
        assert!(video.contains("state=\"playing\""), "{video}");
        assert!(video.contains("ratingKey=\"20472\""), "{video}");
        assert!(video.contains("key=\"/library/metadata/20472\""), "{video}");
        assert!(video.contains("machineIdentifier=\"server-1\""), "{video}");
        assert!(video.contains("address=\"pms.example.com\""), "{video}");
        assert!(video.contains("port=\"32400\""), "{video}");
        assert!(video.contains("time=\"61000\""), "{video}");
        assert!(video.contains("duration=\"2700000\""), "{video}");
        assert!(video.contains("seekRange=\"0-2700000\""), "{video}");
    }

    #[test]
    fn only_the_type_being_played_is_active() {
        let shared = shared();
        shared.started(snapshot(Kind::Music));

        assert!(line(&shared.timeline(None), "music").contains("state=\"playing\""));
        assert!(line(&shared.timeline(None), "video").contains("state=\"stopped\""));
    }

    #[test]
    fn music_and_video_put_the_controller_in_different_places() {
        let shared = shared();
        shared.started(snapshot(Kind::Video));
        assert!(shared
            .timeline(None)
            .contains("location=\"fullScreenVideo\""));

        shared.started(snapshot(Kind::Music));
        assert!(shared
            .timeline(None)
            .contains("location=\"fullScreenMusic\""));
    }

    #[test]
    fn an_item_of_unknown_length_offers_no_scrubber_to_seek_with() {
        let shared = shared();
        shared.started(Snapshot {
            duration_ms: 0,
            ..snapshot(Kind::Video)
        });

        let video = line(&shared.timeline(None), "video");
        assert!(!video.contains("duration="), "{video}");
        assert!(!video.contains("seekRange="), "{video}");
        assert!(!video.contains("seekTo"), "{video}");
        // Everything that does not need a length still works.
        assert!(video.contains("playPause"), "{video}");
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
    fn the_command_number_is_echoed_back_when_there_is_one() {
        assert!(shared().timeline(Some(7)).contains("commandID=\"7\""));
        assert!(!shared().timeline(None).contains("commandID"));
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
    fn resources_describe_the_player_the_same_way_discovery_does() {
        let document = shared().resources();
        assert!(
            document.contains("machineIdentifier=\"player-1\""),
            "{document}"
        );
        assert!(document.contains("title=\"workshop\""), "{document}");
        assert!(
            document.contains("protocolCapabilities=\"timeline,playback,navigation\""),
            "{document}"
        );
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
    fn the_direction_names_plex_sends_are_understood() {
        assert_eq!(Nav::named("moveDown"), Some(Nav::Down));
        assert_eq!(Nav::named("select"), Some(Nav::Select));
        assert_eq!(Nav::named("back"), Some(Nav::Back));
        assert_eq!(Nav::named("home"), Some(Nav::Home));
        assert_eq!(Nav::named("contextMenu"), None);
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
}
