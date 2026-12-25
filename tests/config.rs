use std::sync::{Mutex, MutexGuard};

use shelfmpv::config::{Chosen, Config, JellyfinServer, PlexAccount};
use shelfmpv::connect;

// std::env::set_var is process-wide: these tests serialise on ENV rather than race.
static ENV: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    ENV.lock().unwrap_or_else(|e| e.into_inner())
}

fn with_config_dir<T>(f: impl FnOnce(&std::path::Path) -> T) -> T {
    let _guard = lock();
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("nested").join("config.json");
    std::env::set_var("SHELFMPV_CONFIG", &path);
    let result = f(&path);
    std::env::remove_var("SHELFMPV_CONFIG");
    result
}

fn update(edit: impl FnOnce(&mut Config)) -> Config {
    Config::load().unwrap().update(edit).unwrap()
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
        let config = update(|config| {
            config.plex.token = Some("SECRET".into());
            config.plex.server_id = Some("server-1".into());
        });

        let reloaded = Config::load().expect("reload");
        assert_eq!(reloaded.plex.token.as_deref(), Some("SECRET"));
        assert_eq!(reloaded.plex.server_id.as_deref(), Some("server-1"));
        assert_eq!(reloaded.client_id, config.client_id);
    });
}

#[test]
fn saving_replaces_the_file_without_changing_an_open_snapshot() {
    use std::io::Read;

    with_config_dir(|path| {
        let cfg = Config::load().unwrap();
        let mut old = std::fs::File::open(path).unwrap();
        cfg.update(|cfg| cfg.choose_plex("next")).unwrap();

        let mut bytes = Vec::new();
        old.read_to_end(&mut bytes).unwrap();
        assert_eq!(
            serde_json::from_slice::<Config>(&bytes).unwrap().server,
            None
        );
        assert_eq!(Config::load().unwrap().server, Some(Chosen::Plex));
    });
}

#[cfg(unix)]
#[test]
fn saving_through_a_symlink_keeps_the_link() {
    with_config_dir(|path| {
        let cfg = Config::load().unwrap();
        let target = path.with_file_name("target.json");
        std::fs::rename(path, &target).unwrap();
        std::os::unix::fs::symlink("target.json", path).unwrap();
        cfg.update(|cfg| cfg.choose_plex("next")).unwrap();
        assert!(path.is_symlink());
        assert_eq!(Config::load().unwrap().server, Some(Chosen::Plex));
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

#[test]
fn simultaneous_first_runs_share_one_client_id() {
    with_config_dir(|_| {
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            let runs: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        Config::load().unwrap().client_id
                    })
                })
                .collect();
            for run in runs {
                assert_eq!(run.join().unwrap(), Config::load().unwrap().client_id);
            }
        });
    });
}

#[test]
fn a_pending_refresh_cannot_restore_an_account_after_logout() {
    with_config_dir(|_| {
        let started = update(|started| {
            started.plex.token = Some("old".into());
        });
        started.update(Config::sign_out_of_plex).unwrap();
        connect::remember(&started, "http://old", "stale").unwrap();
        assert_eq!(Config::load().unwrap().plex, PlexAccount::default());
    });
}

#[test]
fn logout_wins_a_race_with_a_connection_refresh() {
    with_config_dir(|_| {
        let cfg = update(|current| {
            current.plex.token = Some("old".into());
            current.choose_plex("same-server");
        });
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                barrier.wait();
                connect::remember(&cfg, "http://old", "stale").unwrap();
            });
            barrier.wait();
            cfg.update(Config::sign_out_of_plex).unwrap();
        });
        assert_eq!(Config::load().unwrap().plex, PlexAccount::default());
    });
}

#[test]
fn an_old_account_cannot_overwrite_a_new_login_on_the_same_server() {
    with_config_dir(|_| {
        let old = update(|cfg| {
            cfg.choose_plex("same-server");
            cfg.plex.token = Some("old".into());
        });
        let new = old
            .update(|cfg| cfg.plex.token = Some("new".into()))
            .unwrap();
        connect::remember(&old, "http://old", "stale").unwrap();
        assert!(old.update(|cfg| cfg.choose_plex("elsewhere")).is_err());
        assert_eq!(Config::load().unwrap(), new);
    });
}

#[test]
fn concurrent_edits_preserve_unrelated_changes() {
    with_config_dir(|_| {
        let cfg = Config::load().unwrap();
        let barrier = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    barrier.wait();
                    cfg.update(|current| *current.cast.port.get_or_insert(0) += 1)
                        .unwrap();
                });
            }
        });
        cfg.update(|current| current.choose_plex("next")).unwrap();
        assert_eq!(Config::load().unwrap().cast.port, Some(4));
    });
}

#[test]
fn a_refreshed_address_is_written_down() {
    with_config_dir(|_| {
        let started_with = update(|started_with| {
            started_with.plex.token = Some("ACCOUNT".into());
            started_with.choose_plex("server-id");
        });

        connect::remember(&started_with, "http://new", "SERVER").expect("remembers");

        let reloaded = Config::load().expect("reloads");
        assert_eq!(reloaded.plex.connection(), Some(("http://new", "SERVER")));
        assert_eq!(reloaded.plex.token.as_deref(), Some("ACCOUNT"));
    });
}

#[test]
fn a_refresh_that_finishes_after_a_server_switch_is_dropped() {
    with_config_dir(|_| {
        let started_with = update(|started_with| {
            started_with.choose_plex("old-server");
        });

        update(|switched| {
            switched.choose_plex("new-server");
            switched.plex.cache_connection("http://chosen", "CHOSEN");
        });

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
        let cfg = update(|cfg| {
            cfg.choose_plex("server-id");
            cfg.plex.cache_connection("http://same", "SERVER");
        });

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
        let config = update(|config| {
            config.cast = shelfmpv::cast::Options {
                enabled: Some(false),
                name: Some("workshop".into()),
                bind: Some(std::net::Ipv4Addr::LOCALHOST.into()),
                port: Some(32501),
                interface: Some(std::net::Ipv4Addr::new(192, 168, 68, 81)),
            };
        });

        assert_eq!(Config::load().expect("reload").cast, config.cast);
    });
}

#[test]
fn a_config_written_before_casting_existed_still_loads() {
    with_config_dir(|path| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, r#"{"client_id":"id"}"#).unwrap();

        let config = Config::load().expect("an older config still loads");

        assert_eq!(config.cast, shelfmpv::cast::Options::default());
    });
}

#[test]
fn the_rest_of_the_settings_survive_being_written_and_read_back() {
    with_config_dir(|_| {
        let config = update(|config| {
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
                splash: Some(false),
                log: Some("shelfmpv=debug".into()),
                log_file: Some("/tmp/shelfmpv.log".into()),
            };
        });

        assert_eq!(Config::load().expect("reload").settings, config.settings);
    });
}

#[test]
fn a_config_that_was_never_signed_in_chooses_nothing() {
    let config: Config = serde_json::from_value(serde_json::json!({ "client_id": "id" }))
        .expect("the barest config loads");

    assert_eq!(config.server, None);
    assert_eq!(config.plex, PlexAccount::default());
}

#[test]
fn a_jellyfin_server_is_kept_beside_the_plex_account() {
    with_config_dir(|_| {
        let config = update(|config| {
            config.plex.token = Some("ACCOUNT".into());
            config.jellyfin.push(JellyfinServer {
                id: "f00d".into(),
                name: "home".into(),
                base: "https://jellyfin.example".into(),
                user_id: "u1".into(),
                token: "JF".into(),
            });
            config.server = Some(Chosen::Jellyfin("f00d".into()));
        });

        let reloaded = Config::load().expect("reload");
        assert_eq!(reloaded.server, Some(Chosen::Jellyfin("f00d".into())));
        assert_eq!(reloaded.jellyfin, config.jellyfin);
        assert_eq!(reloaded.plex.token.as_deref(), Some("ACCOUNT"));
    });
}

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

#[test]
fn every_command_says_what_is_wrong_with_the_config() {
    let run = |config: &std::path::Path, command: &str| {
        let mut run = std::process::Command::new(env!("CARGO_BIN_EXE_shelfmpv"));
        for (name, _) in std::env::vars().filter(|(name, _)| name.starts_with("SHELFMPV_")) {
            run.env_remove(name);
        }
        let ran = run
            .args(["--quality", "4 Mbps", command])
            .env("SHELFMPV_CONFIG", config)
            .output()
            .expect("shelfmpv runs");
        let said = |bytes| String::from_utf8(bytes).expect("text");
        (ran.status.success(), said(ran.stdout), said(ran.stderr))
    };

    let dir = tempfile::tempdir().expect("tempdir");
    let malformed = dir.path().join("malformed.json");
    std::fs::write(&malformed, "{ not json").expect("written");
    for (config, why) in [(malformed.as_path(), "parsing"), (dir.path(), "reading")] {
        for command in ["config", "servers"] {
            let (ok, stdout, stderr) = run(config, command);
            assert!(!ok, "{command} went on with {}", config.display());
            assert_eq!(stdout, "", "{command}");
            assert!(
                stderr.contains(&format!("{why} {}", config.display())),
                "{stderr}"
            );
        }
    }

    let absent = dir.path().join("absent.json");
    let (ok, stdout, stderr) = run(&absent, "config");
    assert!(ok, "{stderr}");
    assert!(stdout.contains("command line"), "{stdout}");
    assert!(absent.exists(), "a first run writes one");

    std::fs::write(&malformed, std::fs::read(&absent).expect("read")).expect("written");
    assert!(run(&malformed, "config").0, "mended");
}
