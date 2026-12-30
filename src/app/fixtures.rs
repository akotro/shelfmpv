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

pub(crate) fn first_server(app: &App) -> &Server {
    app.server(ServerId::default()).expect("connected")
}

pub(crate) fn press(app: &mut App, code: KeyCode) {
    app.handle(Msg::Input(Event::Key(KeyEvent::new(
        code,
        KeyModifiers::NONE,
    ))));
}

pub(crate) fn fill_home(app: &mut App) {
    // Without its server, or the libraries would be asked for their shelves.
    let server = app.servers[0].server.take();
    for load in home_loads() {
        app.handle(Msg::Loaded(Box::new(load)));
    }
    app.servers[0].server = server;
    app.rebuild_home(None);
}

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
    Msg::Playback(
        Epoch::default(),
        Playback::Started {
            title: title.into(),
            id: "1".into(),
            key: "/library/metadata/1".into(),
            kind: Kind::Video,
            position_ms: 0,
            duration_ms: 0,
            version: None,
            queued: None,
        },
    )
}

pub(crate) fn start(app: &mut App, title: &str) {
    let Msg::Playback(_, playing) = started(title) else {
        unreachable!()
    };
    app.handle(Msg::Playback(app.epoch, playing));
}

pub(crate) fn labels(app: &App) -> Vec<String> {
    app.screen()
        .expect("a screen is loaded")
        .visible()
        .map(|row| match row {
            Row::Header { .. } => format!("# {}", row.label()),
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

pub(crate) fn line(document: &str, kind: &str) -> String {
    document
        .split("<Timeline ")
        .find(|part| part.starts_with(&format!("type=\"{kind}\"")))
        .unwrap_or_else(|| panic!("no {kind} timeline in {document}"))
        .to_string()
}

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

pub(crate) fn plex_resources() -> Vec<crate::plex::client::Resource> {
    vec![
        resource("poemu", "server-1", "server"),
        resource("someones phone", "phone-9", "player,controller"),
        resource("spare", "server-2", "server"),
    ]
}

pub(crate) fn signed_in(in_use: serde_json::Value) -> State {
    serde_json::from_value(serde_json::json!({
        "client_id": "test-client",
        "server": in_use,
        "plex": { "token": "t", "server_id": "server-1" },
        "jellyfin": [{
            "id": "jf-1", "name": "pharos", "base": "http://pharos:8096",
            "user_id": "u", "token": "t",
        }],
    }))
    .expect("state parses")
}

pub(crate) fn server_list() -> Msg {
    let state = signed_in(serde_json::json!({ "kind": "plex" }));
    let rows = super::servers(&state, Some(Ok(plex_resources()))).expect("servers listed");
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
        account: Box::default(),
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
        account: Box::default(),
        cast: None,
    }))
}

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

/// Keeps the warnings of this thread in the app's log while the guard lives.
pub(crate) fn logging(app: &App) -> tracing::subscriber::DefaultGuard {
    use tracing_subscriber::{filter::LevelFilter, layer::SubscriberExt, Layer};
    let warnings = app.logs.clone().with_filter(LevelFilter::WARN);
    tracing::subscriber::set_default(tracing_subscriber::registry().with(warnings))
}

/// Without what the selected row's details and poster ran into.
pub(crate) fn logged(app: &App) -> Vec<String> {
    (app.logs.all().into_iter())
        .map(|record| record.message)
        .filter(|message| !message.starts_with("details: ") && !message.starts_with("poster: "))
        .collect()
}
