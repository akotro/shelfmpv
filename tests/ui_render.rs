//! Rendering tests: drive the real widgets into an in-memory terminal and read back
//! what the user would actually see.

use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::Terminal;
use tokio::sync::mpsc;

use image::{DynamicImage, Rgb, RgbImage};
use shelfmpv::app::App;
use shelfmpv::event::{Load, Msg, Playback, Source};
use shelfmpv::logging::Record;
use shelfmpv::media::PageItems;
use shelfmpv::playback::Kind;
use shelfmpv::plex::{Http, Server};
use shelfmpv::screen::{Prompt, PromptKind};
use shelfmpv::ui::draw;
use shelfmpv::ui::poster::Posters;
use tracing::Level;

fn started(title: &str) -> Msg {
    Msg::Playback(Playback::Started {
        title: title.into(),
        id: "1".into(),
        key: "/library/metadata/1".into(),
        kind: Kind::Video,
        duration_ms: 0,
        queued: None,
    })
}

fn page(json: &str) -> PageItems {
    shelfmpv::plex::page(json).expect("fixture should parse")
}

fn empty() -> PageItems {
    page(r#"{"MediaContainer":{}}"#)
}

fn test_app() -> (App, mpsc::Receiver<Msg>) {
    let (tx, rx) = mpsc::channel(16);
    let server = Server::new(
        Http::new("test-client").expect("client builds"),
        "http://server:32400".into(),
        "token".into(),
        Some("test-machine".into()),
    );
    (App::new(server.into(), tx), rx)
}

fn render(app: &mut App, width: u16, height: u16) -> Vec<String> {
    let mut terminal =
        Terminal::new(TestBackend::new(width, height)).expect("test terminal builds");
    terminal
        .draw(|frame| draw::draw(frame, app))
        .expect("draw succeeds");

    let buffer = terminal.backend().buffer().clone();
    let area = *buffer.area();
    (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect()
}

/// Just the right-hand pane, at a width where nothing wraps.
fn detail_pane(app: &mut App) -> String {
    render(app, 160, 14)
        .iter()
        .map(|line| line.chars().skip(96).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A vertical gradient. Half blocks collapse a cell whose two halves match into a
/// coloured space, so the picture has to vary down the rows for the paint to show up as
/// block characters.
fn swatch() -> DynamicImage {
    DynamicImage::ImageRgb8(RgbImage::from_fn(40, 60, |_, y| {
        Rgb([200, (y * 4) as u8, 40])
    }))
}

fn press(app: &mut App, code: KeyCode) {
    app.handle(Msg::Input(Event::Key(KeyEvent::new(
        code,
        KeyModifiers::NONE,
    ))));
}

fn fill_home(app: &mut App) {
    for load in home_loads() {
        app.handle(Msg::Loaded(Box::new(load)));
    }
}

/// Home's three rows arrive separately now, so a test that wants a full home
/// screen has to hand over all three.
fn home_loads() -> [Load; 3] {
    [
        Load::ContinueWatching(page(
            r#"{"MediaContainer":{"Metadata":[
                {"type":"episode","title":"Junk Jungle","ratingKey":"1",
                 "grandparentTitle":"Ghost in the Shell","parentIndex":1,"index":3,
                 "duration":1000,"viewOffset":800,
                 "summary":"Kusanagi and Togusa take their suspect into custody.",
                 "Media":[{"width":1920,"height":1080,"videoCodec":"h264","audioCodec":"eac3"}]}
            ]}}"#,
        )),
        Load::Promoted(
            shelfmpv::plex::shelves(
                r#"{"MediaContainer":{"Hub":[
                {"title":"Continue Watching","hubIdentifier":"home.continue",
                 "context":"hub.home.continue","size":0},
                {"title":"Recently Added","hubIdentifier":"movie.recentlyadded.1",
                 "context":"hub.movie.recentlyadded",
                 "key":"/library/sections/1/all?sort=addedAt:desc",
                 "Metadata":[{"type":"movie","title":"The Last Duel","year":2021,"ratingKey":"2"}]}
            ]}}"#,
            )
            .expect("fixture should parse"),
        ),
        Load::Libraries(
            shelfmpv::plex::sections(
                r#"{"MediaContainer":{"Directory":[
                {"key":"1","title":"Movies","type":"movie"},
                {"key":"2","title":"TV Shows","type":"show"}
            ]}}"#,
            )
            .expect("fixture should parse"),
        ),
    ]
}

#[tokio::test]
async fn the_home_screen_leads_with_continue_watching() {
    let (mut app, _rx) = test_app();
    fill_home(&mut app);

    let screen = render(&mut app, 100, 12);

    assert!(screen[0].contains("shelfmpv"), "{:?}", screen[0]);
    // The way in to what is playing, always the first row and never a surprise.
    assert!(screen[1].contains("NOW PLAYING"), "{:?}", screen[1]);
    assert!(screen[2].contains("CONTINUE WATCHING"), "{:?}", screen[2]);
    assert!(
        screen[3].contains("80% Ghost in the Shell - S01E03 - Junk Jungle"),
        "{:?}",
        screen[3]
    );
    assert!(screen[4].contains("RECENTLY ADDED"), "{:?}", screen[4]);
    assert!(
        screen[5].contains("The Last Duel (2021)"),
        "{:?}",
        screen[5]
    );
    assert!(screen[6].contains("LIBRARIES"), "{:?}", screen[6]);
    assert!(screen[7].contains("Movies  (movie)"), "{:?}", screen[7]);
}

#[tokio::test]
async fn the_detail_pane_describes_the_selected_item() {
    let (mut app, _rx) = test_app();
    fill_home(&mut app);

    let detail = detail_pane(&mut app);

    assert!(
        detail.contains("Ghost in the Shell \u{b7} S01E03"),
        "{detail}"
    );
    assert!(detail.contains("Junk Jungle"), "{detail}");
    assert!(detail.contains("episode"), "{detail}");
    assert!(
        detail.contains("\u{2501}"),
        "a part-watched item gets a progress bar: {detail}"
    );
    assert!(
        detail.contains("Kusanagi and Togusa take their suspect into custody."),
        "{detail}"
    );
    assert!(detail.contains("1920x1080  h264  eac3"), "{detail}");
}

#[tokio::test]
async fn the_detail_pane_is_blank_for_a_library_row() {
    let (mut app, _rx) = test_app();
    fill_home(&mut app);

    assert!(detail_pane(&mut app).contains("Junk Jungle"));

    // The last row is a library, which has nothing to describe.
    press(&mut app, KeyCode::Char('G'));
    assert!(!detail_pane(&mut app).contains("Junk"));
}

#[tokio::test]
async fn the_breadcrumb_tracks_the_navigation_stack() {
    let (mut app, _rx) = test_app();
    fill_home(&mut app);
    app.handle(Msg::Loaded(Box::new(Load::Screen {
        title: "TV Shows".into(),
        source: Source::Section("2".into()),
        page: empty(),
    })));
    app.handle(Msg::Loaded(Box::new(Load::Screen {
        title: "Andor".into(),
        source: Source::Children("10135".into()),
        page: page(r#"{"MediaContainer":{"Metadata":[{"type":"season","title":"Season 1"}]}}"#),
    })));

    let screen = render(&mut app, 100, 8);
    assert!(
        screen[0].contains("shelfmpv › TV Shows › Andor"),
        "{:?}",
        screen[0]
    );
}

#[tokio::test]
async fn watch_state_markers_distinguish_seen_partial_and_unseen() {
    let (mut app, _rx) = test_app();
    app.handle(Msg::Loaded(Box::new(Load::Screen {
        title: "Andor".into(),
        source: Source::Children("10135".into()),
        page: page(
            r#"{"MediaContainer":{"Metadata":[
                {"type":"episode","title":"Seen","viewCount":1,"index":1,"parentIndex":1,
                 "grandparentTitle":"Andor"},
                {"type":"episode","title":"Partial","duration":1000,"viewOffset":250,
                 "index":2,"parentIndex":1,"grandparentTitle":"Andor"},
                {"type":"episode","title":"Fresh","index":3,"parentIndex":1,
                 "grandparentTitle":"Andor"}
            ]}}"#,
        ),
    })));

    let screen = render(&mut app, 100, 8);
    assert!(
        screen[1].contains("✓ Andor - S01E01 - Seen"),
        "{:?}",
        screen[1]
    );
    assert!(
        screen[2].contains("25% Andor - S01E02 - Partial"),
        "{:?}",
        screen[2]
    );
    assert!(
        screen[3].contains("• Andor - S01E03 - Fresh"),
        "{:?}",
        screen[3]
    );
}

#[tokio::test]
async fn the_status_bar_shows_hints_when_idle() {
    let (mut app, _rx) = test_app();
    fill_home(&mut app);

    // Wide enough for the whole bar, so the assertion covers all of it rather than
    // whatever happens to survive truncation.
    let screen = render(&mut app, 120, 8);
    assert_eq!(
        screen[7],
        " j/k move  enter play  esc back  / filter  f search  s/F/i refine  tab server  Q quality  ? keys  q quit"
    );
}

/// The bar is clipped from the right by whatever draws it, so on a narrow window the way
/// to the full list is exactly what used to disappear.
#[tokio::test]
async fn a_narrow_window_still_says_which_key_lists_the_rest() {
    let (mut app, _rx) = test_app();
    fill_home(&mut app);

    for width in [40, 60, 80] {
        let screen = render(&mut app, width, 8);
        let bar = &screen[7];
        assert!(bar.ends_with("? keys"), "at {width} columns: {bar:?}");
        assert!(
            bar.chars().count() <= usize::from(width),
            "at {width} columns: {bar:?}"
        );
    }
}

#[tokio::test]
async fn the_status_bar_shows_the_position_while_mpv_plays() {
    let (mut app, _rx) = test_app();
    fill_home(&mut app);
    app.handle(started("Stalker (1979)"));
    app.handle(Msg::Playback(Playback::Progress {
        position_ms: 3_723_000,
        duration_ms: 9_660_000,
        paused: false,
    }));

    let screen = render(&mut app, 100, 8);
    let (transport, bar) = (screen[6].clone(), screen[7].clone());

    assert!(
        transport.starts_with(" \u{25b6} Stalker (1979)"),
        "{transport:?}"
    );
    assert!(transport.contains("1:02:03 / 2:41:00"), "{transport:?}");
    assert!(
        bar.starts_with(" \u{2501}"),
        "the bar fills from the left: {bar:?}"
    );
    assert!(
        bar.contains("\u{2500}"),
        "and is not full at a third of the way in: {bar:?}"
    );
}

#[tokio::test]
async fn a_paused_player_looks_different_from_a_playing_one() {
    let (mut app, _rx) = test_app();
    fill_home(&mut app);
    app.handle(started("Stalker"));
    app.handle(Msg::Playback(Playback::Progress {
        position_ms: 65_000,
        duration_ms: 600_000,
        paused: true,
    }));

    let status = render(&mut app, 100, 8)[6].clone();
    assert!(status.starts_with(" \u{23f8} Stalker"), "{status:?}");
    assert!(
        status.contains("1:05 / 10:00"),
        "short items should not show an hours field: {status:?}"
    );
}

#[tokio::test]
async fn an_error_takes_the_status_bar_back_from_the_player() {
    let (mut app, _rx) = test_app();
    fill_home(&mut app);
    app.handle(started("Stalker"));
    app.handle(Msg::Failed("server went away".into()));

    let status = render(&mut app, 100, 8)[7].clone();
    assert!(status.contains("server went away"), "{status:?}");
}

#[tokio::test]
async fn the_header_spins_while_a_request_is_in_flight() {
    let (mut app, _rx) = test_app();
    fill_home(&mut app);

    let idle = render(&mut app, 100, 8)[0].clone();

    app.pending = 1;
    let first = render(&mut app, 100, 8)[0].clone();
    assert_ne!(idle, first, "nothing should spin while nothing is loading");

    app.tick += 1;
    let second = render(&mut app, 100, 8)[0].clone();
    assert_ne!(first, second, "the spinner should advance with ticks");
}

#[tokio::test]
async fn the_status_bar_distinguishes_the_two_prompts_while_typing() {
    let (mut app, _rx) = test_app();
    fill_home(&mut app);

    app.prompt = Some(Prompt {
        kind: PromptKind::Filter,
        text: "bear".into(),
    });
    assert!(render(&mut app, 100, 8)[7].starts_with(" /bear"));

    app.prompt = Some(Prompt {
        kind: PromptKind::Search,
        text: "bear".into(),
    });
    assert!(render(&mut app, 100, 8)[7].starts_with(" search: bear"));
}

#[tokio::test]
async fn the_help_popup_covers_the_list_and_lists_the_keys() {
    let (mut app, _rx) = test_app();
    fill_home(&mut app);

    let before = render(&mut app, 100, 24);
    assert!(before.iter().any(|l| l.contains("Kusanagi and Togusa")));

    app.help = true;
    let screen = render(&mut app, 100, 24).join("\n");

    assert!(screen.contains(" keys "), "{screen}");
    assert!(screen.contains("filter the rows on screen"), "{screen}");
    assert!(
        screen.contains("previous / next episode (in mpv)"),
        "the popup is wide enough for its longest line: {screen}"
    );
    assert!(screen.contains("search the whole library"), "{screen}");
    assert!(
        !screen.contains("Kusanagi and Togusa"),
        "the popup should paint over what is under it, not blend with it: {screen}"
    );
}

/// A log printed to the terminal sits on top of the frame until something draws over
/// it, so the logs are read here instead.
#[tokio::test]
async fn the_log_pane_shows_what_was_logged_over_the_top_of_the_list() {
    let (mut app, _rx) = test_app();
    fill_home(&mut app);
    for (level, message) in [
        (Level::WARN, "casting is unavailable: address in use"),
        (Level::INFO, "listening for cast commands on 0.0.0.0:32500"),
    ] {
        app.logs
            .record(Record::said(level, "shelfmpv::cast", message.into()));
    }

    press(&mut app, KeyCode::Char('L'));
    let screen = render(&mut app, 100, 24).join("\n");

    assert!(screen.contains(" logs "), "{screen}");
    assert!(
        screen.contains("casting is unavailable: address in use"),
        "{screen}"
    );
    assert!(screen.contains("listening for cast commands"), "{screen}");
    assert!(
        screen.contains("warn") && screen.contains("cast"),
        "each line says how loud it was and where it came from: {screen}"
    );
    assert!(
        !screen.contains("Kusanagi and Togusa"),
        "the pane paints over the list rather than blending with it: {screen}"
    );

    press(&mut app, KeyCode::Esc);
    assert!(
        render(&mut app, 100, 24)
            .iter()
            .any(|l| l.contains("Kusanagi and Togusa")),
        "and leaves nothing behind when it closes"
    );
}

/// The corner marker is the only sign that anything went wrong, now that nothing is
/// printed over the screen.
#[tokio::test]
async fn a_warning_is_announced_in_the_corner_until_it_has_been_looked_at() {
    let (mut app, _rx) = test_app();
    fill_home(&mut app);
    app.logs.record(Record::said(
        Level::WARN,
        "shelfmpv::app",
        "details: the server returned no item".into(),
    ));

    let header = render(&mut app, 100, 24)[0].clone();
    assert!(header.contains("1 L"), "{header}");

    press(&mut app, KeyCode::Char('L'));
    press(&mut app, KeyCode::Char('L'));
    let header = render(&mut app, 100, 24)[0].clone();

    assert!(
        !header.contains("1 L"),
        "looked at, so no longer new: {header}"
    );
}

#[tokio::test]
async fn an_error_replaces_the_hints() {
    let (mut app, _rx) = test_app();
    fill_home(&mut app);
    app.pending = 1;
    app.handle(Msg::Failed("could not reach server 'poemu'".into()));

    assert_eq!(
        render(&mut app, 100, 8)[7],
        " could not reach server 'poemu'"
    );
}

#[tokio::test]
async fn nothing_loaded_yet_renders_a_loading_frame_rather_than_panicking() {
    let (mut app, _rx) = test_app();

    let screen = render(&mut app, 60, 6).join("\n");
    assert!(screen.contains("loading"), "{screen}");
}

#[tokio::test]
async fn artwork_gets_a_slot_of_its_own_above_the_text() {
    let (mut app, _rx) = test_app();
    app.posters = Posters::halfblocks();
    fill_home(&mut app);

    let detail = detail_pane(&mut app);
    let heading = detail
        .lines()
        .position(|line| line.contains("Junk Jungle"))
        .expect("the heading should be somewhere in the pane");

    assert!(
        heading > 1,
        "the text should start below the reserved artwork, not at the top: {detail}"
    );
}

#[tokio::test]
async fn a_poster_fills_its_slot_once_it_arrives() {
    let (mut app, _rx) = test_app();
    app.posters = Posters::halfblocks();
    fill_home(&mut app);

    let waiting = detail_pane(&mut app);
    app.handle(Msg::Poster("1".into(), Box::new(swatch())));
    let arrived = detail_pane(&mut app);

    assert_ne!(
        waiting, arrived,
        "the slot should stay blank until the picture lands, then paint: {arrived}"
    );
}

#[tokio::test]
async fn no_artwork_slot_is_reserved_when_the_terminal_cannot_draw_one() {
    let (mut app, _rx) = test_app();
    fill_home(&mut app);

    let detail = detail_pane(&mut app);
    let heading = detail
        .lines()
        .position(|line| line.contains("Junk Jungle"))
        .expect("the heading should be somewhere in the pane");

    assert_eq!(
        heading, 2,
        "the text should start at the top of the pane: {detail}"
    );
}

#[tokio::test]
async fn an_empty_library_renders_an_empty_list_without_panicking() {
    let (mut app, _rx) = test_app();
    app.handle(Msg::Loaded(Box::new(Load::Screen {
        title: "Empty".into(),
        source: Source::Section("9".into()),
        page: empty(),
    })));

    let screen = render(&mut app, 60, 6);
    assert!(screen[0].contains("Empty"), "{:?}", screen[0]);
}

#[tokio::test]
async fn a_narrow_terminal_still_renders() {
    let (mut app, _rx) = test_app();
    fill_home(&mut app);

    let screen = render(&mut app, 20, 5);
    assert_eq!(screen.len(), 5);
}

#[tokio::test]
async fn long_titles_are_clipped_rather_than_wrapping_the_list() {
    let (mut app, _rx) = test_app();
    app.handle(Msg::Loaded(Box::new(Load::Screen {
        title: "Movies".into(),
        source: Source::Section("1".into()),
        page: page(
            r#"{"MediaContainer":{"Metadata":[
                {"type":"movie","title":"A Very Long Title That Exceeds The Pane","year":2001},
                {"type":"movie","title":"Second","year":2002}
            ]}}"#,
        ),
    })));

    let screen = render(&mut app, 40, 6);
    // The second row must still be the second movie, not a wrapped remainder.
    assert!(screen[2].contains("Second (2002)"), "{:?}", screen[2]);
}

/// A screen of numbered films, long enough that a small window has to scroll.
fn many(count: usize) -> PageItems {
    let items: Vec<String> = (0..count)
        .map(|n| format!(r#"{{"type":"movie","title":"Film {n:02}","ratingKey":"{n}"}}"#))
        .collect();
    page(&format!(
        r#"{{"MediaContainer":{{"Metadata":[{}]}}}}"#,
        items.join(",")
    ))
}

fn films(app: &mut App, count: usize) {
    app.handle(Msg::Loaded(Box::new(Load::Screen {
        title: "Films".into(),
        source: Source::Section("1".into()),
        page: many(count),
    })));
}

fn click(app: &mut App, column: u16, row: u16) {
    app.handle(Msg::Input(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })));
}

fn wheel(app: &mut App, column: u16, row: u16, kind: MouseEventKind) {
    app.handle(Msg::Input(Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })));
}

/// Which line the cursor bar is on, which is the only thing on screen that says what is
/// selected.
fn cursor(screen: &[String]) -> usize {
    // From the second line down: the title wears the same bar as a flourish, and it is
    // never what is selected.
    screen
        .iter()
        .skip(1)
        .position(|line| line.contains('▌'))
        .map(|found| found + 1)
        .unwrap_or_else(|| panic!("nothing is selected: {screen:#?}"))
}

/// The unit tests hand `on_mouse` a made-up frame, which proves what a click means but
/// not that the drawing agrees about where anything is. This draws for real and clicks at
/// what came back.
#[tokio::test]
async fn a_click_selects_the_row_it_was_drawn_over_once_the_list_has_scrolled() {
    let (mut app, _rx) = test_app();
    films(&mut app, 40);

    // To the end, so the list is scrolled and a row on screen is not its own position.
    press(&mut app, KeyCode::Char('G'));
    let before = render(&mut app, 40, 12);
    let y = cursor(&before) - 2;
    let aimed = before[y].trim().to_string();
    assert!(aimed.contains("Film"), "{aimed:?}");

    click(&mut app, 6, y as u16);
    let after = render(&mut app, 40, 12);
    assert_eq!(
        cursor(&after),
        y,
        "the cursor should be where the click was"
    );
    assert!(
        after[y].contains(aimed.trim_start_matches(['•', ' '])),
        "and on the same film: {:?} was {aimed:?}",
        after[y]
    );
}

#[tokio::test]
async fn the_wheel_scrolls_the_list_that_was_drawn() {
    let (mut app, _rx) = test_app();
    films(&mut app, 40);

    let before = cursor(&render(&mut app, 40, 12));
    wheel(&mut app, 6, 4, MouseEventKind::ScrollDown);
    let after = cursor(&render(&mut app, 40, 12));
    assert_eq!(after, before + 3, "a notch is three rows");

    wheel(&mut app, 6, 4, MouseEventKind::ScrollUp);
    assert_eq!(cursor(&render(&mut app, 40, 12)), before);
}

/// The hint bar is the only place the app says what its keys are, so it is the one part
/// worth aiming at with a pointer.
#[tokio::test]
async fn clicking_a_hint_presses_the_key_it_names() {
    let (mut app, _rx) = test_app();
    fill_home(&mut app);

    let screen = render(&mut app, 120, 16);
    let y = screen.len() - 1;
    let x = screen[y]
        .find("? keys")
        .unwrap_or_else(|| panic!("the bar should offer the keys: {:?}", screen[y]));

    click(&mut app, x as u16 + 1, y as u16);
    let opened = render(&mut app, 120, 16);
    assert!(
        opened.iter().any(|line| line.contains("move down / up")),
        "the full list of keys should be open: {opened:#?}"
    );
}

#[tokio::test]
async fn clicking_beside_the_log_pane_puts_it_down() {
    let (mut app, _rx) = test_app();
    films(&mut app, 40);
    app.logs
        .record(Record::said(Level::WARN, "shelfmpv", "careful".into()));

    press(&mut app, KeyCode::Char('L'));
    let open = render(&mut app, 80, 20);
    assert!(open.iter().any(|line| line.contains("careful")));

    // The pane is inset, so the very corner of the frame is outside it.
    click(&mut app, 0, 0);
    let shut = render(&mut app, 80, 20);
    assert!(
        !shut.iter().any(|line| line.contains("careful")),
        "{shut:#?}"
    );
}

/// The header is the one thing on screen that says where you have been, so a click has to
/// land on the name the drawing actually put there - not where a byte count says it is.
#[tokio::test]
async fn clicking_a_name_in_the_header_walks_back_to_it() {
    let (mut app, _rx) = test_app();
    fill_home(&mut app);
    films(&mut app, 8);

    let screen = render(&mut app, 80, 12);
    assert!(
        screen[0].contains("shelfmpv › Films"),
        "the trail should name both screens: {:?}",
        screen[0]
    );
    let x = screen[0].find("shelfmpv").expect("home is named first");

    click(&mut app, x as u16 + 1, 0);
    let home = render(&mut app, 80, 12);
    assert!(
        !home[0].contains("Films"),
        "clicking home should have left the library behind: {:?}",
        home[0]
    );
    assert!(home.iter().any(|line| line.contains("CONTINUE WATCHING")));
}
