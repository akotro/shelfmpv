use ratatui::layout::{Margin, Position};
use ratatui::widgets::ListState;

use super::*;

/// The popup that asks which version to play. A refresh behind it leaves it as it was.
pub struct Versions {
    /// Each with the version it stands for as `Item::version`.
    pub lines: Vec<Version>,
    pub state: ListState,
    /// The playlist it was picked from.
    playlist: Option<String>,
}

pub struct Version {
    pub item: Item,
    /// Its server, if there are several, and its library, if known.
    pub place: Vec<String>,
}

impl App {
    /// Plays the item under the cursor, or asks which version of it.
    pub(super) fn play(&mut self) {
        let Some(screen) = self.stack.last() else {
            return;
        };
        let Some(Row::Item(item)) = screen.selected() else {
            return;
        };
        let item = item.clone();
        let playlist = match &screen.source {
            Source::Playlist(id) => Some(id.clone()),
            _ => None,
        };
        let mut lines = self.versions_of(&item);
        if lines.len() < 2 {
            // The listing can leave out a file that the details have.
            let known = lines.pop().map(|version| version.item);
            let known = known.filter(|_| item.media.is_empty() && !item.files_unknown);
            return self.play_item(&known.unwrap_or(item), playlist);
        }
        self.versions = Some(Versions {
            lines,
            state: ListState::default().with_selected(Some(0)),
            playlist,
        });
    }

    /// Copy by copy in the order of the row, the tallest version first. On Plex the first of
    /// all is what plays if nobody is asked. Jellyfin may choose another.
    fn versions_of(&mut self, item: &Item) -> Vec<Version> {
        if item.is_session() {
            return Vec::new();
        }
        let mut copies = vec![item.clone()];
        for key in &item.copies {
            // Two lists of one server can both hold the same copy.
            if !copies.iter().any(|copy| copy.is(key)) {
                copies.extend(self.kept(key).cloned());
            }
        }
        let mut versions = Vec::new();
        for mut copy in copies {
            let detail = copy.key().and_then(|key| self.details.get(&key));
            if let Some(Detail { item: whole, .. }) = detail {
                if !whole.media.is_empty() {
                    copy.media = whole.media.clone();
                }
                copy.library = copy.library.or_else(|| whole.library.clone());
            }
            let server = self.name_among_several(copy.server).map(String::from);
            let place: Vec<_> = server.into_iter().chain(self.library_of(&copy)).collect();
            // Of several as tall as each other, `best_media_index` takes the last.
            let mut tallest: Vec<usize> = (0..copy.media.len()).rev().collect();
            tallest.sort_by_key(|at| std::cmp::Reverse(copy.media[*at].height));
            versions.extend(tallest.into_iter().map(|at| Version {
                item: Item {
                    version: Some(at),
                    ..copy.clone()
                },
                place: place.clone(),
            }));
        }
        versions
    }

    fn library_of(&self, item: &Item) -> Option<String> {
        let libraries = &self.servers.get(item.server.0)?.home.libraries;
        let library = (libraries.iter()).find(|known| Some(&known.id) == item.library.as_ref())?;
        Some(library.title.clone())
    }

    pub(super) fn play_version(&mut self) {
        let Some(versions) = self.versions.take() else {
            return;
        };
        let chosen = versions.state.selected().unwrap_or(0);
        self.play_item(&versions.lines[chosen].item, versions.playlist);
    }

    pub(super) fn move_version(&mut self, delta: isize) {
        if let Some(versions) = &mut self.versions {
            let from = versions.state.selected().unwrap_or(0);
            let last = versions.lines.len() - 1;
            let to = from.saturating_add_signed(delta).min(last);
            versions.state.select(Some(to));
        }
    }

    pub(super) fn on_version_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => self.quit = true,
            KeyCode::Char('j') | KeyCode::Down => self.move_version(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_version(-1),
            KeyCode::Enter => self.play_version(),
            KeyCode::Esc | KeyCode::Char('h' | 'q') => self.versions = None,
            _ => {}
        }
    }

    pub(super) fn click_version(&mut self, at: Position) {
        let popup = self.hits.versions;
        let Some(versions) = self.versions.as_mut().filter(|_| popup.contains(at)) else {
            self.versions = None;
            return;
        };
        let inside = popup.inner(Margin::new(1, 1));
        if !inside.contains(at) {
            return;
        }
        let line = versions.state.offset() + usize::from(at.y - inside.y);
        if versions.state.selected() == Some(line) {
            self.play_version();
        } else if line < versions.lines.len() {
            versions.state.select(Some(line));
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::all::tests::home_settles;
    use super::super::fixtures::*;
    use super::super::search::tests::{answer, asking, select};
    use super::*;
    use serde_json::{json, Value};
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use wiremock::matchers::{body_partial_json, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// A film whose files have these heights. Of the audio tracks of each the last is selected,
    /// and the file at place `n` has `n + 1` of them.
    fn film(id: &str, library: i64, heights: &[i64], streams: bool) -> Value {
        let media = heights.iter().enumerate().map(|(at, height)| {
            let audio = (0..=at).map(
                |n| json!({ "streamType": 2, "id": format!("{id}{at}{n}"), "selected": n == at }),
            );
            let audio: Vec<_> = audio.filter(|_| streams).collect();
            json!({ "width": height * 2, "height": height, "Part": [{
                "id": format!("{id}{at}"), "key": format!("/parts/{id}{at}"), "Stream": audio }] })
        });
        json!({ "type": "movie", "title": "Solaris", "ratingKey": id, "guid": "plex://movie/s",
            "key": format!("/library/metadata/{id}"), "librarySectionID": library,
            "viewOffset": 1000, "duration": 10_000, "Media": media.collect::<Vec<_>>() })
    }

    fn listing(items: &[Value]) -> String {
        json!({ "MediaContainer": { "size": items.len(), "Metadata": items } }).to_string()
    }

    /// Film 1 in its first library, and film 2 in the second if it has files.
    async fn holding(files: [&[i64]; 2]) -> MockServer {
        let mock = MockServer::start().await;
        let libraries = json!({ "MediaContainer": { "Directory": [
            { "key": "1", "title": "Films", "type": "movie" },
            { "key": "2", "title": "Remuxes", "type": "movie" }] } });
        answer(&mock, "/library/sections/all", &libraries.to_string()).await;
        let mut films = Vec::new();
        for (at, heights) in files.into_iter().enumerate() {
            let (id, library) = (format!("{}", at + 1), at as i64 + 1);
            let mut listed = film(&id, library, heights, false);
            // As Plex says it when a library is listed.
            listed.as_object_mut().unwrap().remove("librarySectionID");
            let listed: Vec<_> = (!heights.is_empty())
                .then_some(listed)
                .into_iter()
                .collect();
            let all = json!({ "MediaContainer": { "librarySectionID": library,
                "size": listed.len(), "Metadata": listed } });
            let list = format!("/library/sections/{library}/all");
            answer(&mock, &list, &all.to_string()).await;
            let whole = listing(&[film(&id, library, heights, true)]);
            answer(&mock, &format!("/library/metadata/{id}"), &whole).await;
            if !heights.is_empty() {
                films.push(film(&id, library, heights, false));
            }
        }
        answer(&mock, "/hubs/continueWatching", &listing(&films)).await;
        let hub = json!({ "MediaContainer": { "Hub": [{ "title": "Movies", "Metadata": films }] }});
        answer(&mock, "/hubs/search", &hub.to_string()).await;
        mock
    }

    fn offered(app: &App) -> Vec<String> {
        let lines = app.versions.iter().flat_map(|versions| &versions.lines);
        lines
            .map(|line| {
                let height = line.item.best_media().and_then(|media| media.height);
                format!("{} {}", line.place.join(" "), height.unwrap_or(0))
            })
            .collect()
    }

    /// A player that does nothing. What it is told goes through the socket, see `Player`.
    fn with_player(app: &mut App) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("a directory");
        let script = dir.path().join("mpv");
        let args = dir.path().join("args").display().to_string();
        let body = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > {args}.new\nmv {args}.new {args}\nexec sleep 60\n"
        );
        std::fs::write(&script, body).expect("a script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        app.how.mpv.binary = script.display().to_string();
        dir
    }

    #[derive(Default)]
    struct Played {
        args: Vec<String>,
        files: Vec<String>,
    }

    /// Answers the player's socket until it was handed this many files.
    async fn played(dir: &tempfile::TempDir, count: usize) -> Played {
        let answering = async {
            let args = dir.path().join("args");
            while !args.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            let mut played = Played::default();
            let told = std::fs::read_to_string(&args).expect("arguments");
            std::fs::remove_file(&args).expect("removed for the next one");
            played.args = told.lines().map(String::from).collect();
            let socket = (played.args.iter())
                .find_map(|arg| arg.strip_prefix("--input-ipc-server="))
                .expect("a socket");
            let listener = tokio::net::UnixListener::bind(socket).expect("bound");
            let (stream, _) = listener.accept().await.expect("connected");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            while played.files.len() < count {
                let line = lines.next_line().await.expect("read").expect("a line");
                let asked: Value = serde_json::from_str(&line).expect("json");
                if asked["command"][0] != "loadfile" {
                    continue;
                }
                let url = asked["command"][1].as_str().expect("a url");
                played.files.push(url.into());
                let id = played.files.len();
                let reply = json!({ "request_id": asked["request_id"], "error": "success",
                    "data": { "playlist_entry_id": id } });
                let began = json!({ "event": "start-file", "playlist_entry_id": 1 });
                let mut said = format!("{reply}\n");
                if id == 1 {
                    said += &format!("{began}\n");
                }
                writer.write_all(said.as_bytes()).await.expect("answered");
            }
            // Dropping the socket would end the playback.
            std::mem::forget((lines, writer));
            played
        };
        (tokio::time::timeout(std::time::Duration::from_secs(5), answering).await)
            .expect("the player is handed its files")
    }

    #[tokio::test]
    async fn a_folded_row_offers_every_file_of_every_copy_starting_with_what_plays_today() {
        let first = holding([&[1080, 2160, 720], &[480]]).await;
        let second = holding([&[], &[800, 1600]]).await;
        let (mut app, mut rx) = asking(&[("a", &first), ("b", &second)]).await;
        let expected = [
            "name-a Films 2160",
            "name-a Films 1080",
            "name-a Films 720",
            "name-a Remuxes 480",
            "name-b Remuxes 1600",
            "name-b Remuxes 800",
        ];
        press(&mut app, KeyCode::Enter);
        assert_eq!(offered(&app), expected, "on home");
        press(&mut app, KeyCode::Esc);

        select(&mut app, "[All Movies]");
        press(&mut app, KeyCode::Enter);
        home_settles(&mut app, &mut rx).await;
        press(&mut app, KeyCode::Enter);
        assert_eq!(offered(&app), expected, "in a merged list");
        press(&mut app, KeyCode::Esc);

        press(&mut app, KeyCode::Char('f'));
        type_in(&mut app, "sol");
        press(&mut app, KeyCode::Enter);
        home_settles(&mut app, &mut rx).await;
        press(&mut app, KeyCode::Enter);
        assert_eq!(offered(&app), expected, "in a search");

        let Some(Row::Item(item)) = app.screen().and_then(Screen::selected) else {
            panic!("a film");
        };
        let first = app.versions.as_ref().unwrap().lines[0].item.version;
        assert_eq!(first, item.best_media_index());
    }

    #[tokio::test]
    async fn the_file_that_was_chosen_plays_from_its_server_and_a_change_of_quality_keeps_it() {
        let first = holding([&[1080], &[]]).await;
        let second = holding([&[2160, 1080], &[]]).await;
        for (priority, streams, named) in [(3, false, true), (2, false, false), (1, true, false)] {
            let mut listed = film("1", 1, &[2160, 1080], streams);
            if !named {
                let part = &mut listed["Media"][1]["Part"][0];
                part.as_object_mut().unwrap().remove("id");
            }
            let films = listing(&[listed]);
            Mock::given(path("/hubs/continueWatching"))
                .respond_with(ResponseTemplate::new(200).set_body_string(films))
                .with_priority(priority)
                .mount(&second)
                .await;
            let (mut app, mut rx) = asking(&[("a", &first), ("b", &second)]).await;
            let dir = with_player(&mut app);
            press(&mut app, KeyCode::Enter);
            let expected = [
                "name-a Films 1080",
                "name-b Films 2160",
                "name-b Films 1080",
            ];
            assert_eq!(offered(&app), expected);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Enter);
            assert!(app.versions.is_none());

            let start = played(&dir, 1).await;
            assert_eq!(start.files, [format!("{}/parts/11", second.uri())]);
            assert!(start.args.contains(&"--aid=2".to_string()), "its own");
            assert!(start.args.contains(&"--start=1".to_string()));
            settle(&mut app, &mut rx, "the start", |app| app.playing.is_some()).await;
            let reached = app.playing.as_ref().map(|playing| playing.position_ms);
            assert_eq!(reached, Some(1000), "before the player says so");

            press(&mut app, KeyCode::Char('Q'));
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Enter);
            settle(&mut app, &mut rx, "the restart", |app| app.pending == 0).await;
            let again = played(&dir, 1).await;
            assert!(again.args.contains(&"--start=1".to_string()));
            assert!(again.files[0].starts_with(&second.uri()));
            assert!(
                again.files[0].contains("&mediaIndex=1&"),
                "{:?}",
                again.files
            );
            app.stop_player();
        }
        let asked = second.received_requests().await.expect("recorded");
        let verdicts = asked
            .iter()
            .filter(|one| one.url.path().ends_with("/decision"));
        let query = |url: &wiremock::http::Url| url.query().unwrap_or_default().to_string();
        let verdicts: Vec<String> = verdicts.map(|one| query(&one.url)).collect();
        assert_eq!(verdicts.len(), 6);
        assert!(verdicts.iter().all(|query| query.contains("mediaIndex=1&")));
    }

    #[tokio::test]
    async fn what_follows_is_from_the_same_playlist_or_show_and_plays_its_tallest() {
        let mock = MockServer::start().await;
        let episode = |id: &str| {
            let mut episode = film(id, 1, &[2160, 1080], true);
            episode["type"] = json!("episode");
            episode["grandparentRatingKey"] = json!("9");
            episode
        };
        let queue = listing(&[episode("1"), episode("2")]);
        let show = "server://test-machine/com.plexapp.plugins.library/library/metadata/9";
        for (key, value) in [("playlistID", "7"), ("uri", show)] {
            Mock::given(method("POST"))
                .and(path("/playQueues"))
                .and(query_param(key, value))
                .respond_with(ResponseTemplate::new(200).set_body_string(&queue))
                .expect(1)
                .mount(&mock)
                .await;
        }
        for source in [Source::Playlist("7".into()), Source::Children("8".into())] {
            let (mut app, _rx) = app_against(&mock);
            let dir = with_player(&mut app);
            app.handle(Msg::Loaded(Box::new(Load::Screen {
                title: "List".into(),
                source,
                page: page(&queue),
            })));
            press(&mut app, KeyCode::Enter);
            press(&mut app, KeyCode::Char('j'));
            press(&mut app, KeyCode::Enter);
            let files = ["/parts/11", "/parts/20"].map(|part| format!("{}{part}", mock.uri()));
            assert_eq!(played(&dir, 2).await.files, files);
        }
    }

    #[tokio::test]
    async fn jellyfin_offers_what_the_details_brought_and_is_held_to_the_choice() {
        let mock = MockServer::start().await;
        let source = |id: &str, height: i64| {
            json!({ "Id": id, "SupportsDirectPlay": true, "MediaStreams": [
                { "Type": "Video", "Index": 0, "Width": height * 2, "Height": height }] })
        };
        let whole = json!({ "Id": "m", "Type": "Movie", "Name": "Solaris",
            "MediaSources": [source("big", 2160), source("small", 1080)] });
        answer(&mock, "/Items/m", &whole.to_string()).await;
        let small = json!({ "PlaySessionId": "s", "MediaSources": [source("small", 1080)] });
        Mock::given(path("/Items/m/PlaybackInfo"))
            .and(body_partial_json(json!({ "MediaSourceId": "small" })))
            .respond_with(ResponseTemplate::new(200).set_body_json(small))
            .expect(2)
            .mount(&mock)
            .await;
        let (mut app, mut rx) = test_app();
        app.handle(switched_to_jellyfin("jf", "jf-1", &mock.uri()));
        home_settles(&mut app, &mut rx).await;
        let dir = with_player(&mut app);
        let film = Item {
            id: Some("m".into()),
            kind: Some("movie".into()),
            files_unknown: true,
            ..Item::default()
        };
        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: "Films".into(),
            source: Source::Section("1".into()),
            page: PageItems {
                items: vec![film],
                ..PageItems::default()
            },
        })));
        press(&mut app, KeyCode::Enter);
        assert!(app.versions.is_none(), "nothing is known of its files yet");
        app.stop_player();

        let key = Key::on_first("m");
        settle(&mut app, &mut rx, "the details", |app| {
            app.details.get(&key).is_some()
        })
        .await;
        press(&mut app, KeyCode::Enter);
        let backend = ratatui::backend::TestBackend::new(80, 24);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| crate::ui::draw::draw(frame, &mut app))
            .unwrap();
        let drawn = terminal.backend().to_string();
        for line in ["▌    • 4320x2160 ", "     • 2160x1080 "] {
            assert!(drawn.contains(line), "{drawn}");
        }
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        let file = format!(
            "{}/Videos/m/stream?static=true&MediaSourceId=small",
            mock.uri()
        );
        assert_eq!(played(&dir, 1).await.files, [file.as_str()]);
        settle(&mut app, &mut rx, "the start", |app| app.playing.is_some()).await;

        press(&mut app, KeyCode::Char('Q'));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        settle(&mut app, &mut rx, "the restart", |app| app.pending == 0).await;
        assert_eq!(played(&dir, 1).await.files, [file]);
    }

    fn showing(items: &[Value], source: Source) -> (App, mpsc::Receiver<Msg>) {
        let (mut app, rx) = test_app();
        app.how.mpv.binary = "shelfmpv-no-such-player".into();
        app.handle(Msg::Loaded(Box::new(Load::Screen {
            title: "Films".into(),
            source,
            page: page(&listing(items)),
        })));
        (app, rx)
    }

    #[tokio::test]
    async fn closing_plays_nothing_and_the_other_keys_do_nothing() {
        let films = [
            film("1", 1, &[480], true),
            film("2", 1, &[2160, 1080], true),
        ];
        let (mut app, _rx) = showing(&films, Source::Section("1".into()));
        press(&mut app, KeyCode::Down);
        for close in [KeyCode::Esc, KeyCode::Char('h'), KeyCode::Char('q')] {
            press(&mut app, KeyCode::Enter);
            for other in ['?', 'L', '/', 'l', 'w', 'Q'] {
                press(&mut app, KeyCode::Char(other));
            }
            assert_eq!(offered(&app).len(), 2);
            press(&mut app, close);
            assert!(app.versions.is_none() && app.player.is_none() && !app.quit);
            assert_eq!(app.stack.len(), 1);
            assert_eq!(app.stack[0].state.selected(), Some(1));
        }
        press(&mut app, KeyCode::Enter);
        app.handle(switched_to("spare", "server-2", "http://spare:32400"));
        assert!(app.versions.is_none(), "it was about the other server");
    }

    #[tokio::test]
    async fn a_file_that_only_the_details_have_plays() {
        let whole = film("1", 1, &[1080], true);
        let mut listed = whole.clone();
        listed.as_object_mut().unwrap().remove("Media");
        let (mut app, _rx) = showing(&[listed], Source::Section("1".into()));
        press(&mut app, KeyCode::Enter);
        assert!(app.player.is_none(), "not known yet");
        let detail = Detail {
            item: page(&listing(&[whole])).items.remove(0),
            ..Detail::default()
        };
        app.details.insert(Key::on_first("1"), detail);
        press(&mut app, KeyCode::Enter);
        assert!(app.versions.is_none() && app.player.is_some());
    }

    #[tokio::test]
    async fn only_a_choice_is_asked_about_and_never_a_session_or_a_controller() {
        let two = film("1", 1, &[2160, 1080], true);
        let mut session = two.clone();
        session["Player"] = json!({ "state": "playing" });
        let section = || Source::Section("1".into());
        let remote = |nav| Msg::Cast(cast::Remote::Navigate(nav));
        for (item, source, msg) in [
            (film("1", 1, &[1080], true), section(), None),
            (session, Source::Sessions, None),
            (two.clone(), section(), Some(remote(cast::Nav::Select))),
            (two.clone(), section(), Some(remote(cast::Nav::Right))),
        ] {
            let (mut app, _rx) = showing(&[item], source);
            let enter = Msg::Input(Event::Key(KeyCode::Enter.into()));
            app.handle(msg.unwrap_or(enter));
            assert!(app.versions.is_none());
            assert!(app.player.is_some(), "it plays at once");
        }

        let (mut app, _rx) = showing(&[two], section());
        press(&mut app, KeyCode::Enter);
        app.handle(remote(cast::Nav::Down));
        app.handle(remote(cast::Nav::Right));
        let open = app.versions.as_ref().expect("still open, as for the key");
        assert_eq!(open.state.selected(), Some(1));
        app.handle(remote(cast::Nav::Select));
        assert!(app.versions.is_none() && app.player.is_some());
    }

    #[tokio::test]
    async fn a_library_that_only_the_details_name_is_shown() {
        let whole = film("1", 1, &[2160, 1080], true);
        let mut listed = whole.clone();
        listed.as_object_mut().unwrap().remove("librarySectionID");
        let (mut app, _rx) = showing(&[listed], Source::Home);
        app.servers[0].home.libraries = vec![Section {
            id: "1".into(),
            title: "Films".into(),
            ..Section::default()
        }];
        let detail = Detail {
            item: page(&listing(&[whole])).items.remove(0),
            ..Detail::default()
        };
        app.details.insert(Key::on_first("1"), detail);
        press(&mut app, KeyCode::Enter);
        assert_eq!(offered(&app), ["Films 2160", "Films 1080"]);
    }
}
