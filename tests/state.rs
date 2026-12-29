use std::sync::{Mutex, MutexGuard};

use shelfmpv::connect;
use shelfmpv::state::{Chosen, JellyfinServer, PlexAccount, PlexServer, State};

// std::env::set_var is process-wide: these tests serialise on ENV rather than race.
static ENV: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    ENV.lock().unwrap_or_else(|e| e.into_inner())
}

fn with_state_dir<T>(f: impl FnOnce(&std::path::Path) -> T) -> T {
    let _guard = lock();
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("nested").join("state.json");
    std::env::set_var("SHELFMPV_STATE", &path);
    std::env::set_var("SHELFMPV_CONFIG", dir.path().join("config.json"));
    let result = f(&path);
    std::env::remove_var("SHELFMPV_STATE");
    std::env::remove_var("SHELFMPV_CONFIG");
    result
}

fn update(edit: impl FnOnce(&mut State)) -> State {
    State::load().unwrap().update(edit).unwrap()
}

#[test]
fn a_first_run_writes_a_state_file_with_a_fresh_client_id() {
    with_state_dir(|path| {
        assert!(!path.exists());

        let state = State::load().expect("first load should create the state file");

        assert!(path.exists(), "the state should be written to disk");
        assert!(state.plex.token.is_none());
        assert!(state.plex.server_id.is_none());
        uuid::Uuid::parse_str(&state.client_id).expect("client_id should be a uuid");
    });
}

#[test]
fn the_client_id_survives_across_runs() {
    with_state_dir(|_| {
        let first = State::load().expect("first load");
        let second = State::load().expect("second load");
        assert_eq!(first.client_id, second.client_id);
    });
}

#[test]
fn saved_credentials_round_trip() {
    with_state_dir(|_| {
        let state = update(|state| {
            state.plex.token = Some("SECRET".into());
            state.plex.server_id = Some("server-1".into());
        });

        let reloaded = State::load().expect("reload");
        assert_eq!(reloaded.plex.token.as_deref(), Some("SECRET"));
        assert_eq!(reloaded.plex.server_id.as_deref(), Some("server-1"));
        assert_eq!(reloaded.client_id, state.client_id);
    });
}

#[test]
fn saving_replaces_the_file_without_changing_an_open_snapshot() {
    use std::io::Read;

    with_state_dir(|path| {
        let state = State::load().unwrap();
        let mut old = std::fs::File::open(path).unwrap();
        state.update(|state| state.choose_plex("next")).unwrap();

        let mut bytes = Vec::new();
        old.read_to_end(&mut bytes).unwrap();
        assert_eq!(
            serde_json::from_slice::<State>(&bytes).unwrap().server,
            None
        );
        assert_eq!(State::load().unwrap().server, Some(Chosen::Plex));
    });
}

#[cfg(unix)]
#[test]
fn saving_through_a_symlink_keeps_the_link() {
    with_state_dir(|path| {
        let state = State::load().unwrap();
        let target = path.with_file_name("target.json");
        std::fs::rename(path, &target).unwrap();
        std::os::unix::fs::symlink("target.json", path).unwrap();
        state.update(|state| state.choose_plex("next")).unwrap();
        assert!(path.is_symlink());
        assert_eq!(State::load().unwrap().server, Some(Chosen::Plex));
    });
}

#[cfg(unix)]
#[test]
fn the_state_file_is_not_world_readable() {
    use std::os::unix::fs::PermissionsExt;

    with_state_dir(|path| {
        State::load().expect("load");
        let mode = std::fs::metadata(path)
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "the file holds a Plex token");
    });
}

#[test]
fn a_corrupt_state_file_names_the_file_instead_of_being_silently_replaced() {
    with_state_dir(|path| {
        std::fs::create_dir_all(path.parent().unwrap()).expect("mkdir");
        std::fs::write(path, b"{not json").expect("write");

        let error = State::load().expect_err("corrupt state should not be swallowed");
        assert!(format!("{error:#}").contains("state.json"));
    });
}

#[test]
fn asking_for_a_token_before_signing_in_points_at_the_login_command() {
    let state = State {
        client_id: "id".into(),
        server: None,
        plex: PlexAccount {
            token: None,
            server_id: None,
            server_uri: None,
            server_token: None,
            ..PlexAccount::default()
        },
        jellyfin: Vec::new(),
    };

    let error = state.plex.token().expect_err("no token yet");
    assert!(format!("{error:#}").contains("shelfmpv login"));
}

#[test]
fn a_remembered_address_is_only_offered_with_its_token() {
    let mut state = State {
        client_id: "id".into(),
        server: None,
        plex: PlexAccount {
            token: None,
            server_id: None,
            server_uri: Some("http://server:32400".into()),
            server_token: None,
            ..PlexAccount::default()
        },
        jellyfin: Vec::new(),
    };
    assert!(
        state.plex.connection().is_none(),
        "an address without its token cannot be used"
    );

    state
        .plex
        .cache_connection("http://server:32400", "SERVER_TOKEN");

    assert_eq!(
        state.plex.connection(),
        Some(("http://server:32400", "SERVER_TOKEN"))
    );
}

#[test]
fn pointing_at_a_different_server_forgets_the_old_address() {
    let mut state = State {
        client_id: "id".into(),
        server: None,
        plex: PlexAccount {
            token: None,
            server_id: Some("first".into()),
            server_uri: Some("http://first:32400".into()),
            server_token: Some("FIRST_TOKEN".into()),
            ..PlexAccount::default()
        },
        jellyfin: Vec::new(),
    };

    state.choose_plex("second");

    assert_eq!(state.plex.server_id.as_deref(), Some("second"));
    assert!(
        state.plex.connection().is_none(),
        "the cached address belonged to the previous server"
    );
}

#[test]
fn reselecting_the_same_server_keeps_its_address() {
    let mut state = State {
        client_id: "id".into(),
        server: None,
        plex: PlexAccount {
            token: None,
            server_id: Some("first".into()),
            server_uri: Some("http://first:32400".into()),
            server_token: Some("FIRST_TOKEN".into()),
            ..PlexAccount::default()
        },
        jellyfin: Vec::new(),
    };

    state.choose_plex("first");

    assert_eq!(
        state.plex.connection(),
        Some(("http://first:32400", "FIRST_TOKEN")),
        "nothing changed, so the shortcut should survive"
    );
}

#[test]
fn simultaneous_first_runs_share_one_client_id() {
    with_state_dir(|_| {
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            let runs: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        State::load().unwrap().client_id
                    })
                })
                .collect();
            for run in runs {
                assert_eq!(run.join().unwrap(), State::load().unwrap().client_id);
            }
        });
    });
}

#[test]
fn a_pending_refresh_cannot_restore_an_account_after_logout() {
    with_state_dir(|_| {
        let started = update(|started| {
            started.plex.token = Some("old".into());
        });
        started.update(State::sign_out_of_plex).unwrap();
        connect::remember(&started, "http://old", "stale").unwrap();
        connect::remember_all(&started, vec![plex_server("stale")]).unwrap();
        assert_eq!(State::load().unwrap().plex, PlexAccount::default());
    });
}

#[test]
fn logout_wins_a_race_with_a_connection_refresh() {
    with_state_dir(|_| {
        let state = update(|current| {
            current.plex.token = Some("old".into());
            current.choose_plex("same-server");
        });
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                barrier.wait();
                connect::remember(&state, "http://old", "stale").unwrap();
            });
            barrier.wait();
            state.update(State::sign_out_of_plex).unwrap();
        });
        assert_eq!(State::load().unwrap().plex, PlexAccount::default());
    });
}

#[test]
fn an_old_account_cannot_overwrite_a_new_login_on_the_same_server() {
    with_state_dir(|_| {
        let old = update(|state| {
            state.choose_plex("same-server");
            state.plex.token = Some("old".into());
        });
        let new = old
            .update(|state| state.plex.token = Some("new".into()))
            .unwrap();
        connect::remember(&old, "http://old", "stale").unwrap();
        assert!(old.update(|state| state.choose_plex("elsewhere")).is_err());
        assert_eq!(State::load().unwrap(), new);
    });
}

#[test]
fn concurrent_edits_do_not_lose_each_other() {
    with_state_dir(|_| {
        let state = State::load().unwrap();
        let barrier = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    barrier.wait();
                    state
                        .update(|current| current.plex.server_uri.get_or_insert_default().push('x'))
                        .unwrap();
                });
            }
        });
        assert_eq!(
            State::load().unwrap().plex.server_uri.as_deref(),
            Some("xxxx")
        );
    });
}

#[test]
fn a_refreshed_address_is_written_down() {
    with_state_dir(|_| {
        let started_with = update(|started_with| {
            started_with.plex.token = Some("ACCOUNT".into());
            started_with.choose_plex("server-id");
        });

        connect::remember(&started_with, "http://new", "SERVER").expect("remembers");

        let reloaded = State::load().expect("reloads");
        assert_eq!(reloaded.plex.connection(), Some(("http://new", "SERVER")));
        assert_eq!(reloaded.plex.token.as_deref(), Some("ACCOUNT"));
    });
}

#[test]
fn a_refresh_that_finishes_after_a_server_switch_is_dropped() {
    with_state_dir(|_| {
        let started_with = update(|started_with| {
            started_with.choose_plex("old-server");
        });

        update(|switched| {
            switched.choose_plex("new-server");
            switched.plex.cache_connection("http://chosen", "CHOSEN");
        });

        connect::remember(&started_with, "http://stale", "STALE").expect("no-op");

        let reloaded = State::load().expect("reloads");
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
    with_state_dir(|path| {
        let state = update(|state| {
            state.choose_plex("server-id");
            state.plex.cache_connection("http://same", "SERVER");
        });

        let untouched = std::fs::metadata(path)
            .expect("stat")
            .modified()
            .expect("mtime");
        std::thread::sleep(std::time::Duration::from_millis(20));

        connect::remember(&state, "http://same", "SERVER").expect("no-op");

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

fn plex_server(id: &str) -> PlexServer {
    PlexServer {
        id: id.into(),
        name: id.into(),
        owned: true,
        connection: None,
    }
}

#[test]
fn a_state_file_from_before_all_servers_loads_and_gains_no_keys() {
    let old = serde_json::json!({
        "client_id": "id",
        "server": { "kind": "plex" },
        "plex": {
            "token": "ACCOUNT",
            "server_id": "server-1",
            "server_uri": "http://server:32400",
            "server_token": "SERVER",
        },
    });

    let state: State = serde_json::from_value(old.clone()).expect("loads");

    assert!(!state.plex.all_servers);
    assert_eq!(serde_json::to_value(&state).unwrap(), old);
}

#[test]
fn choosing_one_server_leaves_all_servers_but_still_knows_them() {
    with_state_dir(|_| {
        let state = update(|state| state.plex.all_servers = true);
        connect::remember_all(&state, vec![plex_server("a"), plex_server("b")]).unwrap();
        update(|state| state.choose_plex("b"));

        let plex = State::load().unwrap().plex;
        assert!(!plex.all_servers);
        assert_eq!(plex.servers, [plex_server("a"), plex_server("b")]);
    });
}

#[test]
fn a_stale_switch_cannot_undo_a_newer_choice_of_all_servers() {
    with_state_dir(|_| {
        let stale = update(|state| state.choose_plex("a"));
        let all = update(|state| state.plex.all_servers = true);

        assert!(stale.update(|state| state.choose_plex("b")).is_err());
        assert_eq!(State::load().unwrap(), all);
    });
}

#[test]
fn a_state_that_was_never_signed_in_chooses_nothing() {
    let state: State = serde_json::from_value(serde_json::json!({ "client_id": "id" }))
        .expect("the barest state loads");

    assert_eq!(state.server, None);
    assert_eq!(state.plex, PlexAccount::default());
}

#[test]
fn a_jellyfin_server_is_kept_beside_the_plex_account() {
    with_state_dir(|_| {
        let state = update(|state| {
            state.plex.token = Some("ACCOUNT".into());
            state.jellyfin.push(JellyfinServer {
                id: "f00d".into(),
                name: "home".into(),
                base: "https://jellyfin.example".into(),
                user_id: "u1".into(),
                token: "JF".into(),
            });
            state.server = Some(Chosen::Jellyfin("f00d".into()));
        });

        let reloaded = State::load().expect("reload");
        assert_eq!(reloaded.server, Some(Chosen::Jellyfin("f00d".into())));
        assert_eq!(reloaded.jellyfin, state.jellyfin);
        assert_eq!(reloaded.plex.token.as_deref(), Some("ACCOUNT"));
    });
}

#[test]
fn signing_out_of_plex_leaves_a_jellyfin_choice_alone() {
    let mut state: State =
        serde_json::from_value(serde_json::json!({ "client_id": "id" })).expect("loads");
    state.plex.token = Some("ACCOUNT".into());
    state.server = Some(Chosen::Jellyfin("f00d".into()));

    state.sign_out_of_plex();

    assert_eq!(state.plex, PlexAccount::default());
    assert_eq!(state.server, Some(Chosen::Jellyfin("f00d".into())));
}
