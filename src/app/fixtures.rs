//! Shared test helpers for the `app` modules.
//!
//! `app` is split across several files, each with its own `#[cfg(test)] mod tests`, and a
//! test module is private to the module it sits in. Anything more than one of them needs
//! lives here rather than being written twice - the same arrangement `playback` uses.

use wiremock::MockServer;

use super::*;
use crate::plex::{self, Container};

pub(crate) fn container(json: &str) -> Container {
    Container::parse(json).expect("fixture should parse")
}

pub(crate) fn page(json: &str) -> PageItems {
    container(json).page()
}

pub(crate) fn shelves(json: &str) -> Vec<crate::media::Shelf> {
    container(json).shelves()
}

pub(crate) fn sections(json: &str) -> Vec<crate::media::Section> {
    container(json).sections()
}

pub(crate) fn test_app() -> (App, mpsc::Receiver<Msg>) {
    let (tx, rx) = mpsc::channel(16);
    let server = Server::Plex(plex::Server::new(
        Http::new("test-client").expect("client builds"),
        "http://server:32400".into(),
        "token".into(),
        Some("test-machine".into()),
    ));
    (App::new(server, tx), rx)
}

pub(crate) fn press(app: &mut App, code: KeyCode) {
    app.handle(Msg::Input(Event::Key(KeyEvent::new(
        code,
        KeyModifiers::NONE,
    ))));
}

pub(crate) fn fill_home(app: &mut App) {
    for load in home_loads() {
        app.handle(Msg::Loaded(Box::new(load)));
    }
}

/// Home's parts arrive separately now, so a test that wants a full home screen has to
/// hand over all of them. Nothing is playing, which is home's ordinary state.
pub(crate) fn home_loads() -> [Load; 3] {
    [
        Load::ContinueWatching(page(
            r#"{"MediaContainer":{"Metadata":[
                {"type":"movie","title":"Half Watched","year":2001,"ratingKey":"55",
                 "duration":1000,"viewOffset":500}
            ]}}"#,
        )),
        Load::Promoted(shelves(r#"{"MediaContainer":{}}"#)),
        Load::Libraries(sections(
            r#"{"MediaContainer":{"Directory":[
                {"key":"1","title":"Movies","type":"movie"},
                {"key":"2","title":"TV Shows","type":"show"}
            ]}}"#,
        )),
    ]
}

/// The sessions screen holding one session, shaped the way `/status/sessions` really
/// reports one - streams and all. A session is described as fully as a library row is,
/// which is why nothing about its shape is what keeps it from being looked up again.
pub(crate) fn sessions_load() -> Load {
    Load::Screen {
        title: "Now Playing".into(),
        source: Source::Sessions,
        page: page(
            r#"{"MediaContainer":{"size":1,"Metadata":[
                {"type":"track","title":"Change","ratingKey":"9499",
                 "grandparentTitle":"Big Thief","duration":295454,"viewOffset":179434,
                 "User":{"id":"1","title":"kotro"},
                 "Player":{"title":"keiko","product":"shelfmpv","state":"playing"},
                 "Media":[{"audioCodec":"flac","container":"flac","Part":[
                     {"container":"flac","size":9200000,"Stream":[
                         {"streamType":2,"codec":"flac","audioChannelLayout":"stereo"}
                     ]}
                 ]}]}
            ]}}"#,
        ),
    }
}

pub(crate) fn started(title: &str) -> Msg {
    Msg::Playback(Playback::Started {
        title: title.into(),
        id: "1".into(),
        key: "/library/metadata/1".into(),
        kind: Kind::Video,
        duration_ms: 0,
        queued: None,
    })
}

pub(crate) fn labels(app: &App) -> Vec<String> {
    app.screen()
        .expect("a screen is loaded")
        .visible()
        .map(|row| match row {
            Row::Header { title, .. } => format!("# {title}"),
            Row::Section { title, .. } => format!("[{title}]"),
            Row::Item(item) => item.display_title(),
            Row::Server { name, .. } => format!("<{name}>"),
            Row::Choice { title, current, .. } => {
                format!("{}{title}", if *current { "* " } else { "" })
            }
        })
        .collect()
}

pub(crate) fn castable() -> std::sync::Arc<cast::plex::Shared> {
    cast::plex::Shared::new(
        cast::plex::Player::new("player-1", "workshop", 3005),
        cast::plex::Target::new("server-1", "https://pms.example.com:32400"),
    )
}

/// The `Timeline` element for this media type, as raw text.
pub(crate) fn line(document: &str, kind: &str) -> String {
    document
        .split("<Timeline ")
        .find(|part| part.starts_with(&format!("type=\"{kind}\"")))
        .unwrap_or_else(|| panic!("no {kind} timeline in {document}"))
        .to_string()
}

/// A promoted list shaped like the real one: Continue Watching named but sent empty,
/// and two shelves that carry both their items and the query they came from.
pub(crate) fn promoted_load() -> Load {
    Load::Promoted(shelves(
        r#"{"MediaContainer":{"Hub":[
            {"title":"Continue Watching","hubIdentifier":"home.continue",
             "context":"hub.home.continue","size":0},
            {"title":"On Deck","hubIdentifier":"home.ondeck",
             "context":"hub.home.ondeck","key":"/hubs/home/onDeck",
             "Metadata":[{"type":"movie","title":"Stalker","year":1979,"ratingKey":"7"}]},
            {"title":"Recently Added","hubIdentifier":"movie.recentlyadded.1",
             "context":"hub.movie.recentlyadded",
             "key":"/library/sections/1/all?sort=addedAt:desc",
             "Metadata":[{"type":"movie","title":"Solaris","year":1972,"ratingKey":"9"}]}
        ]}}"#,
    ))
}

pub(crate) fn typed(app: &App) -> Option<&str> {
    app.prompt.as_ref().map(|p| p.text.as_str())
}

pub(crate) fn type_in(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

pub(crate) fn library_load() -> Load {
    Load::Library {
        title: "Movies".into(),
        section: "1".into(),
        shelves: shelves(
            r#"{"MediaContainer":{"Hub":[
                {"title":"Recently Added","more":true,
                 "key":"/library/sections/1/all?sort=addedAt:desc","Metadata":[
                    {"type":"movie","title":"Alien","year":1979,"ratingKey":"1"},
                    {"type":"movie","title":"Aliens","year":1986,"ratingKey":"2"}
                ]},
                {"title":"Nothing Here","Metadata":[]}
            ]}}"#,
        ),
        page: page(
            r#"{"MediaContainer":{"size":1,"totalSize":3,"Metadata":[
                {"type":"movie","title":"Andrei Rublev","year":1966,"ratingKey":"3"}
            ]}}"#,
        ),
    }
}

pub(crate) fn children_load() -> Msg {
    Msg::Loaded(Box::new(Load::Screen {
        title: "The Bear".into(),
        source: Source::Children("10713".into()),
        page: page(
            r#"{"MediaContainer":{"size":2,"totalSize":2,"Metadata":[
                {"type":"season","title":"Season 1","ratingKey":"901"},
                {"type":"season","title":"Season 2","ratingKey":"902"}
            ]}}"#,
        ),
    }))
}

pub(crate) fn shelf_load() -> Msg {
    Msg::Loaded(Box::new(Load::Screen {
        title: "Recently Added".into(),
        source: Source::Listing(Listing::new("/library/sections/1/all?sort=addedAt:desc")),
        page: page(
            r#"{"MediaContainer":{"size":2,"totalSize":40,"Metadata":[
                {"type":"movie","title":"Solaris","year":1972,"ratingKey":"11"},
                {"type":"movie","title":"Stalker","year":1979,"ratingKey":"12"}
            ]}}"#,
        ),
    }))
}

pub(crate) fn resource(name: &str, id: &str, provides: &str) -> crate::plex::client::Resource {
    crate::plex::client::Resource {
        name: name.into(),
        client_identifier: id.into(),
        provides: provides.into(),
        access_token: Some("t".into()),
        owned: true,
        connections: Vec::new(),
    }
}

/// What plex.tv says the account can reach: two servers, and a phone that is not one.
pub(crate) fn plex_resources() -> Vec<crate::plex::client::Resource> {
    vec![
        resource("poemu", "server-1", "server"),
        resource("someones phone", "phone-9", "player,controller"),
        resource("spare", "server-2", "server"),
    ]
}

/// Signed in to a Plex account whose server is `server-1`, and to one Jellyfin server,
/// `pharos`. `in_use` says which of the two kinds is chosen, as the config file does.
pub(crate) fn signed_in(in_use: serde_json::Value) -> Config {
    serde_json::from_value(serde_json::json!({
        "client_id": "test-client",
        "server": in_use,
        "plex": { "token": "t", "server_id": "server-1" },
        "jellyfin": [{
            "id": "jf-1", "name": "pharos", "base": "http://pharos:8096",
            "user_id": "u", "token": "t",
        }],
    }))
    .expect("config parses")
}

pub(crate) fn server_list() -> Msg {
    let cfg = signed_in(serde_json::json!({ "kind": "plex" }));
    let rows = super::servers(&cfg, Some(Ok(plex_resources()))).expect("servers listed");
    Msg::Loaded(Box::new(Load::Servers(rows)))
}

pub(crate) fn switched_to(name: &str, id: &str, base: &str) -> Msg {
    Msg::Loaded(Box::new(Load::Switched {
        server: Box::new(Server::Plex(plex::Server::new(
            Http::new("test-client").expect("client builds"),
            base.into(),
            "token".into(),
            Some("test-machine".into()),
        ))),
        id: id.into(),
        name: name.into(),
        cast: None,
    }))
}

pub(crate) fn switched_to_jellyfin(name: &str, id: &str, base: &str) -> Msg {
    Msg::Loaded(Box::new(Load::Switched {
        server: Box::new(Server::Jellyfin(crate::jellyfin::Server::new(
            crate::jellyfin::Http::new("test-client").expect("client builds"),
            base.into(),
            id.into(),
            "u".into(),
            "t".into(),
        ))),
        id: id.into(),
        name: name.into(),
        cast: None,
    }))
}

/// A listing as most of them arrive: `Media` and `Part`, but no `Stream` records
/// under them, so nothing that lives on a stream can be shown from it alone.
pub(crate) fn partial_load() -> Msg {
    Msg::Loaded(Box::new(Load::Screen {
        title: "Recently Added".into(),
        source: Source::Listing(Listing::new("/library/sections/1/all?sort=addedAt:desc")),
        page: page(
            r#"{"MediaContainer":{"size":1,"totalSize":1,"Metadata":[
                {"type":"movie","title":"Tony","year":2026,"ratingKey":"21192",
                 "Media":[{"width":3836,"height":2072,"videoCodec":"hevc",
                           "container":"mkv","Part":[{"size":20187433984}]}]}
            ]}}"#,
        ),
    }))
}

pub(crate) fn app_against(mock: &MockServer) -> (App, mpsc::Receiver<Msg>) {
    let (tx, rx) = mpsc::channel(16);
    let server = Server::Plex(plex::Server::new(
        Http::new("test-client").expect("client builds"),
        mock.uri(),
        "token".into(),
        Some("test-machine".into()),
    ));
    (App::new(server, tx), rx)
}

/// Drive the app until `done` holds, handling whatever arrives on the way. Which
/// messages a screen change produces, and in what order, is not the point of a test
/// about where it ended up.
pub(crate) async fn settle(
    app: &mut App,
    rx: &mut mpsc::Receiver<Msg>,
    what: &str,
    done: impl Fn(&App) -> bool,
) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while !done(app) {
        let msg = tokio::time::timeout_at(deadline, rx.recv())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
            .expect("the channel stays open");
        app.handle(msg);
    }
}
