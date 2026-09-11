//! Config tests. `Config::path()` reads a process-wide env var, so these serialise
//! against one another rather than running in parallel.

use std::sync::{Mutex, MutexGuard};

use plexmpv::config::Config;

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
    };

    let error = config.token().expect_err("no token yet");
    assert!(format!("{error:#}").contains("plexmpv login"));
}
