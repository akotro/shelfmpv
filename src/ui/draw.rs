use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, Borders, Clear, LineGauge, List, ListItem, Padding, Paragraph, Wrap,
};
use ratatui::Frame;

use super::theme;
use crate::app::{App, Hits};
use crate::details::Details;
use crate::media::{Item, Media, Stream};
use crate::screen::{Pick, Row, Screen};

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
/// The keys worth naming without being asked, in the order they are shown. The three
/// that refine a library are named together, since they are one idea and `?` carries the
/// full list anyway. At its longest this wants 104 columns, which is more than eighty on
/// purpose: that width is a convention rather than anything a window actually is.
///
/// Each one carries the key it is about, because clicking a hint presses it. Where a hint
/// names more than one key it is the first of them: the bar has room to say `j/k` but a
/// click has to mean one thing.
const HINTS: [(&str, KeyCode); 10] = [
    ("j/k move", KeyCode::Char('j')),
    ("enter play", KeyCode::Enter),
    ("esc back", KeyCode::Esc),
    ("/ filter", KeyCode::Char('/')),
    ("f search", KeyCode::Char('f')),
    ("s/F/i refine", KeyCode::Char('s')),
    ("tab server", KeyCode::Tab),
    ("Q quality", KeyCode::Char('Q')),
    ("? keys", KeyCode::Char('?')),
    ("q quit", KeyCode::Char('q')),
];

/// The hint worth keeping when there is no room for all of them: it is the way to every
/// other key, so losing it loses the rest as well.
const CATALOGUE: &str = "? keys";

/// What separates one hint from the next.
const GAP: &str = "  ";

/// Share of the detail pane the artwork may take, and a ceiling so a tall terminal does
/// not turn the poster into a billboard.
const POSTER_SHARE: u16 = 45;
const POSTER_MAX: u16 = 20;

/// How much of the body the log pane takes. Logs are long lines, so it takes nearly all
/// of it, with a margin left so it is plainly a pane over the screen rather than the
/// screen itself.
const LOGS_MARGIN: u16 = 2;

const KEYS: [(&str, &str); 20] = [
    ("j / k", "move down / up"),
    ("ctrl-d / ctrl-u", "move by ten"),
    ("g / G", "first / last row"),
    ("enter, l", "play, or open a show or shelf"),
    ("esc, h", "clear the filter, then go back"),
    ("/", "filter the rows on screen"),
    ("f", "search the whole library"),
    ("s", "order the library by"),
    ("F", "narrow the library to"),
    ("i", "jump to a letter"),
    ("w / u", "mark watched / unwatched"),
    ("r", "refresh this screen"),
    ("tab", "switch server"),
    ("Q", "picture quality"),
    ("L", "logs"),
    ("< / >", "previous / next episode (in mpv)"),
    ("space", "play / pause (in mpv)"),
    ("q", "quit"),
    ("?", "this help"),
    ("any key", "close this help"),
];

pub fn draw(frame: &mut Frame, app: &mut App) {
    // Nothing but the drawing knows how wide the window turned out to be or what ended
    // up where, and a click arriving later has to be told. Started again every frame,
    // because everything below is free to move.
    app.hits = Hits::default();

    // The transport only gets its second row when nothing more urgent wants the footer.
    let transport = app.prompt.is_none() && app.status.is_none() && app.playing.is_some();
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(if transport { 2 } else { 1 }),
    ])
    .areas(frame.area());

    let [left, right] =
        Layout::horizontal([Constraint::Percentage(60), Constraint::Percentage(40)]).areas(body);

    draw_header(frame, app, header);
    draw_list(frame, app, left);
    draw_detail(frame, app, right);
    draw_status(frame, app, footer);

    if app.logs_open {
        draw_logs(frame, app, body);
    }
    if app.help {
        draw_help(frame, body);
    }
}

/// The name, large, for the splash. Every row is the same width so centring them one by
/// one keeps the letters lined up.
const LOGO: [&str; 6] = [
    "███████╗██╗  ██╗███████╗██╗     ███████╗███╗   ███╗██████╗ ██╗   ██╗",
    "██╔════╝██║  ██║██╔════╝██║     ██╔════╝████╗ ████║██╔══██╗██║   ██║",
    "███████╗███████║█████╗  ██║     █████╗  ██╔████╔██║██████╔╝██║   ██║",
    "╚════██║██╔══██║██╔══╝  ██║     ██╔══╝  ██║╚██╔╝██║██╔═══╝ ╚██╗ ██╔╝",
    "███████║██║  ██║███████╗███████╗██║     ██║ ╚═╝ ██║██║      ╚████╔╝ ",
    "╚══════╝╚═╝  ╚═╝╚══════╝╚══════╝╚═╝     ╚═╝     ╚═╝╚═╝       ╚═══╝  ",
];

/// What is on screen while the server is being reached: the name, in the middle of the
/// empty frame home loads into. Without `logo`, only the frame.
pub fn splash(frame: &mut Frame, tick: usize, logo: bool) {
    let [header, body] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(frame.area());
    let accent = Style::new().fg(theme::ACCENT);
    frame.render_widget(Paragraph::new(Line::styled("▌ ", accent)), header);
    // On the right, where the tally keeps its spinner once home takes over.
    frame.render_widget(
        Paragraph::new(
            Line::styled(format!("{} ", SPINNER[tick % SPINNER.len()]), accent).right_aligned(),
        ),
        header,
    );
    if !logo {
        return;
    }
    // Too small a window for the large one gets the name as it is written.
    let fits = body.width as usize >= LOGO[0].chars().count() && body.height as usize >= LOGO.len();
    let lines: Vec<Line> = match fits {
        true => LOGO.iter().map(|row| Line::styled(*row, accent)).collect(),
        false => vec![Line::styled("shelfmpv", accent.bold())],
    };
    let [middle] = Layout::vertical([Constraint::Length(lines.len() as u16)])
        .flex(Flex::Center)
        .areas(body);
    frame.render_widget(Paragraph::new(lines).centered(), middle);
}

/// The logs, which have nowhere else to go: printing one to the terminal would leave it
/// sitting on top of the frame until something drew over it.
fn draw_logs(frame: &mut Frame, app: &mut App, area: Rect) {
    let popup = Rect {
        x: area.x + LOGS_MARGIN,
        y: area.y + 1,
        width: area.width.saturating_sub(LOGS_MARGIN * 2),
        height: area.height.saturating_sub(2),
    };
    app.hits.logs = Some(popup);
    let title = match app.logs.file() {
        Some(path) => format!(" logs  {} ", path.display()),
        None => " logs ".to_string(),
    };
    let block = Block::bordered()
        .border_style(Style::new().fg(theme::RULE))
        .title(Span::styled(title, Style::new().fg(theme::ACCENT).bold()))
        .padding(Padding::new(1, 1, 0, 0));

    let records = app.logs.all();
    let lines: Vec<Line> = match records.is_empty() {
        true => vec![Line::styled(
            "nothing logged yet",
            Style::new().fg(theme::FAINT),
        )],
        false => records.iter().map(log_line).collect(),
    };

    // Scrolled in rows from the newest, so the pane follows what is being said now
    // until someone scrolls back, and then keeps that distance behind the newest rather
    // than that spot in the buffer.
    let inside = block.inner(popup).height as usize;
    let furthest = lines.len().saturating_sub(inside);
    app.logs_scroll = app.logs_scroll.min(furthest);
    let top = furthest - app.logs_scroll;

    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(lines).scroll((top as u16, 0)).block(block),
        popup,
    );
}

fn log_line(record: &crate::logging::Record) -> Line<'_> {
    let level = match record.level {
        tracing::Level::ERROR => ("error", theme::ERROR),
        tracing::Level::WARN => ("warn ", theme::ACCENT),
        tracing::Level::INFO => ("info ", theme::TEXT),
        tracing::Level::DEBUG => ("debug", theme::MUTED),
        tracing::Level::TRACE => ("trace", theme::FAINT),
    };
    // The file carries the wall clock. Next to a frame that is redrawn constantly, how
    // long ago a thing was said is the question being asked.
    Line::from(vec![
        Span::styled(
            format!("{:>5}  ", ago(record.age())),
            Style::new().fg(theme::FAINT),
        ),
        Span::styled(format!("{}  ", level.0), Style::new().fg(level.1)),
        Span::styled(
            format!("{}  ", record.target.trim_start_matches("shelfmpv::")),
            Style::new().fg(theme::FAINT),
        ),
        Span::styled(record.message.as_str(), Style::new().fg(theme::TEXT)),
    ])
}

/// How long ago, in the one unit that is worth reading at a glance.
fn ago(since: std::time::Duration) -> String {
    let seconds = since.as_secs();
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m", seconds / 60),
        _ => format!("{}h", seconds / 3600),
    }
}

fn draw_header(frame: &mut Frame, app: &mut App, area: Rect) {
    let mut spans = vec![Span::styled("▌ ", Style::new().fg(theme::ACCENT))];
    let last = app.stack.len().saturating_sub(1);
    // Where each name starts and how wide it is, measured as the line is built rather
    // than guessed at afterwards, since a title is not its byte count.
    let mut trail = Vec::with_capacity(app.stack.len());
    let mut column = spans[0].width() as u16;
    for (depth, screen) in app.stack.iter().enumerate() {
        if depth > 0 {
            let separator = Span::styled(" › ", Style::new().fg(theme::FAINT));
            column += separator.width() as u16;
            spans.push(separator);
        }
        let style = match depth == last {
            true => Style::new().fg(theme::TEXT).bold(),
            false => Style::new().fg(theme::MUTED),
        };
        let name = Span::styled(screen.title.as_str(), style);
        trail.push((column, name.width() as u16, depth));
        column += name.width() as u16;
        spans.push(name);
    }
    if let Some(filter) = app.screen().and_then(|s| s.filter.as_deref()) {
        spans.push(Span::styled(
            format!("  /{filter}"),
            Style::new().fg(theme::ACCENT),
        ));
    }

    let tally = tally(app);
    let [crumbs, count] = Layout::horizontal([
        Constraint::Min(0),
        Constraint::Length(tally.width() as u16 + 1),
    ])
    .areas(area);

    frame.render_widget(Paragraph::new(Line::from(spans)), crumbs);
    frame.render_widget(Paragraph::new(tally.right_aligned()), count);

    app.hits.crumbs = trail
        .into_iter()
        .filter_map(|(column, width, depth)| {
            // A deep trail runs out of header before it runs out of names, and what was
            // not drawn cannot be clicked. One that only half fitted is clickable as far
            // as it got, which is where the pointer sees it.
            let x = crumbs.x + column;
            let width = width.min(crumbs.right().saturating_sub(x));
            (width > 0).then_some((Rect::new(x, crumbs.y, width, 1), depth))
        })
        .collect();
}

/// Who is driving from elsewhere, how much of the current screen is on show, the spinner
/// while more is on its way, and which server all of it is on.
fn tally(app: &App) -> Line<'static> {
    let mut spans = Vec::new();
    let controllers = app
        .cast
        .as_ref()
        .map(|cast| cast.controllers())
        .unwrap_or_default();
    spans.extend(controlling(&controllers));
    // A warning used to arrive by landing on top of the screen. Now it waits in the
    // pane, so something has to say that it is there.
    let unseen = app.logs.alarming().saturating_sub(app.logs_seen);
    if unseen > 0 {
        spans.push(Span::styled(
            format!("⚠ {unseen} L  "),
            Style::new().fg(theme::ERROR),
        ));
    }
    if app.pending > 0 {
        spans.push(Span::styled(
            format!("{} ", SPINNER[app.tick % SPINNER.len()]),
            Style::new().fg(theme::ACCENT),
        ));
    }
    if let Some(screen) = app.screen() {
        let shown = screen.view.len();
        let text = match screen.total > shown as i64 {
            true => format!("{shown}/{}", screen.total),
            false => shown.to_string(),
        };
        spans.push(Span::styled(text, Style::new().fg(theme::FAINT)));
    }
    // As the server list writes it, so the two read as the same server.
    let kind = app.backend();
    spans.push(Span::styled("  ", Style::new()));
    match &app.server_name {
        Some(name) => {
            spans.push(Span::styled(name.clone(), Style::new().fg(theme::MUTED)));
            spans.push(Span::styled(
                format!(" ({kind})"),
                Style::new().fg(theme::FAINT),
            ));
        }
        None => spans.push(Span::styled(
            kind.to_string(),
            Style::new().fg(theme::FAINT),
        )),
    }
    Line::from(spans)
}

/// Nothing on screen otherwise says that a phone across the room is the one deciding
/// what plays, so whoever is driving is named.
fn controlling(names: &[String]) -> Option<Span<'static>> {
    match names {
        [] => None,
        names => Some(Span::styled(
            format!("◉ {}  ", names.join(", ")),
            Style::new().fg(theme::ACCENT),
        )),
    }
}

fn draw_help(frame: &mut Frame, area: Rect) {
    // The key column, its padding and the borders, around the longest description.
    let widest = KEYS.iter().map(|(_, what)| what.len()).max().unwrap_or(0);
    let width = (widest as u16 + 20).min(area.width);
    let height = (KEYS.len() as u16 + 2).min(area.height);
    let popup = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    };

    let lines: Vec<Line> = KEYS
        .iter()
        .map(|(keys, what)| {
            Line::from(vec![
                Span::styled(format!(" {keys:>15}  "), Style::new().fg(theme::ACCENT)),
                Span::styled(*what, Style::new().fg(theme::TEXT)),
            ])
        })
        .collect();

    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .border_style(Style::new().fg(theme::RULE))
                .title(Span::styled(
                    " keys ",
                    Style::new().fg(theme::ACCENT).bold(),
                )),
        ),
        popup,
    );
}

fn draw_list(frame: &mut Frame, app: &mut App, area: Rect) {
    let Some(screen) = app.stack.last_mut() else {
        frame.render_widget(
            Paragraph::new(Line::styled("  loading", Style::new().fg(theme::FAINT))),
            area,
        );
        return;
    };

    // Borrow the fields separately: the lines below hold a reference into `rows`, and
    // the list still needs `state` mutably.
    let Screen {
        rows, view, state, ..
    } = screen;
    if view.is_empty() {
        let what = match rows.is_empty() {
            true => "  nothing here",
            false => "  nothing matches",
        };
        frame.render_widget(
            Paragraph::new(Line::styled(what, Style::new().fg(theme::FAINT))),
            area,
        );
        return;
    }

    let items: Vec<ListItem> = view
        .iter()
        .map(|&index| ListItem::new(row_line(&rows[index])))
        .collect();
    let list = List::new(items)
        .block(Block::new().padding(Padding::new(1, 1, 0, 0)))
        // Only the highlight symbol is left unstyled below, so this paints the cursor
        // bar without repainting the row text.
        .highlight_style(Style::new().bg(theme::SURFACE).fg(theme::ACCENT).bold())
        .highlight_symbol("▌ ");

    frame.render_stateful_widget(list, area, state);

    // Read back after rendering rather than before: the list scrolls itself as far as it
    // must to show the cursor, so this is the only moment the offset is the one that was
    // actually drawn.
    let first = state.offset();
    app.hits.list = area;
    app.hits.first = first;
}

fn row_line(row: &Row) -> Line<'_> {
    match row {
        Row::Header { title, key } => Line::from(vec![
            Span::styled(title.to_uppercase(), Style::new().fg(theme::ACCENT).bold()),
            // A heading that opens onto more says so, since the rest cannot be reached.
            Span::styled(
                if key.is_some() { "  →" } else { "" },
                Style::new().fg(theme::FAINT),
            ),
        ]),
        Row::Section { title, kind, .. } => Line::from(vec![
            Span::raw("     "),
            Span::styled(title.as_str(), Style::new().fg(theme::TEXT)),
            Span::styled(format!("  ({kind})"), Style::new().fg(theme::FAINT)),
        ]),
        Row::Server {
            kind,
            name,
            current,
            ..
        } => Line::from(vec![
            Span::styled(
                if *current { "* " } else { "  " },
                Style::default().fg(theme::ACCENT),
            ),
            Span::raw(name.clone()),
            Span::styled(format!("  ({kind})"), Style::new().fg(theme::FAINT)),
        ]),
        Row::Item(item) => Line::from(vec![
            marker(item),
            Span::styled(item.display_title(), Style::new().fg(theme::TEXT)),
        ]),
        Row::Choice {
            title,
            current,
            pick,
        } => Line::from(vec![
            Span::styled(
                if *current { "* " } else { "  " },
                Style::default().fg(theme::ACCENT),
            ),
            Span::styled(title.as_str(), Style::new().fg(theme::TEXT)),
            // A facet is a way on rather than a choice, and says so.
            Span::styled(
                match pick {
                    Pick::Facet { .. } => " …",
                    _ => "",
                },
                Style::new().fg(theme::FAINT),
            ),
        ]),
    }
}

fn marker(item: &Item) -> Span<'static> {
    match item.progress().filter(|p| *p > 0.0) {
        Some(progress) => Span::styled(
            format!("{:>3.0}% ", progress * 100.0),
            Style::new().fg(theme::ACCENT),
        ),
        None if item.is_watched() => Span::styled("   ✓ ", Style::new().fg(theme::WATCHED)),
        None => Span::styled("   • ", Style::new().fg(theme::FAINT)),
    }
}

fn draw_detail(frame: &mut Frame, app: &mut App, area: Rect) {
    let panel = Block::new()
        .borders(Borders::LEFT)
        .border_style(Style::new().fg(theme::RULE))
        .padding(Padding::new(2, 1, 0, 0));
    let inner = panel.inner(area);
    frame.render_widget(panel, area);

    // Taken before the poster is drawn, because that needs the cache mutably.
    let key = match app.screen().and_then(|s| s.selected()) {
        Some(Row::Item(item)) => item.id.clone(),
        _ => None,
    };

    // The artwork slot is reserved whether or not the picture has arrived, so the text
    // below it does not jump once it does.
    let [art, rest] = match app.posters.enabled() {
        true => Layout::vertical([
            Constraint::Length((inner.height * POSTER_SHARE / 100).min(POSTER_MAX)),
            Constraint::Min(0),
        ])
        .areas(inner),
        false => [Rect { height: 0, ..inner }, inner],
    };

    if let Some(Row::Item(listed)) = app.screen().and_then(|s| s.selected()) {
        let (item, contents) = described(listed, &app.details);
        draw_facts(frame, item, contents, rest);
    }
    if let Some(key) = &key {
        app.posters.draw(frame, key, art);
    }
}

fn draw_facts(frame: &mut Frame, item: &Item, contents: &[Item], area: Rect) {
    let mut heading = Vec::new();
    if let Some(context) = context(item) {
        heading.push(Line::styled(context, Style::new().fg(theme::ACCENT)));
    }
    heading.push(Line::styled(
        item.title.clone().unwrap_or_else(|| "Untitled".to_string()),
        Style::new().fg(theme::TEXT).bold(),
    ));
    let facts = facts(item);
    if !facts.is_empty() {
        heading.push(Line::styled(facts, Style::new().fg(theme::MUTED)));
    }
    // Set apart from the facts above it because it is the live part: the facts describe the
    // thing, this describes what is happening to it.
    if let Some(watching) = watching(item) {
        heading.push(Line::styled(watching, Style::new().fg(theme::ACCENT)));
    }

    let progress = item.progress().filter(|p| *p > 0.0);
    let [top, bar, body] = Layout::vertical([
        Constraint::Length(heading.len() as u16 + 1),
        Constraint::Length(if progress.is_some() { 2 } else { 0 }),
        Constraint::Min(0),
    ])
    .areas(area);

    frame.render_widget(Paragraph::new(Text::from(heading)), top);

    if let Some(progress) = progress {
        let [line, _] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(bar);
        frame.render_widget(
            LineGauge::default()
                .filled_symbol("━")
                .unfilled_symbol("─")
                .filled_style(Style::new().fg(theme::ACCENT))
                .unfilled_style(Style::new().fg(theme::RULE))
                .label(Span::styled(
                    format!(" {} left", format_ms(remaining(item))),
                    Style::new().fg(theme::MUTED),
                ))
                .ratio(progress.clamp(0.0, 1.0)),
            line,
        );
    }

    let mut lines = Vec::new();
    if let Some(summary) = item.summary.as_deref().filter(|s| !s.is_empty()) {
        lines.push(Line::styled(
            summary.to_string(),
            Style::new().fg(theme::TEXT),
        ));
    }
    let specs = specs(item, contents);
    if !specs.is_empty() {
        lines.push(Line::default());
        lines.push(Line::styled(
            specs.join("  "),
            Style::new().fg(theme::FAINT),
        ));
    }
    frame.render_widget(
        Paragraph::new(Text::from(lines)).wrap(Wrap { trim: false }),
        body,
    );
}

/// What the file is, in the order someone reads it: how big the picture is, what kind of
/// picture it is, then what it is all stored as. Anything the server did not say is left
/// out rather than shown as a gap.
/// The fullest description of an item there is to hand.
///
/// Most listings describe an item only in part, leaving out the streams and the dynamic
/// range with them. The whole of it, once fetched, says everything the listing did and
/// more - so it is preferred whenever it has arrived, and waited for never.
fn described<'a>(listed: &'a Item, details: &'a Details) -> (&'a Item, &'a [Item]) {
    // A session is the one row a fuller description would make worse: the cached item may
    // be the same film, but it is not the same playback of it.
    if listed.is_session() {
        return (listed, &[]);
    }
    match listed.id.as_deref().and_then(|key| details.get(key)) {
        Some(detail) => (&detail.item, &detail.contents),
        None => (listed, &[]),
    }
}

fn specs(item: &Item, contents: &[Item]) -> Vec<String> {
    let Some(media) = item.best_media() else {
        // Nothing here has a file of its own to describe. An album is still made of files
        // though, so where they are all the same it can say what they are - and whatever
        // it is, it can say who put it out.
        return [alike(contents), item.studio.clone()]
            .into_iter()
            .flatten()
            .collect();
    };
    let video = item.video_stream();
    // Sample depth and rate are half the point of a music file and noise on a film, where
    // nobody asks what the soundtrack was sampled at.
    let music = video.is_none();

    [
        media
            .width
            .zip(media.height)
            .map(|(w, h)| format!("{w}x{h}")),
        media.aspect_ratio.map(|ratio| format!("{ratio:.2}:1")),
        media.frame_rate.clone(),
        video.and_then(|stream| stream.range.clone()),
        // Bit depth is the colour depth of a picture and the sample depth of a sound, so
        // it goes with whichever of the two the file is for.
        joined([
            media.video_codec.clone(),
            video.and_then(|stream| stream.bit_depth).map(bits),
        ]),
        sound(item, media, music),
        // A lossless music file names its container after its codec, and saying flac
        // twice is not saying anything more.
        media
            .container
            .clone()
            .filter(|container| media.audio_codec.as_deref() != Some(container.as_str())),
        item.best_part().and_then(|part| part.size).map(bytes),
        media.bitrate.map(|kbps| rate(kbps, music)),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The sound of a file as one word, being one fact said in several parts.
///
/// Sample depth and rate are given only for music, where they are what a listener asks
/// about a recording; on a film they are noise, and nobody asks what the soundtrack was
/// sampled at.
fn sound(item: &Item, media: &Media, music: bool) -> Option<String> {
    let audio = item.audio_stream();
    joined([
        media.audio_codec.clone(),
        music
            .then(|| audio.and_then(|stream| stream.bit_depth).map(bits))
            .flatten(),
        music
            .then(|| audio.and_then(|stream| stream.sample_rate).map(hertz))
            .flatten(),
        layout(audio, media),
        media.object_audio().map(str::to_string),
    ])
}

/// What the files inside a container all are, where they all say the same thing.
///
/// An album of one format can describe itself. One that mixes them says nothing rather
/// than letting a single track speak for the rest, and sameness is judged on the words
/// that would be printed, which is exactly the question being asked.
fn alike(contents: &[Item]) -> Option<String> {
    let mut sounds = contents
        .iter()
        .map(|item| item.best_media().and_then(|media| sound(item, media, true)));
    let first = sounds.next().flatten()?;
    sounds
        .all(|other| other.as_deref() == Some(first.as_str()))
        .then_some(first)
}

/// The speaker layout the stream names itself, tidied: ffmpeg writes `5.1(side)` where a
/// person writes `5.1`. Falls back to counting the channels, which is all a listing gives.
fn layout(audio: Option<&Stream>, media: &Media) -> Option<String> {
    audio
        .and_then(|stream| stream.layout.as_deref())
        .map(|named| named.split('(').next().unwrap_or(named).trim().to_string())
        .filter(|named| !named.is_empty())
        .or_else(|| media.channels())
}

fn bits(depth: i64) -> String {
    format!("{depth}-bit")
}

/// A sampling rate as it is spoken: `44.1 kHz`, `96 kHz`.
fn hertz(hz: i64) -> String {
    let khz = hz as f64 / 1000.0;
    match khz.fract() == 0.0 {
        true => format!("{khz:.0} kHz"),
        false => format!("{khz:.1} kHz"),
    }
}

/// The parts that exist, spaced; nothing at all if none do.
fn joined<const N: usize>(parts: [Option<String>; N]) -> Option<String> {
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    match parts.is_empty() {
        true => None,
        false => Some(parts.join(" ")),
    }
}

/// A file size in the units someone would say it in. Binary units, because that is what
/// every other tool reports a file as. A decimal below a hundred mebibytes, where whole
/// numbers would round a music file to uselessness, and none above it.
fn bytes(size: i64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    let size = size as f64;
    match size {
        size if size >= MIB * 1024.0 => format!("{:.1} GiB", size / (MIB * 1024.0)),
        size if size >= MIB * 100.0 => format!("{:.0} MiB", size / MIB),
        size => format!("{:.1} MiB", size / MIB),
    }
}

/// A bitrate, which Plex gives in kbps.
///
/// Music is quoted in kilobits whatever the number - a CD rip is `1411 kbps`, never
/// `1.4 Mbps` - while anything about a film worth calling a megabit is called one.
fn rate(kbps: i64, music: bool) -> String {
    match !music && kbps >= 1000 {
        true => format!("{:.1} Mbps", kbps as f64 / 1000.0),
        false => format!("{kbps} kbps"),
    }
}

/// The show an episode belongs to, with its place in the run. Nothing for anything else.
fn context(item: &Item) -> Option<String> {
    let show = item.grandparent_title.as_deref()?;
    match (item.parent_index, item.index) {
        (Some(season), Some(episode)) => Some(format!("{show} · S{season:02}E{episode:02}")),
        _ => Some(show.to_string()),
    }
}

fn remaining(item: &Item) -> Option<i64> {
    Some(item.duration_ms? - item.offset_ms.unwrap_or(0))
}

fn facts(item: &Item) -> String {
    let mut parts = Vec::new();
    if let Some(kind) = item.kind.as_deref() {
        parts.push(kind.to_string());
    }
    if let Some(year) = item.year {
        parts.push(year.to_string());
    }
    if item.duration_ms.is_some() {
        parts.push(format_ms(item.duration_ms));
    }
    match (item.played_leaves, item.leaves) {
        (Some(seen), Some(total)) if total > 0 => parts.push(format!("{seen}/{total} watched")),
        // A playlist counts what is on it but never says how much of that has been
        // watched, so the count is worth stating on its own.
        (None, Some(total)) if total > 0 && item.kind.as_deref() == Some("playlist") => {
            parts.push(format!("{total} {}", holds(item)));
        }
        _ => {}
    }
    // Worth knowing because a smart playlist is a saved query rather than a list someone
    // put together, so what is on it changes without anyone touching it.
    if item.smart == Some(true) {
        parts.push("smart".into());
    }
    parts.join(" · ")
}

/// Who is watching this, on what, and where they have got to - `kotro · shelfmpv on keiko
/// · playing · 3:00 / 4:55`. Nothing for anything that is not a session.
///
/// The elapsed time repeats the duration already on the facts line, which is worth it: the
/// pair is one thing a reader takes in at a glance, where a bare position is a number they
/// have to go looking for the other half of.
fn watching(item: &Item) -> Option<String> {
    let player = item.player.as_ref()?;
    let mut parts = Vec::new();
    if let Some(who) = item.user.as_ref().and_then(|user| user.name.as_deref()) {
        parts.push(who.to_string());
    }
    // Some clients name the application and the machine the same thing, and saying it
    // twice would look like a mistake.
    match (player.product.as_deref(), player.title.as_deref()) {
        (Some(product), Some(device)) if product != device => {
            parts.push(format!("{product} on {device}"));
        }
        (Some(one), _) | (None, Some(one)) => parts.push(one.to_string()),
        (None, None) => {}
    }
    if let Some(state) = player.state.as_deref() {
        parts.push(state.to_string());
    }
    if let (Some(at), Some(total)) = (item.offset_ms, item.duration_ms) {
        parts.push(format!("{} / {}", clock(at), clock(total)));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// What a playlist holds, in the plural so it can be counted. Plex offers only the two
/// kinds, and anything it has not named is left as the vaguer word.
fn holds(item: &Item) -> &'static str {
    match item.playlist_kind.as_deref() {
        Some("audio") => "tracks",
        _ => "items",
    }
}

fn draw_status(frame: &mut Frame, app: &mut App, area: Rect) {
    if let (None, None, Some(playing)) = (&app.prompt, &app.status, &app.playing) {
        let [top, bar] =
            Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(area);

        let elapsed = format!(
            "{} / {} ",
            clock(playing.position_ms),
            clock(playing.duration_ms)
        );
        let [title, clock] =
            Layout::horizontal([Constraint::Min(0), Constraint::Length(elapsed.len() as u16)])
                .areas(top);

        let marker = if playing.paused { "⏸" } else { "▶" };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(format!(" {marker} "), Style::new().fg(theme::ACCENT)),
                Span::styled(playing.title.as_str(), Style::new().fg(theme::TEXT).bold()),
            ])),
            title,
        );
        frame.render_widget(
            Paragraph::new(Line::styled(elapsed, Style::new().fg(theme::MUTED))),
            clock,
        );

        let ratio = match playing.duration_ms > 0 {
            true => (playing.position_ms as f64 / playing.duration_ms as f64).clamp(0.0, 1.0),
            false => 0.0,
        };
        frame.render_widget(
            LineGauge::default()
                .filled_symbol("━")
                .unfilled_symbol("─")
                .filled_style(Style::new().fg(theme::ACCENT))
                .unfilled_style(Style::new().fg(theme::RULE))
                .label("")
                .ratio(ratio),
            bar,
        );
        return;
    }

    // Laid out before the match below, while nothing else is borrowing the app: the bar
    // is drawn as one line, so where each hint landed has to be worked out here or not at
    // all, and a click on one is what presses its key.
    let bar = match (app.prompt.is_none(), app.status.is_none()) {
        (true, true) => Some(bar_line(app, area)),
        _ => None,
    };

    let line = match (&app.prompt, &app.status) {
        (Some(prompt), _) => Line::from(vec![
            Span::styled(
                format!(" {}", prompt.kind.sigil()),
                Style::new().fg(theme::ACCENT).bold(),
            ),
            Span::styled(prompt.text.as_str(), Style::new().fg(theme::TEXT)),
            Span::styled("▏", Style::new().fg(theme::ACCENT)),
        ]),
        (None, Some(status)) => Line::from(Span::styled(
            format!(" {status}"),
            Style::new().fg(theme::ERROR),
        )),
        (None, None) => Line::from(Span::styled(
            bar.unwrap_or_default(),
            Style::new().fg(theme::FAINT),
        )),
    };
    frame.render_widget(Paragraph::new(line), area);
}

/// The hint bar, and a note of where every hint in it ended up.
///
/// A space is spent on the left margin, so that is not the bar's to fill, and every hint
/// after the first is a gap further along.
fn bar_line(app: &mut App, area: Rect) -> String {
    let kept = fitted(usize::from(area.width).saturating_sub(1));
    let mut x = area.x + 1;
    for (text, key) in &kept {
        let width = text.chars().count() as u16;
        app.hits.hints.push((Rect::new(x, area.y, width, 1), *key));
        x = x.saturating_add(width + GAP.len() as u16);
    }
    format!(" {}", spelled(&kept))
}

/// As much of the hint bar as fits, always ending with the way to the full list.
///
/// Whatever draws this clips it from the right, which on a narrow window quietly takes
/// away `? keys` - the one hint that leads to all the others, and so the worst one to
/// lose. Rather than let it be cut, it is held back and put after however many of the
/// rest still fit. Narrower than that one hint, there is nothing left to protect and the
/// clipping does what it was always going to.
fn fitted(width: usize) -> Vec<(&'static str, KeyCode)> {
    if everything().chars().count() <= width {
        return HINTS.to_vec();
    }

    let mut room = width.saturating_sub(CATALOGUE.chars().count());
    let mut kept: Vec<(&'static str, KeyCode)> = Vec::new();
    for hint in HINTS.iter().filter(|(text, _)| *text != CATALOGUE) {
        // Each one costs its own width and the gap before the hint after it.
        let needed = hint.0.chars().count() + GAP.chars().count();
        if needed > room {
            break;
        }
        room -= needed;
        kept.push(*hint);
    }
    kept.push(
        *HINTS
            .iter()
            .find(|(text, _)| *text == CATALOGUE)
            .expect("the catalogue is a hint"),
    );
    kept
}

fn spelled(kept: &[(&str, KeyCode)]) -> String {
    kept.iter()
        .map(|(text, _)| *text)
        .collect::<Vec<_>>()
        .join(GAP)
}

/// The whole bar, which is what fits when there is room for all of it.
fn everything() -> String {
    spelled(&HINTS)
}

#[cfg(test)]
fn hints(width: usize) -> String {
    spelled(&fitted(width))
}

/// `h:mm:ss` or `m:ss`, for a position that changes every second.
fn clock(ms: i64) -> String {
    let total = ms.max(0) / 1000;
    let (hours, minutes, seconds) = (total / 3600, (total / 60) % 60, total % 60);
    match hours {
        0 => format!("{minutes}:{seconds:02}"),
        _ => format!("{hours}:{minutes:02}:{seconds:02}"),
    }
}

fn format_ms(ms: Option<i64>) -> String {
    match ms {
        Some(ms) if ms > 0 => {
            let total = ms / 1000;
            match total / 3600 {
                0 => format!("{}m", total / 60),
                hours => format!("{}h{:02}m", hours, (total / 60) % 60),
            }
        }
        _ => "-".to_string(),
    }
}

#[cfg(test)]
mod tests {
    /// The bar is clipped from the right, and `? keys` sits near the end, so a narrow
    /// window used to lose the one hint that leads to every other key.
    #[test]
    fn a_bar_with_no_room_keeps_the_way_to_the_full_list() {
        // Only while there is genuinely not room: given the whole bar it ends where it
        // always did, with `q quit`.
        let full = everything().chars().count();
        for width in [20, 40, 60, 80, 100, full - 1] {
            let bar = hints(width);
            assert!(bar.ends_with(CATALOGUE), "at {width} columns: {bar:?}");
            assert!(
                bar.chars().count() <= width,
                "at {width} columns it should fit, got {} in {bar:?}",
                bar.chars().count()
            );
        }
    }

    /// With room for everything, nothing is held back or reordered.
    #[test]
    fn a_wide_bar_is_every_hint_in_order() {
        let bar = hints(200);
        assert_eq!(bar, everything());
        assert_eq!(
            hints(everything().chars().count()),
            everything(),
            "exactly enough room is still enough"
        );
    }

    /// The hints that do fit are the ones at the front, in their own order, with the
    /// catalogue after them rather than in its usual place.
    #[test]
    fn what_fits_is_taken_from_the_front_and_the_catalogue_goes_last() {
        let bar = hints(40);
        assert!(bar.starts_with("j/k move  enter play"), "{bar:?}");
        assert!(!bar.contains("q quit"), "the tail is what goes: {bar:?}");

        // One hint short of everything: only the last is dropped.
        let all = everything();
        let bar = hints(all.chars().count() - 1);
        assert_eq!(bar, "j/k move  enter play  esc back  / filter  f search  s/F/i refine  tab server  Q quality  ? keys");
    }

    /// Narrower than the one hint being protected there is nothing left to protect, and
    /// it is handed over anyway rather than coming back empty.
    #[test]
    fn a_bar_too_narrow_for_even_that_still_says_something() {
        assert_eq!(hints(0), CATALOGUE);
        assert_eq!(hints(3), CATALOGUE);
    }

    /// The server goes up by kind at once and by name once it has said, written the way
    /// the server list writes it.
    #[test]
    fn the_header_ends_with_the_server_in_use() {
        let (mut app, _rx) = crate::app::fixtures::test_app();
        let said = |app: &App| -> String {
            tally(app)
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect()
        };
        assert!(said(&app).ends_with("  plex"), "{:?}", said(&app));

        app.server_name = Some("keiko".into());
        assert!(said(&app).ends_with("  keiko (plex)"), "{:?}", said(&app));
    }

    use super::*;
    use crate::details::Detail;
    use crate::media::{Player, User};

    /// What the panel would draw for a row: the fetched item where one has arrived, and
    /// what it is made of where the server said.
    fn drawn(listed: &Item, details: &Details) -> Vec<String> {
        let (item, contents) = described(listed, details);
        specs(item, contents)
    }

    fn hold(details: &mut Details, key: &str, item: Item, contents: Vec<Item>) {
        let detail = Detail {
            key: key.to_string(),
            item,
            contents,
        };
        details.insert(key.to_string(), detail);
    }

    /// A session is described by who is watching it and where they have got to, which is
    /// the whole reason it is on screen.
    #[test]
    fn a_session_says_who_is_watching_and_how_far_in_they_are() {
        let mut playing = Item {
            title: Some("Change".into()),
            kind: Some("track".into()),
            duration_ms: Some(295_454),
            offset_ms: Some(179_434),
            user: Some(User {
                name: Some("kotro".into()),
            }),
            player: Some(Player {
                title: Some("keiko".into()),
                product: Some("shelfmpv".into()),
                state: Some("playing".into()),
            }),
            ..Item::default()
        };
        assert_eq!(
            watching(&playing).as_deref(),
            Some("kotro · shelfmpv on keiko · playing · 2:59 / 4:55")
        );

        // A client that names itself and the machine it runs on the same thing says it once.
        playing.player.as_mut().expect("a player").title = Some("shelfmpv".into());
        assert_eq!(
            watching(&playing).as_deref(),
            Some("kotro · shelfmpv · playing · 2:59 / 4:55")
        );
    }

    /// Nothing in a library is being watched by anybody, so there is nothing to say - not
    /// even for a film somebody left half way through, which carries the same offset and
    /// duration a session does and would otherwise get a line claiming it was playing.
    #[test]
    fn a_library_row_has_nobody_watching_it() {
        let half_watched = Item {
            title: Some("Kassa".into()),
            duration_ms: Some(295_454),
            offset_ms: Some(179_434),
            ..Item::default()
        };
        assert!(watching(&half_watched).is_none());
    }

    /// The library's copy of what is playing looks the fuller of the two - it has the
    /// streams the session leaves out - and it is still the wrong answer. Its offset is the
    /// asking account's own, and it has never heard of whoever is watching.
    #[test]
    fn what_is_playing_is_not_described_by_the_librarys_copy_of_it() {
        let session = Item {
            id: Some("9499".into()),
            offset_ms: Some(179_434),
            player: Some(Player {
                state: Some("playing".into()),
                ..Player::default()
            }),
            ..Item::default()
        };
        let mut details = Details::default();
        hold(
            &mut details,
            "9499",
            Item {
                offset_ms: Some(0),
                studio: Some("4AD".into()),
                ..Item::default()
            },
            Vec::new(),
        );

        let (item, _) = described(&session, &details);
        assert_eq!(item.offset_ms, Some(179_434), "the session's own position");
        assert!(watching(item).is_some(), "still a session");
    }

    /// A playlist is the one container that counts what is on it without ever saying how
    /// much has been watched, so the `seen/total` line it would otherwise get says
    /// nothing at all. Smart is worth stating because such a playlist changes on its own.
    #[test]
    fn a_playlist_says_how_much_is_on_it() {
        let mut mix = Item {
            kind: Some("playlist".into()),
            playlist_kind: Some("audio".into()),
            leaves: Some(114),
            ..Item::default()
        };
        assert_eq!(facts(&mix), "playlist · 114 tracks");

        mix.smart = Some(true);
        assert_eq!(facts(&mix), "playlist · 114 tracks · smart");

        // A video playlist holds no tracks, and Plex names only these two kinds.
        mix.smart = None;
        mix.playlist_kind = Some("video".into());
        assert_eq!(facts(&mix), "playlist · 114 items");

        // An empty smart playlist is a real thing - "Fresh ❤️" on the server this was
        // written against - and a count of zero is worth less than saying nothing.
        let empty = Item {
            kind: Some("playlist".into()),
            leaves: Some(0),
            smart: Some(true),
            ..Item::default()
        };
        assert_eq!(facts(&empty), "playlist · smart");
    }

    /// A show counts what has been watched, and that reading must not be replaced by the
    /// bare total a playlist gets.
    #[test]
    fn a_show_still_says_how_much_of_it_has_been_watched() {
        let show = Item {
            kind: Some("show".into()),
            leaves: Some(24),
            played_leaves: Some(3),
            ..Item::default()
        };
        assert_eq!(facts(&show), "show · 3/24 watched");

        // Without a watched count it says neither, because "24 items" is not what a
        // season or a show is usefully described by.
        let season = Item {
            kind: Some("season".into()),
            leaves: Some(24),
            ..Item::default()
        };
        assert_eq!(facts(&season), "season");
    }

    #[test]
    fn nobody_controlling_us_takes_up_no_room() {
        assert!(controlling(&[]).is_none());
    }

    #[test]
    fn whoever_is_driving_from_elsewhere_is_named() {
        let one = controlling(&["Pixel 7".into()]).expect("a controller shows");
        assert!(one.content.contains("◉ Pixel 7"), "{}", one.content);

        let two = controlling(&["Pixel 7".into(), "Plex Web".into()]).expect("both show");
        assert!(two.content.contains("Pixel 7, Plex Web"), "{}", two.content);
    }

    #[test]
    fn durations_render_as_hours_and_minutes() {
        assert_eq!(format_ms(Some(90_000)), "1m");
        assert_eq!(format_ms(Some(3_600_000)), "1h00m");
        assert_eq!(format_ms(Some(5_400_000)), "1h30m");
        assert_eq!(format_ms(Some(96_720_000)), "26h52m");
    }

    #[test]
    fn missing_or_zero_durations_render_as_a_dash() {
        assert_eq!(format_ms(None), "-");
        assert_eq!(format_ms(Some(0)), "-");
        assert_eq!(format_ms(Some(-1)), "-");
    }

    /// One item, read the way the server sends it. The model no longer speaks Plex, so
    /// these fixtures go in through the parser that does - wrapped in the container the
    /// server would have put them in.
    fn parsed(json: &str) -> Item {
        crate::plex::Container::parse(&format!(r#"{{"MediaContainer":{{"Metadata":[{json}]}}}}"#))
            .expect("the fixture parses")
            .items
            .remove(0)
    }

    /// Read in the order someone would ask: how big the picture is, what shape and pace,
    /// what kind of picture, then what it is stored as and what it costs. Values taken
    /// verbatim from a 4K disc rip.
    #[test]
    fn the_spec_line_says_what_kind_of_picture_it_is() {
        let item: Item = parsed(
            r#"{"title":"Kassa","Media":[{"width":3840,"height":2160,"aspectRatio":1.78,
                "videoFrameRate":"24p","videoCodec":"hevc","audioCodec":"truehd",
                "audioChannels":8,"audioProfile":"dolby truehd + dolby atmos",
                "container":"mkv","bitrate":66831,
                "Part":[{"size":19655740256,"Stream":[
                    {"streamType":1,"codec":"hevc","DOVIPresent":true,"colorTrc":"smpte2084"}
                ]}]}]}"#,
        );

        assert_eq!(
            specs(&item, &[]),
            [
                "3840x2160",
                "1.78:1",
                "24p",
                "DoVi/HDR10",
                "hevc",
                // One fact said in three parts, so it stays one word.
                "truehd 7.1 Atmos",
                "mkv",
                "18.3 GiB",
                "66.8 Mbps",
            ]
        );
    }

    /// A music file is described by what a listener would ask about - depth, rate, layout -
    /// none of which is worth saying about a film's soundtrack. Values from a hi-res FLAC.
    #[test]
    fn a_track_is_described_by_what_matters_about_a_recording() {
        let track: Item = parsed(
            r#"{"title":"Vampire Empire","type":"track","Media":[{"audioCodec":"flac",
                "audioChannels":2,"container":"flac","bitrate":3037,
                "Part":[{"size":89579660,"Stream":[
                    {"streamType":2,"codec":"flac","bitDepth":24,"samplingRate":96000,
                     "audioChannelLayout":"stereo","selected":true}
                ]}]}]}"#,
        );

        assert_eq!(
            specs(&track, &[]),
            [
                "flac 24-bit 96 kHz stereo",
                // The container is not repeated: a FLAC file is named after its codec.
                "85.4 MiB",
                "3037 kbps",
            ]
        );
    }

    /// The same facts about a film would be noise, so they are left off it - and the
    /// container is said there, because `mkv` is not what the sound is.
    #[test]
    fn a_films_soundtrack_is_not_described_like_a_recording() {
        let film: Item = parsed(
            r#"{"title":"Kassa","type":"episode","Media":[{"width":3840,"height":2160,
                "videoCodec":"hevc","audioCodec":"truehd","container":"mkv",
                "audioProfile":"dolby truehd + dolby atmos","bitrate":66831,
                "Part":[{"size":19655740256,"Stream":[
                    {"streamType":1,"codec":"hevc","bitDepth":10,"DOVIPresent":true,
                     "colorTrc":"smpte2084"},
                    {"streamType":2,"codec":"ac3","audioChannelLayout":"5.1(side)"},
                    {"streamType":2,"codec":"truehd","bitDepth":24,"samplingRate":48000,
                     "audioChannelLayout":"7.1","selected":true}
                ]}]}]}"#,
        );

        assert_eq!(
            specs(&film, &[]),
            [
                "3840x2160",
                "DoVi/HDR10",
                // The depth here is the picture's, not the soundtrack's 24, and the
                // layout is the track that plays rather than the commentary above it.
                "hevc 10-bit",
                "truehd 7.1 Atmos",
                "mkv",
                "18.3 GiB",
                "66.8 Mbps",
            ]
        );
    }

    /// An album is not a file, but it is made of them, so where its tracks all say the
    /// same thing it can say what they are. Values from a real album, whose eleven tracks
    /// are one format throughout.
    #[test]
    fn an_album_is_described_by_what_its_tracks_turn_out_to_be() {
        let track = |depth: i64, rate: i64| -> Item {
            parsed(&format!(
                r#"{{"type":"track","Media":[{{"audioCodec":"flac","container":"flac",
                    "Part":[{{"Stream":[{{"streamType":2,"codec":"flac","bitDepth":{depth},
                        "samplingRate":{rate},"audioChannelLayout":"stereo"}}]}}]}}]}}"#
            ))
        };
        let album: Item =
            parsed(r#"{"title":"Mind Palace Music","type":"album","studio":"Carpark Records"}"#);

        let alike = vec![track(16, 44_100), track(16, 44_100), track(16, 44_100)];
        assert_eq!(
            specs(&album, &alike),
            ["flac 16-bit 44.1 kHz stereo", "Carpark Records"],
            "an album of one format can say what it is"
        );

        // A bonus track at another rate makes the album no single thing, and naming one
        // of the two would be a claim about the rest that is not true.
        let mixed = vec![track(16, 44_100), track(24, 96_000)];
        assert_eq!(
            specs(&album, &mixed),
            ["Carpark Records"],
            "no track speaks for the others"
        );
        assert_eq!(
            specs(&album, &[]),
            ["Carpark Records"],
            "and an album whose tracks have not arrived says only what it knows"
        );
    }

    /// The tracks reach the panel the same way the rest of a description does, through
    /// whatever has been fetched for the row the cursor is on.
    #[test]
    fn an_albums_tracks_reach_the_panel_once_they_have_been_fetched() {
        let listed: Item = parsed(
            r#"{"title":"Mind Palace Music","type":"album","ratingKey":"229",
                "studio":"Carpark Records"}"#,
        );
        let track: Item = parsed(
            r#"{"type":"track","Media":[{"audioCodec":"flac","container":"flac",
                "Part":[{"Stream":[{"streamType":2,"codec":"flac","bitDepth":24,
                    "samplingRate":96000,"audioChannelLayout":"stereo"}]}]}]}"#,
        );

        let mut details = Details::default();
        assert_eq!(
            drawn(&listed, &details),
            ["Carpark Records"],
            "the listing knows the label and nothing about the files"
        );

        hold(&mut details, "229", listed.clone(), vec![track]);
        assert_eq!(
            drawn(&listed, &details),
            ["flac 24-bit 96 kHz stereo", "Carpark Records"],
        );
    }

    /// An album has no file of its own, so there are no specifications to give. What it
    /// can say is who put it out - and the count of what is inside reaches the heading
    /// only once the whole album has been fetched, since no listing carries it.
    #[test]
    fn an_album_says_who_put_it_out_for_want_of_a_file() {
        let album: Item = parsed(
            r#"{"title":"Mind Palace Music","type":"album","year":2023,
                "studio":"Carpark Records","leafCount":11,"viewedLeafCount":7}"#,
        );

        assert_eq!(specs(&album, &[]), ["Carpark Records"]);
        assert!(
            facts(&album).contains("7/11 watched"),
            "the heading counts the tracks: {}",
            facts(&album)
        );

        let artist: Item = parsed(r#"{"title":"@","type":"artist"}"#);
        assert!(
            specs(&artist, &[]).is_empty(),
            "an artist has neither a file nor a label"
        );
    }

    /// ffmpeg names a layout in a way nobody says out loud, and a listing does not name it
    /// at all - so the stream is preferred, tidied, and counting is the fallback.
    #[test]
    fn a_layout_is_taken_from_the_stream_and_read_the_way_it_is_said() {
        let with = parsed;

        let sided = with(
            r#"{"Media":[{"audioCodec":"dca","audioChannels":6,"container":"mkv","Part":[{"Stream":[
                {"streamType":1,"codec":"h264"},
                {"streamType":2,"audioChannelLayout":"5.1(side)"}
            ]}]}]}"#,
        );
        assert!(
            specs(&sided, &[]).iter().any(|s| s == "dca 5.1"),
            "nobody says five point one side: {:?}",
            specs(&sided, &[])
        );

        let counted = with(
            r#"{"Media":[{"audioCodec":"dca","audioChannels":6,"container":"mkv",
                "Part":[{"Stream":[{"streamType":1,"codec":"h264"}]}]}]}"#,
        );
        assert!(
            specs(&counted, &[]).iter().any(|s| s == "dca 5.1"),
            "a listing gives only the count, which still comes to the same place: {:?}",
            specs(&counted, &[])
        );
    }

    /// Everything is optional, and anything the server did not say is left out rather than
    /// shown as a gap - including ordinary range, which is said by saying nothing.
    #[test]
    fn the_spec_line_leaves_out_what_the_server_did_not_say() {
        let sdr: Item = parsed(
            r#"{"title":"Murder by the Book","Media":[{"width":1920,"height":1080,
                "videoCodec":"h264","audioCodec":"aac","audioChannels":2,
                "container":"mkv","Part":[{"Stream":[
                    {"streamType":1,"codec":"h264","colorTrc":"bt709"}
                ]}]}]}"#,
        );
        assert_eq!(
            specs(&sdr, &[]),
            ["1920x1080", "h264", "aac stereo", "mkv"],
            "no aspect, pace, range, size or rate was reported, so none is invented"
        );

        let show: Item = parsed(r#"{"title":"Slow Horses"}"#);
        assert!(
            specs(&show, &[]).is_empty(),
            "a show has no file of its own to describe"
        );
    }

    /// The panel must say the same things wherever a row was reached from, so the fuller
    /// description wins once it arrives - and until it does, the listing still draws
    /// rather than the panel waiting on it.
    #[test]
    fn the_fullest_description_to_hand_is_the_one_drawn() {
        let listed: Item = parsed(
            r#"{"title":"Tony","ratingKey":"21192","Media":[{"width":3836,"height":2072,
                "videoCodec":"hevc","container":"mkv","Part":[{}]}]}"#,
        );
        let whole: Item = parsed(
            r#"{"title":"Tony","ratingKey":"21192","Media":[{"width":3836,"height":2072,
                "videoCodec":"hevc","container":"mkv","Part":[{"Stream":[
                    {"streamType":1,"DOVIPresent":true,"HDR10PlusPresent":true,
                     "colorTrc":"smpte2084"}
                ]}]}]}"#,
        );

        let mut details = Details::default();
        assert!(
            !drawn(&listed, &details).iter().any(|s| s == "DoVi/HDR10+"),
            "nothing has arrived yet, so the listing is what there is"
        );
        assert!(
            !drawn(&listed, &details).is_empty(),
            "and it draws rather than waiting"
        );

        hold(&mut details, "21192", whole, Vec::new());
        assert!(
            drawn(&listed, &details).iter().any(|s| s == "DoVi/HDR10+"),
            "once the whole item is here it is what the panel describes"
        );
    }

    /// Sizes and rates are read the way someone would say them, not as the raw counts the
    /// server sends.
    #[test]
    fn sizes_and_rates_are_read_the_way_they_are_spoken() {
        assert_eq!(bytes(19_655_740_256), "18.3 GiB");
        assert_eq!(bytes(786_432_000), "750 MiB");
        assert_eq!(
            bytes(1024 * 1024 * 1024),
            "1.0 GiB",
            "the turn happens at a gibibyte, not before it"
        );
        assert_eq!(
            bytes(9_625_332),
            "9.2 MiB",
            "a music file rounded to whole mebibytes says almost nothing"
        );

        assert_eq!(rate(66_831, false), "66.8 Mbps");
        assert_eq!(rate(1_000, false), "1.0 Mbps");
        assert_eq!(
            rate(320, false),
            "320 kbps",
            "a rate not worth calling a megabit is not called one"
        );
        assert_eq!(
            rate(3_037, true),
            "3037 kbps",
            "music is quoted in kilobits however many there are"
        );

        assert_eq!(hertz(44_100), "44.1 kHz");
        assert_eq!(hertz(96_000), "96 kHz", "a whole number needs no decimal");
        assert_eq!(hertz(48_000), "48 kHz");
    }

    #[test]
    fn facts_join_only_the_parts_that_exist() {
        let show = Item {
            kind: Some("show".into()),
            year: Some(2022),
            duration_ms: Some(3_600_000),
            leaves: Some(47),
            played_leaves: Some(46),
            ..Default::default()
        };
        assert_eq!(facts(&show), "show · 2022 · 1h00m · 46/47 watched");

        assert_eq!(facts(&Item::default()), "");
    }

    #[test]
    fn facts_omit_leaf_tallies_for_leaf_items() {
        let movie = Item {
            kind: Some("movie".into()),
            year: Some(1982),
            ..Default::default()
        };
        assert_eq!(facts(&movie), "movie · 1982");
    }

    #[test]
    fn markers_distinguish_partial_watched_and_unseen() {
        let partial = Item {
            duration_ms: Some(1000),
            offset_ms: Some(800),
            ..Default::default()
        };
        assert_eq!(marker(&partial).content, " 80% ");

        let watched = Item {
            play_count: Some(1),
            ..Default::default()
        };
        assert_eq!(marker(&watched).content, "   ✓ ");

        assert_eq!(marker(&Item::default()).content, "   • ");
    }

    #[test]
    fn a_zero_offset_is_unseen_rather_than_zero_percent() {
        let untouched = Item {
            duration_ms: Some(1000),
            offset_ms: Some(0),
            ..Default::default()
        };
        assert_eq!(marker(&untouched).content, "   • ");
    }
}
