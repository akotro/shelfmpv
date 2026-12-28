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
