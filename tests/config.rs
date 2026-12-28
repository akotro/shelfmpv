use std::path::Path;

use serde_json::json;
use shelfmpv::config::Config;

fn run(config: &Path, state: &Path, args: &[&str]) -> (bool, String, String) {
    let mut run = std::process::Command::new(env!("CARGO_BIN_EXE_shelfmpv"));
    for (name, _) in std::env::vars().filter(|(name, _)| name.starts_with("SHELFMPV_")) {
        run.env_remove(name);
    }
    let ran = run
        .args(args)
        .env("SHELFMPV_CONFIG", config)
        .env("SHELFMPV_STATE", state)
        .output()
        .expect("shelfmpv runs");
    let said = |bytes| String::from_utf8(bytes).expect("text");
    (ran.status.success(), said(ran.stdout), said(ran.stderr))
}

#[test]
fn options_are_read_and_sign_in_keys_are_ignored() {
    let config: Config = serde_json::from_value(json!({
        "client_id": "id",
        "plex": { "token": "ACCOUNT" },
        "mpv": "/opt/mpv",
        "cast": { "port": 32501 },
    }))
    .expect("loads");

    assert_eq!(config.settings.mpv.as_deref(), Some("/opt/mpv"));
    assert_eq!(config.cast.port, Some(32501));
}

#[test]
fn every_command_says_what_is_wrong_with_the_config() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = dir.path().join("state.json");
    let malformed = dir.path().join("malformed.json");
    std::fs::write(&malformed, "{ not json").expect("written");
    for (config, why) in [(malformed.as_path(), "parsing"), (dir.path(), "reading")] {
        for command in ["config", "servers"] {
            let (ok, stdout, stderr) = run(config, &state, &[command]);
            assert!(!ok, "{command} went on with {}", config.display());
            assert_eq!(stdout, "", "{command}");
            assert!(
                stderr.contains(&format!("{why} {}", config.display())),
                "{stderr}"
            );
        }
    }
}

#[test]
fn a_first_run_writes_the_state_file_but_no_config_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config.json");
    let state = dir.path().join("state.json");

    let (ok, stdout, stderr) = run(&config, &state, &["--quality", "4 Mbps", "config"]);

    assert!(ok, "{stderr}");
    assert!(stdout.contains("command line"), "{stdout}");
    assert!(stdout.contains(config.to_str().unwrap()), "{stdout}");
    assert!(stdout.contains(state.to_str().unwrap()), "{stdout}");
    assert!(state.exists());
    assert!(!config.exists());
}

#[test]
fn switching_server_and_signing_out_leave_the_config_alone() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config.json");
    let state = dir.path().join("state.json");
    let written = "{ \"mouse\":false,\n\n \"unknown\": 1 }";
    std::fs::write(&config, written).unwrap();
    let server = |id: &str| json!({ "id": id, "name": id, "base": "http://127.0.0.1:1", "user_id": "u", "token": "t" });
    std::fs::write(
        &state,
        json!({ "client_id": "id", "jellyfin": [server("one"), server("two")] }).to_string(),
    )
    .unwrap();

    for args in [&["use-server", "two"][..], &["logout"]] {
        let before = std::fs::read(&state).unwrap();
        let (ok, _, stderr) = run(&config, &state, args);
        assert!(ok, "{stderr}");
        assert_ne!(std::fs::read(&state).unwrap(), before, "{args:?}");
        assert_eq!(std::fs::read_to_string(&config).unwrap(), written);
    }
}

fn v0_3_0_config() -> serde_json::Value {
    json!({
        "client_id": "old-id",
        "server": { "kind": "jellyfin", "id": "one" },
        "plex": { "token": "SECRET" },
        "jellyfin": [{ "id": "one", "name": "home", "base": "http://127.0.0.1:1", "user_id": "u", "token": "SECRET" }],
        "cast": { "port": 32501 },
        "mouse": false,
        "unknown": { "kept": [1, 2] },
    })
}

fn read(path: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn assert_moved(config: &Path, state: &Path) {
    let old = v0_3_0_config();
    assert_eq!(
        read(config),
        json!({ "cast": old["cast"], "mouse": old["mouse"], "unknown": old["unknown"] })
    );
    assert_eq!(
        read(state),
        json!({
            "client_id": old["client_id"],
            "server": old["server"],
            "plex": old["plex"],
            "jellyfin": old["jellyfin"],
        })
    );
}

#[test]
fn old_sign_ins_move_to_the_state_file_and_everything_else_stays() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.json");
    let state = dir.path().join("state").join("state.json");
    let lock = dir.path().join("config.json.lock");
    std::fs::write(&config, v0_3_0_config().to_string()).unwrap();
    std::fs::write(&lock, "").unwrap();

    for _ in 0..2 {
        let (ok, _, stderr) = run(&config, &state, &["config"]);
        assert!(ok, "{stderr}");
        assert_eq!(stderr, "");
        assert_moved(&config, &state);
        assert!(!lock.exists());
    }
}

#[cfg(unix)]
#[test]
fn moving_sign_ins_out_of_a_symlinked_config_keeps_the_link() {
    let dir = tempfile::tempdir().unwrap();
    let dotfiles = dir.path().join("dotfiles");
    std::fs::create_dir(&dotfiles).unwrap();
    let target = dotfiles.join("shelfmpv.json");
    let lock = dotfiles.join("shelfmpv.json.lock");
    let config = dir.path().join("config.json");
    let state = dir.path().join("state.json");
    std::fs::write(&target, v0_3_0_config().to_string()).unwrap();
    std::fs::write(&lock, "").unwrap();
    std::os::unix::fs::symlink("dotfiles/shelfmpv.json", &config).unwrap();

    let (ok, _, stderr) = run(&config, &state, &["config"]);

    assert!(ok, "{stderr}");
    assert!(config.is_symlink());
    assert_moved(&target, &state);
    assert!(!lock.exists());
}

#[cfg(unix)]
#[test]
fn sign_ins_in_a_config_that_cannot_be_written_are_still_moved() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    std::fs::create_dir(&store).unwrap();
    let config = store.join("config.json");
    let state = dir.path().join("state.json");
    std::fs::write(&config, v0_3_0_config().to_string()).unwrap();
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o500)).unwrap();

    let (ok, _, first) = run(&config, &state, &["config"]);
    let (ok_again, _, second) = run(&config, &state, &["config"]);
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o700)).unwrap();

    assert!(ok && ok_again, "{first}{second}");
    assert_eq!(
        first.matches("could not be removed from").count(),
        1,
        "{first}"
    );
    assert_eq!(first.matches("WARN").count(), 1, "{first}");
    assert_eq!(second.matches("remove these keys").count(), 1, "{second}");
    assert!(!format!("{first}{second}").contains("SECRET"));
    assert_eq!(read(&config), v0_3_0_config());
    assert_eq!(read(&state)["client_id"], "old-id");
}

#[test]
fn an_existing_state_file_wins_over_sign_ins_in_the_config() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.json");
    let state = dir.path().join("state.json");
    let kept = json!({ "client_id": "new-id" });
    std::fs::write(&config, v0_3_0_config().to_string()).unwrap();
    std::fs::write(&state, kept.to_string()).unwrap();

    let (ok, _, stderr) = run(&config, &state, &["config"]);

    assert!(ok, "{stderr}");
    assert_eq!(stderr.matches("WARN").count(), 1, "{stderr}");
    assert!(stderr.contains(config.to_str().unwrap()), "{stderr}");
    assert!(
        stderr.contains("client_id, server, plex, jellyfin"),
        "{stderr}"
    );
    assert!(!stderr.contains("SECRET"), "{stderr}");
    assert_eq!(read(&config), v0_3_0_config());
    assert_eq!(read(&state), kept);
}

#[test]
fn sign_ins_that_cannot_be_read_are_refused_without_quoting_them() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.json");
    let state = dir.path().join("state.json");
    let written = json!({ "client_id": "id", "plex": "SECRET" }).to_string();
    std::fs::write(&config, &written).unwrap();

    let (ok, _, stderr) = run(&config, &state, &["config"]);

    assert!(!ok);
    assert!(stderr.contains(config.to_str().unwrap()), "{stderr}");
    assert!(!stderr.contains("SECRET"), "{stderr}");
    assert!(!state.exists());
    assert_eq!(std::fs::read_to_string(&config).unwrap(), written);
}
