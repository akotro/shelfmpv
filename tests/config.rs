//! Config tests. `Config::path()` reads a process-wide env var, so these serialise
//! against one another rather than running in parallel.

use std::sync::{Mutex, MutexGuard};

use shelfmpv::config::{Chosen, Config, JellyfinServer, PlexAccount};
use shelfmpv::connect;

static ENV: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    ENV.lock().unwrap_or_else(|e| e.into_inner())
}

fn with_config_dir<T>(f: impl FnOnce(&std::path::Path) -> T) -> T {
    let _guard = lock();
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("nested").join("config.json");
    std::env::set_var("PLEXMPV_CONFIG", &path);
    let result = f(&path);
    std::env::remove_var("PLEXMPV_CONFIG");
    result
}

#[test]
fn a_first_run_writes_a_config_with_a_fresh_client_id() {
    with_config_dir(|path| {
        assert!(!path.exists());

        let config = Config::load().expect("first load should create a config");

        assert!(path.exists(), "the config should be written to disk");
        assert!(config.plex.token.is_none());
        assert!(config.plex.server_id.is_none());
        uuid::Uuid::parse_str(&config.client_id).expect("client_id should be a uuid");
    });
}

#[test]
fn the_client_id_survives_across_runs() {
    with_config_dir(|_| {
        let first = Config::load().expect("first load");
        let second = Config::load().expect("second load");
        assert_eq!(first.client_id, second.client_id);
    });
}

#[test]
fn saved_credentials_round_trip() {
    with_config_dir(|_| {
        let mut config = Config::load().expect("load");
        config.plex.token = Some("SECRET".into());
        config.plex.server_id = Some("server-1".into());
        config.save().expect("save");

        let reloaded = Config::load().expect("reload");
        assert_eq!(reloaded.plex.token.as_deref(), Some("SECRET"));
        assert_eq!(reloaded.plex.server_id.as_deref(), Some("server-1"));
        assert_eq!(reloaded.client_id, config.client_id);
    });
}

#[cfg(unix)]
#[test]
fn the_config_is_not_world_readable() {
    use std::os::unix::fs::PermissionsExt;

    with_config_dir(|path| {
        Config::load().expect("load");
        let mode = std::fs::metadata(path)
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "the file holds a Plex token");
    });
}

#[test]
fn a_corrupt_config_names_the_file_instead_of_being_silently_replaced() {
    with_config_dir(|path| {
        std::fs::create_dir_all(path.parent().unwrap()).expect("mkdir");
        std::fs::write(path, b"{not json").expect("write");

        let error = Config::load().expect_err("corrupt config should not be swallowed");
        assert!(format!("{error:#}").contains("config.json"));
    });
}

#[test]
fn asking_for_a_token_before_signing_in_points_at_the_login_command() {
    let config = Config {
        client_id: "id".into(),
        server: None,
        plex: PlexAccount {
            token: None,
            server_id: None,
            server_uri: None,
            server_token: None,
        },
        jellyfin: Vec::new(),
        cast: Default::default(),
        settings: Default::default(),
    };

    let error = config.plex.token().expect_err("no token yet");
    assert!(format!("{error:#}").contains("shelfmpv login"));
}

#[test]
fn a_remembered_address_is_only_offered_with_its_token() {
    let mut config = Config {
        client_id: "id".into(),
        server: None,
        plex: PlexAccount {
            token: None,
            server_id: None,
            server_uri: Some("http://server:32400".into()),
            server_token: None,
        },
        jellyfin: Vec::new(),
        cast: Default::default(),
        settings: Default::default(),
    };
    assert!(
        config.plex.connection().is_none(),
        "an address without its token cannot be used"
    );

    config
        .plex
        .cache_connection("http://server:32400", "SERVER_TOKEN");

    assert_eq!(
        config.plex.connection(),
        Some(("http://server:32400", "SERVER_TOKEN"))
    );
}

#[test]
fn pointing_at_a_different_server_forgets_the_old_address() {
    let mut config = Config {
        client_id: "id".into(),
        server: None,
        plex: PlexAccount {
            token: None,
            server_id: Some("first".into()),
            server_uri: Some("http://first:32400".into()),
            server_token: Some("FIRST_TOKEN".into()),
        },
        jellyfin: Vec::new(),
        cast: Default::default(),
        settings: Default::default(),
    };

    config.choose_plex("second");

    assert_eq!(config.plex.server_id.as_deref(), Some("second"));
    assert!(
        config.plex.connection().is_none(),
        "the cached address belonged to the previous server"
    );
}

#[test]
fn reselecting_the_same_server_keeps_its_address() {
    let mut config = Config {
        client_id: "id".into(),
        server: None,
        plex: PlexAccount {
            token: None,
            server_id: Some("first".into()),
            server_uri: Some("http://first:32400".into()),
            server_token: Some("FIRST_TOKEN".into()),
        },
        jellyfin: Vec::new(),
        cast: Default::default(),
        settings: Default::default(),
    };

    config.choose_plex("first");

    assert_eq!(
        config.plex.connection(),
        Some(("http://first:32400", "FIRST_TOKEN")),
        "nothing changed, so the shortcut should survive"
    );
}

/// A background rediscovery finishes long after it started, so it re-reads before writing
/// rather than saving the snapshot it set off with.
#[test]
fn a_refreshed_address_is_written_down() {
    with_config_dir(|_| {
        let mut started_with = Config::load().expect("loads");
        started_with.plex.token = Some("ACCOUNT".into());
        started_with.choose_plex("server-id");
        started_with.save().expect("saves");

        connect::remember(&started_with, "http://new", "SERVER").expect("remembers");

        let reloaded = Config::load().expect("reloads");
        assert_eq!(reloaded.plex.connection(), Some(("http://new", "SERVER")));
        assert_eq!(reloaded.plex.token.as_deref(), Some("ACCOUNT"));
    });
}

#[test]
fn a_refresh_that_finishes_after_a_server_switch_is_dropped() {
    with_config_dir(|_| {
        let mut started_with = Config::load().expect("loads");
        started_with.choose_plex("old-server");
        started_with.save().expect("saves");

        // The user picks a different server while the rediscovery is still in flight.
        let mut switched = Config::load().expect("loads");
        switched.choose_plex("new-server");
        switched.plex.cache_connection("http://chosen", "CHOSEN");
        switched.save().expect("saves");

        connect::remember(&started_with, "http://stale", "STALE").expect("no-op");

        let reloaded = Config::load().expect("reloads");
        assert_eq!(
            reloaded.plex.connection(),
            Some(("http://chosen", "CHOSEN")),
            "the in-flight refresh belonged to the server that was left behind"
        );
        assert_eq!(reloaded.plex.server_id.as_deref(), Some("new-server"));
    });
}

#[test]
fn a_refresh_that_finds_the_same_address_leaves_the_file_alone() {
    with_config_dir(|path| {
        let mut cfg = Config::load().expect("loads");
        cfg.choose_plex("server-id");
        cfg.plex.cache_connection("http://same", "SERVER");
        cfg.save().expect("saves");

        let untouched = std::fs::metadata(path)
            .expect("stat")
            .modified()
            .expect("mtime");
        std::thread::sleep(std::time::Duration::from_millis(20));

        connect::remember(&cfg, "http://same", "SERVER").expect("no-op");

        let after = std::fs::metadata(path)
            .expect("stat")
            .modified()
            .expect("mtime");
        assert_eq!(
            untouched, after,
            "nothing changed, so nothing should be rewritten"
        );
    });
}

#[test]
fn cast_settings_survive_being_written_and_read_back() {
    with_config_dir(|_| {
        let mut config = Config::load().expect("first load");
        config.cast = shelfmpv::cast::Options {
            enabled: Some(false),
            name: Some("workshop".into()),
            bind: Some(std::net::Ipv4Addr::LOCALHOST.into()),
            port: Some(32501),
            interface: Some(std::net::Ipv4Addr::new(192, 168, 68, 81)),
        };
        config.save().expect("save");

        assert_eq!(Config::load().expect("reload").cast, config.cast);
    });
}

/// Casting arrived after the config file did, so an older one has to keep working.
#[test]
fn a_config_written_before_casting_existed_still_loads() {
    with_config_dir(|path| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, r#"{"client_id":"id","token":null}"#).unwrap();

        let config = Config::load().expect("an older config still loads");

        assert_eq!(config.cast, shelfmpv::cast::Options::default());
    });
}

#[test]
fn the_rest_of_the_settings_survive_being_written_and_read_back() {
    with_config_dir(|_| {
        let mut config = Config::load().expect("first load");
        config.settings = shelfmpv::settings::Options {
            mpv: Some("/opt/mpv".into()),
            mpv_args: Some(vec!["--vo=gpu".into()]),
            posters: Some(false),
            skip_intro: Some(false),
            skip_intro_always: Some(true),
            skip_credits: Some(false),
            hide_shelves: Some(vec!["home.ondeck".into()]),
            quality: Some("4 Mbps".parse().expect("a rung")),
            mouse: Some(false),
            log: Some("shelfmpv=debug".into()),
            log_file: Some("/tmp/shelfmpv.log".into()),
        };
        config.save().expect("save");

        assert_eq!(Config::load().expect("reload").settings, config.settings);
    });
}

/// Read in the old shape, written back only in the new one - so the old one lasts until
/// the first save and no longer, and nothing has to read both for ever.
#[test]
fn an_old_config_is_written_back_in_the_new_shape() {
    with_config_dir(|path| {
        std::fs::create_dir_all(path.parent().unwrap()).expect("mkdir");
        let old = serde_json::json!({
            "client_id": "id",
            "token": "ACCOUNT",
            "server_id": "server-1",
            "server_uri": "http://server:32400",
            "server_token": "SERVER",
        });
        std::fs::write(path, old.to_string()).expect("write");

        let config = Config::load().expect("the old shape loads");
        config.save().expect("save");

        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).expect("read")).expect("json");
        for gone in ["token", "server_id", "server_uri", "server_token"] {
            assert!(
                written.get(gone).is_none(),
                "{gone} is still at the top level"
            );
        }
        assert_eq!(written["plex"]["token"], "ACCOUNT");
        assert_eq!(written["plex"]["server_uri"], "http://server:32400");
        assert_eq!(written["server"], serde_json::json!({ "kind": "plex" }));

        let reloaded = Config::load().expect("the new shape loads");
        assert_eq!(reloaded.plex, config.plex);
        assert_eq!(reloaded.server, Some(Chosen::Plex));
    });
}

/// A config that has never been signed in to anything names no server, rather than being
/// taken for an old Plex one with nothing in it.
#[test]
fn a_config_that_was_never_signed_in_chooses_nothing() {
    let config: Config = serde_json::from_value(serde_json::json!({ "client_id": "id" }))
        .expect("the barest config loads");

    assert_eq!(config.server, None);
    assert_eq!(config.plex, PlexAccount::default());
}

/// Jellyfin's servers and the choice of one survive a round trip, and sit beside a Plex
/// account without disturbing it: switching between them is not signing out of either.
#[test]
fn a_jellyfin_server_is_kept_beside_the_plex_account() {
    with_config_dir(|_| {
        let mut config = Config::load().expect("load");
        config.plex.token = Some("ACCOUNT".into());
        config.jellyfin.push(JellyfinServer {
            id: "f00d".into(),
            name: "home".into(),
            base: "https://jellyfin.example".into(),
            user_id: "u1".into(),
            token: "JF".into(),
        });
        config.server = Some(Chosen::Jellyfin("f00d".into()));
        config.save().expect("save");

        let reloaded = Config::load().expect("reload");
        assert_eq!(reloaded.server, Some(Chosen::Jellyfin("f00d".into())));
        assert_eq!(reloaded.jellyfin, config.jellyfin);
        assert_eq!(reloaded.plex.token.as_deref(), Some("ACCOUNT"));
    });
}

/// Signing out of Plex while a Jellyfin server is in use leaves it in use.
#[test]
fn signing_out_of_plex_leaves_a_jellyfin_choice_alone() {
    let mut config: Config =
        serde_json::from_value(serde_json::json!({ "client_id": "id" })).expect("loads");
    config.plex.token = Some("ACCOUNT".into());
    config.server = Some(Chosen::Jellyfin("f00d".into()));

    config.sign_out_of_plex();

    assert_eq!(config.plex, PlexAccount::default());
    assert_eq!(config.server, Some(Chosen::Jellyfin("f00d".into())));
}
