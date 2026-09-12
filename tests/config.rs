//! Config tests. `Config::path()` reads a process-wide env var, so these serialise
//! against one another rather than running in parallel.

use std::sync::{Mutex, MutexGuard};

use plexmpv::config::Config;
use plexmpv::connect;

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
        assert!(config.token.is_none());
        assert!(config.server_id.is_none());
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
        config.token = Some("SECRET".into());
        config.server_id = Some("server-1".into());
        config.save().expect("save");

        let reloaded = Config::load().expect("reload");
        assert_eq!(reloaded.token.as_deref(), Some("SECRET"));
        assert_eq!(reloaded.server_id.as_deref(), Some("server-1"));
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
        token: None,
        server_id: None,
        server_uri: None,
        server_token: None,
    };

    let error = config.token().expect_err("no token yet");
    assert!(format!("{error:#}").contains("plexmpv login"));
}

#[test]
fn a_remembered_address_is_only_offered_with_its_token() {
    let mut config = Config {
        client_id: "id".into(),
        token: None,
        server_id: None,
        server_uri: Some("http://server:32400".into()),
        server_token: None,
    };
    assert!(
        config.connection().is_none(),
        "an address without its token cannot be used"
    );

    config.cache_connection("http://server:32400", "SERVER_TOKEN");

    assert_eq!(
        config.connection(),
        Some(("http://server:32400", "SERVER_TOKEN"))
    );
}

#[test]
fn pointing_at_a_different_server_forgets_the_old_address() {
    let mut config = Config {
        client_id: "id".into(),
        token: None,
        server_id: Some("first".into()),
        server_uri: Some("http://first:32400".into()),
        server_token: Some("FIRST_TOKEN".into()),
    };

    config.select_server("second");

    assert_eq!(config.server_id.as_deref(), Some("second"));
    assert!(
        config.connection().is_none(),
        "the cached address belonged to the previous server"
    );
}

#[test]
fn reselecting_the_same_server_keeps_its_address() {
    let mut config = Config {
        client_id: "id".into(),
        token: None,
        server_id: Some("first".into()),
        server_uri: Some("http://first:32400".into()),
        server_token: Some("FIRST_TOKEN".into()),
    };

    config.select_server("first");

    assert_eq!(
        config.connection(),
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
        started_with.token = Some("ACCOUNT".into());
        started_with.select_server("server-id");
        started_with.save().expect("saves");

        connect::remember(&started_with, "http://new", "SERVER").expect("remembers");

        let reloaded = Config::load().expect("reloads");
        assert_eq!(reloaded.connection(), Some(("http://new", "SERVER")));
        assert_eq!(reloaded.token.as_deref(), Some("ACCOUNT"));
    });
}

#[test]
fn a_refresh_that_finishes_after_a_server_switch_is_dropped() {
    with_config_dir(|_| {
        let mut started_with = Config::load().expect("loads");
        started_with.select_server("old-server");
        started_with.save().expect("saves");

        // The user picks a different server while the rediscovery is still in flight.
        let mut switched = Config::load().expect("loads");
        switched.select_server("new-server");
        switched.cache_connection("http://chosen", "CHOSEN");
        switched.save().expect("saves");

        connect::remember(&started_with, "http://stale", "STALE").expect("no-op");

        let reloaded = Config::load().expect("reloads");
        assert_eq!(
            reloaded.connection(),
            Some(("http://chosen", "CHOSEN")),
            "the in-flight refresh belonged to the server that was left behind"
        );
        assert_eq!(reloaded.server_id.as_deref(), Some("new-server"));
    });
}

#[test]
fn a_refresh_that_finds_the_same_address_leaves_the_file_alone() {
    with_config_dir(|path| {
        let mut cfg = Config::load().expect("loads");
        cfg.select_server("server-id");
        cfg.cache_connection("http://same", "SERVER");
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
