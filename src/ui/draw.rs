use ratatui::buffer::{Buffer, CellDiffOption, CellWidth};
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, Borders, Clear, LineGauge, List, ListItem, Padding, Paragraph, Wrap,
};
use ratatui::Frame;

use super::theme;
use crate::app::{App, Hits, Version};
use crate::details::Details;
use crate::media::{Item, Kind, Media, Stream};
use crate::screen::{Pick, Row, Screen};

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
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

const CATALOGUE: &str = "? keys";

const GAP: &str = "  ";

/// Before the row under the cursor.
const MARK: &str = "▌ ";

const POSTER_SHARE: u16 = 45;
const POSTER_MAX: u16 = 20;

const LOGS_MARGIN: u16 = 2;

const KEYS: [(&str, &str); 22] = [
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
    ("p", "pin home libraries"),
    ("J / K", "reorder home libraries"),
    ("m", "switch home layout"),
    ("r", "refresh this screen"),
    ("tab", "switch server"),
    ("Q", "picture quality"),
    ("L", "logs"),
    ("< / >", "previous / next episode (in mpv)"),
    ("space", "play / pause (in mpv)"),
    ("q", "quit"),
    ("?", "this help"),
];

pub fn draw(frame: &mut Frame, app: &mut App) {
    app.hits = Hits::default();
    theme::set(app.backend());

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
        draw_help(frame);
    }
    draw_versions(frame, app);
    skip_after_vs16(frame.buffer_mut());
}

// ponytail: ratatui-core 0.1.2 writes the column after a VS16 emoji such as ❤️ without
// moving the cursor first, which shifts the rest of the row on terminals that draw the
// emoji two wide (kitty, ghostty) and strands its last character. A skipped column forces
// the move. Drop this once a ratatui-core release has upstream's fix.
fn skip_after_vs16(buffer: &mut Buffer) {
    for i in 1..buffer.content.len() {
        if buffer.content[i - 1].symbol().contains('\u{FE0F}') {
            buffer.content[i].diff_option = CellDiffOption::Skip;
        }
    }
}

const LOGO: [&str; 6] = [
    "███████╗██╗  ██╗███████╗██╗     ███████╗███╗   ███╗██████╗ ██╗   ██╗",
    "██╔════╝██║  ██║██╔════╝██║     ██╔════╝████╗ ████║██╔══██╗██║   ██║",
    "███████╗███████║█████╗  ██║     █████╗  ██╔████╔██║██████╔╝██║   ██║",
    "╚════██║██╔══██║██╔══╝  ██║     ██╔══╝  ██║╚██╔╝██║██╔═══╝ ╚██╗ ██╔╝",
    "███████║██║  ██║███████╗███████╗██║     ██║ ╚═╝ ██║██║      ╚████╔╝ ",
    "╚══════╝╚═╝  ╚═╝╚══════╝╚══════╝╚═╝     ╚═╝     ╚═╝╚═╝       ╚═══╝  ",
];

pub fn splash(frame: &mut Frame, tick: usize, logo: bool) {
    let [header, body] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(frame.area());
    let accent = Style::new().fg(theme::accent());
    frame.render_widget(Paragraph::new(Line::styled("▌ ", accent)), header);
    frame.render_widget(
        Paragraph::new(
            Line::styled(format!("{} ", SPINNER[tick % SPINNER.len()]), accent).right_aligned(),
        ),
        header,
    );
    if !logo {
        return;
    }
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
        .border_style(Style::new().fg(theme::rule()))
        .title(Span::styled(title, Style::new().fg(theme::accent()).bold()))
        .padding(Padding::new(1, 1, 0, 0));

    let records = app.logs.all();
    let lines: Vec<Line> = match records.is_empty() {
        true => vec![Line::styled(
            "nothing logged yet",
            Style::new().fg(theme::FAINT),
        )],
        false => records.iter().map(log_line).collect(),
    };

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
        tracing::Level::WARN => ("warn ", theme::accent()),
        tracing::Level::INFO => ("info ", theme::TEXT),
        tracing::Level::DEBUG => ("debug", theme::MUTED),
        tracing::Level::TRACE => ("trace", theme::FAINT),
    };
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

fn ago(since: std::time::Duration) -> String {
    let seconds = since.as_secs();
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m", seconds / 60),
        _ => format!("{}h", seconds / 3600),
    }
}

fn draw_header(frame: &mut Frame, app: &mut App, area: Rect) {
    let mut spans = vec![Span::styled("▌ ", Style::new().fg(theme::accent()))];
    let last = app.stack.len().saturating_sub(1);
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
            Style::new().fg(theme::accent()),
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
            let x = crumbs.x + column;
            let width = width.min(crumbs.right().saturating_sub(x));
            (width > 0).then_some((Rect::new(x, crumbs.y, width, 1), depth))
        })
        .collect();
}

fn tally(app: &App) -> Line<'static> {
    let mut spans = Vec::new();
    let controllers = app
        .cast
        .as_ref()
        .map(|cast| cast.controllers())
        .unwrap_or_default();
    spans.extend(controlling(&controllers));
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
            Style::new().fg(theme::accent()),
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
    let kind = app.backend();
    spans.push(Span::styled("  ", Style::new()));
    match app.server_name() {
        Some(name) => {
            spans.push(Span::styled(
                name.to_string(),
                Style::new().fg(theme::MUTED),
            ));
            if let Some(screen) = app
                .asked_again()
                .filter(|screen| !screen.missing.is_empty())
            {
                spans.push(Span::styled(
                    format!(" without {}", screen.missing.join(", ")),
                    Style::new().fg(theme::ERROR),
                ));
            }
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

fn controlling(names: &[String]) -> Option<Span<'static>> {
    match names {
        [] => None,
        names => Some(Span::styled(
            format!("◉ {}  ", names.join(", ")),
            Style::new().fg(theme::accent()),
        )),
    }
}

fn draw_help(frame: &mut Frame) {
    let area = frame.area();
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
                Span::styled(format!(" {keys:>15}  "), Style::new().fg(theme::accent())),
                Span::styled(*what, Style::new().fg(theme::TEXT)),
            ])
        })
        .collect();

    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .border_style(Style::new().fg(theme::rule()))
                .title(Span::styled(
                    " keys ",
                    Style::new().fg(theme::accent()).bold(),
                ))
                .title_bottom(Span::styled(
                    " any key: close this help ",
                    Style::new().fg(theme::FAINT),
                )),
        ),
        popup,
    );
}

fn draw_versions(frame: &mut Frame, app: &mut App) {
    let Some(versions) = app.versions.as_mut() else {
        return;
    };
    let lines: Vec<Line> = versions.lines.iter().map(version_line).collect();
    let title = format!(" {} ", versions.lines[0].item.display_title());
    let title = Span::styled(title, Style::new().fg(theme::accent()).bold());
    let keys = Span::styled(" enter: play  esc: close ", Style::new().fg(theme::FAINT));
    let widest = lines
        .iter()
        .map(|line| line.width() + Span::raw(MARK).width());
    let widest = widest
        .max()
        .unwrap_or(0)
        .max(title.width())
        .max(keys.width());
    // Laying it out cuts what does not fit the frame.
    let popup = frame.area().centered(
        Constraint::Length(widest as u16 + 2),
        Constraint::Length(lines.len() as u16 + 2),
    );
    let block = Block::bordered()
        .border_style(Style::new().fg(theme::rule()))
        .title(title)
        .title_bottom(keys);

    frame.render_widget(Clear, popup);
    frame.render_stateful_widget(cursored(lines).block(block), popup, &mut versions.state);
    app.hits.versions = popup;
}

fn version_line(version: &Version) -> Line<'static> {
    let item = &version.item;
    let mut about = version.place.clone();
    if let Some(media) = item.best_media() {
        let size: Option<i64> = media.parts.iter().map(|part| part.size).sum();
        let picture = [
            resolution(media),
            media.video_codec.clone(),
            item.video_stream().and_then(|stream| stream.range.clone()),
        ];
        let sound = [
            media.audio_codec.clone(),
            media.bitrate.map(|kbps| rate(kbps, true)),
        ];
        match Kind::of(item) {
            Kind::Video => about.extend(picture.into_iter().flatten()),
            Kind::Music => about.extend(sound.into_iter().flatten()),
        }
        about.extend(size.filter(|size| *size > 0).map(bytes));
    }
    Line::from(vec![
        marker(item),
        Span::styled(about.join(" · "), Style::new().fg(theme::TEXT)),
    ])
}

fn draw_list(frame: &mut Frame, app: &mut App, area: Rect) {
    let Some(screen) = app.stack.last() else {
        frame.render_widget(
            Paragraph::new(Line::styled("  loading", Style::new().fg(theme::FAINT))),
            area,
        );
        return;
    };

    let Screen { rows, view, .. } = screen;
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

    let mut state = screen.state;
    // Naming every row of a whole library on each frame is slow. The list keeps the cursor in
    // sight, so no row further from it than this is drawn.
    let cursor = state.selected().unwrap_or_default();
    let near = |at: usize| at.abs_diff(cursor) < area.height as usize;
    let width = area.width.saturating_sub(4) as usize;
    let mixed = app.is_mixed();

    let items: Vec<ListItem> = view
        .iter()
        .enumerate()
        .map(|(at, &index)| {
            let line = match &rows[index] {
                Row::Item(item) if mixed && near(at) => {
                    named_line(item, app.sharing(item).join(" · "), width)
                }
                row => row_line(row),
            };
            ListItem::new(line)
        })
        .collect();
    let list = cursored(items).block(Block::new().padding(Padding::new(1, 1, 0, 0)));

    frame.render_stateful_widget(list, area, &mut state);

    // Read back after rendering: the list scrolls the offset while it draws, so this is
    // the only moment the offset is the one actually drawn.
    let first = state.offset();
    app.hits.list = area;
    app.hits.first = first;
    if let Some(screen) = app.stack.last_mut() {
        screen.state = state;
    }
}

fn cursored<'a>(rows: Vec<impl Into<ListItem<'a>>>) -> List<'a> {
    List::new(rows)
        .highlight_style(Style::new().bg(theme::surface()).fg(theme::accent()).bold())
        .highlight_symbol(MARK)
}

/// An item with the names of its servers at the right edge of `width` columns.
fn named_line(item: &Item, names: String, width: usize) -> Line<'static> {
    let marker = marker(item);
    let names = shortened(names, width / 2);
    let room = width.saturating_sub(marker.width() + columns(&names));
    let title = shortened(item.display_title(), room.saturating_sub(GAP.len()));
    // `Line` places the next span by this width, even where the title takes more columns.
    let gap = " ".repeat(room.saturating_sub(Span::raw(&title).width()));
    Line::from(vec![
        marker,
        Span::styled(title + &gap, Style::new().fg(theme::TEXT)),
        Span::styled(names, Style::new().fg(theme::FAINT)),
    ])
}

/// As the buffer counts them, which for some text is not what `Span::width` says.
fn columns(text: &str) -> usize {
    Span::raw(text)
        .styled_graphemes(Style::new())
        .map(|grapheme| grapheme.symbol.cell_width() as usize)
        .sum()
}

fn shortened(text: String, room: usize) -> String {
    if columns(&text) <= room {
        return text;
    }
    let mut taken = 0;
    Span::raw(text)
        .styled_graphemes(Style::new())
        .map(|grapheme| grapheme.symbol)
        .take_while(|symbol| {
            taken += symbol.cell_width() as usize;
            taken < room
        })
        .chain(["…"])
        .collect()
}

fn row_line(row: &Row) -> Line<'_> {
    match row {
        Row::Header { key, .. } => Line::from(vec![
            Span::styled(
                row.label().to_uppercase(),
                Style::new().fg(theme::accent()).bold(),
            ),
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
                Style::default().fg(theme::accent()),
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
                Style::default().fg(theme::accent()),
            ),
            Span::styled(title.as_str(), Style::new().fg(theme::TEXT)),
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
            Style::new().fg(theme::accent()),
        ),
        None if item.is_watched() => Span::styled("   ✓ ", Style::new().fg(theme::WATCHED)),
        None => Span::styled("   • ", Style::new().fg(theme::FAINT)),
    }
}

fn draw_detail(frame: &mut Frame, app: &mut App, area: Rect) {
    let panel = Block::new()
        .borders(Borders::LEFT)
        .border_style(Style::new().fg(theme::rule()))
        .padding(Padding::new(2, 1, 0, 0));
    let inner = panel.inner(area);
    frame.render_widget(panel, area);

    let key = match app.screen().and_then(|s| s.selected()) {
        Some(Row::Item(item)) => item.key(),
        _ => None,
    };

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
        draw_facts(frame, item, contents, &app.sharing(listed), rest);
    }
    if let Some(key) = &key {
        app.posters.draw(frame, key, art);
    }
}

fn draw_facts(frame: &mut Frame, item: &Item, contents: &[Item], servers: &[&str], area: Rect) {
    let mut heading = Vec::new();
    if let Some(context) = context(item) {
        heading.push(Line::styled(context, Style::new().fg(theme::accent())));
    }
    heading.push(Line::styled(
        item.title.clone().unwrap_or_else(|| "Untitled".to_string()),
        Style::new().fg(theme::TEXT).bold(),
    ));
    let shared_by = match servers {
        [] => String::new(),
        _ => format!("on {}", servers.join(" · ")),
    };
    for line in [
        facts(item),
        item.ratings.join(" · "),
        item.genres.join(" · "),
        shared_by,
    ] {
        if !line.is_empty() {
            heading.push(Line::styled(line, Style::new().fg(theme::MUTED)));
        }
    }
    let specs = specs(item, contents);
    if !specs.is_empty() {
        heading.push(Line::styled(
            specs.join("  "),
            Style::new().fg(theme::FAINT),
        ));
    }
    if let Some(watching) = watching(item) {
        heading.push(Line::styled(watching, Style::new().fg(theme::accent())));
    }

    let heading = Paragraph::new(Text::from(heading)).wrap(Wrap { trim: false });
    let progress = item.progress().filter(|p| *p > 0.0);
    let [top, bar, body] = Layout::vertical([
        Constraint::Length(heading.line_count(area.width) as u16 + 1),
        Constraint::Length(if progress.is_some() { 2 } else { 0 }),
        Constraint::Min(0),
    ])
    .areas(area);

    frame.render_widget(heading, top);

    if let Some(progress) = progress {
        let [line, _] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(bar);
        frame.render_widget(
            LineGauge::default()
                .filled_symbol("━")
                .unfilled_symbol("─")
                .filled_style(Style::new().fg(theme::accent()))
                .unfilled_style(Style::new().fg(theme::rule()))
                .label(Span::styled(
                    format!(" {} left", format_ms(remaining(item))),
                    Style::new().fg(theme::MUTED),
                ))
                .ratio(progress.clamp(0.0, 1.0)),
            line,
        );
    }

    let mut lines = Vec::new();
    if let Some(tagline) = item.tagline.as_deref().filter(|s| !s.is_empty()) {
        lines.push(Line::styled(
            tagline.to_string(),
            Style::new().fg(theme::MUTED).italic(),
        ));
        lines.push(Line::default());
    }
    if let Some(summary) = item.summary.as_deref().filter(|s| !s.is_empty()) {
        lines.push(Line::styled(
            summary.to_string(),
            Style::new().fg(theme::TEXT),
        ));
    }
    let credits = credits(item);
    if !credits.is_empty() {
        lines.push(Line::default());
        lines.extend(credits.into_iter().map(|(label, names)| {
            Line::from(vec![
                Span::styled(format!("{label} "), Style::new().fg(theme::MUTED)),
                Span::styled(names, Style::new().fg(theme::TEXT)),
            ])
        }));
    }
    frame.render_widget(
        Paragraph::new(Text::from(lines)).wrap(Wrap { trim: false }),
        body,
    );
}

const CREDITED: usize = 6;

fn credits(item: &Item) -> Vec<(&'static str, String)> {
    let cast = item.cast.iter().map(|credit| match &credit.role {
        Some(role) => format!("{} ({role})", credit.name),
        None => credit.name.clone(),
    });
    [
        ("Directed by", listed(item.directors.iter().cloned())),
        ("Written by", listed(item.writers.iter().cloned())),
        ("Starring", listed(cast)),
    ]
    .into_iter()
    .filter(|(_, names)| !names.is_empty())
    .collect()
}

fn listed(names: impl ExactSizeIterator<Item = String>) -> String {
    let more = names.len() > CREDITED;
    let mut shown: Vec<String> = names.take(CREDITED).collect();
    if more {
        shown.push("…".into());
    }
    shown.join(", ")
}

fn described<'a>(listed: &'a Item, details: &'a Details) -> (&'a Item, &'a [Item]) {
    if listed.is_session() {
        return (listed, &[]);
    }
    match listed.key().and_then(|key| details.get(&key)) {
        Some(detail) => (&detail.item, &detail.contents),
        None => (listed, &[]),
    }
}

fn specs(item: &Item, contents: &[Item]) -> Vec<String> {
    let Some(media) = item.best_media() else {
        return [alike(contents), item.studio.clone()]
            .into_iter()
            .flatten()
            .collect();
    };
    let video = item.video_stream();
    let music = video.is_none();

    [
        resolution(media),
        media.aspect_ratio.map(|ratio| format!("{ratio:.2}:1")),
        media.frame_rate.clone(),
        video.and_then(|stream| stream.range.clone()),
        joined([
            media.video_codec.clone(),
            video.and_then(|stream| stream.bit_depth).map(bits),
        ]),
        sound(item, media, music),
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

fn resolution(media: &Media) -> Option<String> {
    let (width, height) = media.width.zip(media.height)?;
    Some(format!("{width}x{height}"))
}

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

fn alike(contents: &[Item]) -> Option<String> {
    let mut sounds = contents
        .iter()
        .map(|item| item.best_media().and_then(|media| sound(item, media, true)));
    let first = sounds.next().flatten()?;
    sounds
        .all(|other| other.as_deref() == Some(first.as_str()))
        .then_some(first)
}

// ffmpeg writes `5.1(side)` where a person writes `5.1`; a listing gives only a count.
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

fn hertz(hz: i64) -> String {
    let khz = hz as f64 / 1000.0;
    match khz.fract() == 0.0 {
        true => format!("{khz:.0} kHz"),
        false => format!("{khz:.1} kHz"),
    }
}

fn joined<const N: usize>(parts: [Option<String>; N]) -> Option<String> {
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    match parts.is_empty() {
        true => None,
        false => Some(parts.join(" ")),
    }
}

fn bytes(size: i64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    let size = size as f64;
    match size {
        size if size >= MIB * 1024.0 => format!("{:.1} GiB", size / (MIB * 1024.0)),
        size if size >= MIB * 100.0 => format!("{:.0} MiB", size / MIB),
        size => format!("{:.1} MiB", size / MIB),
    }
}

fn rate(kbps: i64, music: bool) -> String {
    match !music && kbps >= 1000 {
        true => format!("{:.1} Mbps", kbps as f64 / 1000.0),
        false => format!("{kbps} kbps"),
    }
}

fn context(item: &Item) -> Option<String> {
    let show = item.grandparent_title.as_deref()?;
    match (item.kind.as_deref(), item.parent_index, item.index) {
        (Some("episode"), Some(season), Some(episode)) => {
            Some(format!("{show} · S{season:02}E{episode:02}"))
        }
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
    match (item.kind.as_deref(), &item.released, item.year) {
        (Some("episode"), Some(aired), _) => parts.push(aired.clone()),
        (_, _, Some(year)) => parts.push(year.to_string()),
        _ => {}
    }
    if let Some(rating) = &item.content_rating {
        parts.push(rating.clone());
    }
    if item.duration_ms.is_some() {
        parts.push(format_ms(item.duration_ms));
    }
    match (item.played_leaves, item.leaves) {
        (Some(seen), Some(total)) if total > 0 => parts.push(format!("{seen}/{total} watched")),
        // Only a playlist counts leaves without ever saying how many were watched.
        (None, Some(total)) if total > 0 && item.kind.as_deref() == Some("playlist") => {
            parts.push(format!("{total} {}", holds(item)));
        }
        _ => {}
    }
    if item.smart == Some(true) {
        parts.push("smart".into());
    }
    parts.join(" · ")
}

fn watching(item: &Item) -> Option<String> {
    let player = item.player.as_ref()?;
    let mut parts = Vec::new();
    if let Some(who) = item.user.as_ref().and_then(|user| user.name.as_deref()) {
        parts.push(who.to_string());
    }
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
                Span::styled(format!(" {marker} "), Style::new().fg(theme::accent())),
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
                .filled_style(Style::new().fg(theme::accent()))
                .unfilled_style(Style::new().fg(theme::rule()))
                .label("")
                .ratio(ratio),
            bar,
        );
        return;
    }

    let bar = match (app.prompt.is_none(), app.status.is_none()) {
        (true, true) => Some(bar_line(app, area)),
        _ => None,
    };

    let line = match (&app.prompt, app.status_line()) {
        (Some(prompt), _) => Line::from(vec![
            Span::styled(
                format!(" {}", prompt.kind.sigil()),
                Style::new().fg(theme::accent()).bold(),
            ),
            Span::styled(prompt.text.as_str(), Style::new().fg(theme::TEXT)),
            Span::styled("▏", Style::new().fg(theme::accent())),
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

fn fitted(width: usize) -> Vec<(&'static str, KeyCode)> {
    if everything().chars().count() <= width {
        return HINTS.to_vec();
    }

    let mut room = width.saturating_sub(CATALOGUE.chars().count());
    let mut kept: Vec<(&'static str, KeyCode)> = Vec::new();
    for hint in HINTS.iter().filter(|(text, _)| *text != CATALOGUE) {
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

fn everything() -> String {
    spelled(&HINTS)
}

#[cfg(test)]
fn hints(width: usize) -> String {
    spelled(&fitted(width))
}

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
    #[test]
    fn a_bar_with_no_room_keeps_the_way_to_the_full_list() {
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

    #[test]
    fn what_fits_is_taken_from_the_front_and_the_catalogue_goes_last() {
        let bar = hints(40);
        assert!(bar.starts_with("j/k move  enter play"), "{bar:?}");
        assert!(!bar.contains("q quit"), "the tail is what goes: {bar:?}");

        let all = everything();
        let bar = hints(all.chars().count() - 1);
        assert_eq!(bar, "j/k move  enter play  esc back  / filter  f search  s/F/i refine  tab server  Q quality  ? keys");
    }

    #[test]
    fn a_bar_too_narrow_for_even_that_still_says_something() {
        assert_eq!(hints(0), CATALOGUE);
        assert_eq!(hints(3), CATALOGUE);
    }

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

        app.handle(crate::event::Msg::Named {
            base: "http://server:32400".into(),
            name: "keiko".into(),
        });
        assert!(said(&app).ends_with("  keiko (plex)"), "{:?}", said(&app));
    }

    use super::*;
    use crate::details::Detail;
    use crate::media::{Credit, Key, Player, User};

    fn drawn(listed: &Item, details: &Details) -> Vec<String> {
        let (item, contents) = described(listed, details);
        specs(item, contents)
    }

    fn hold(details: &mut Details, key: &str, item: Item, contents: Vec<Item>) {
        details.insert(Key::on_first(key), Detail { item, contents });
    }

    #[test]
    fn credits_name_the_first_few_and_say_when_there_are_more() {
        let item = Item {
            directors: vec!["Michael Mann".into()],
            cast: (1..=CREDITED + 1)
                .map(|n| Credit {
                    name: format!("Actor {n}"),
                    role: (n == 1).then(|| "Hanna".into()),
                })
                .collect(),
            ..Item::default()
        };
        let starring = (2..=CREDITED)
            .map(|n| format!(", Actor {n}"))
            .collect::<String>();
        assert_eq!(
            credits(&item),
            [
                ("Directed by", "Michael Mann".to_string()),
                ("Starring", format!("Actor 1 (Hanna){starring}, …")),
            ]
        );
    }

    #[test]
    fn an_episode_says_when_it_aired_and_a_movie_its_year() {
        let mut item = Item {
            kind: Some("episode".into()),
            year: Some(2024),
            released: Some("2024-03-02".into()),
            content_rating: Some("TV-MA".into()),
            ..Item::default()
        };
        assert_eq!(facts(&item), "episode · 2024-03-02 · TV-MA");
        item.kind = Some("movie".into());
        assert_eq!(facts(&item), "movie · 2024 · TV-MA");
    }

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

        playing.player.as_mut().expect("a player").title = Some("shelfmpv".into());
        assert_eq!(
            watching(&playing).as_deref(),
            Some("kotro · shelfmpv · playing · 2:59 / 4:55")
        );
    }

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

        mix.smart = None;
        mix.playlist_kind = Some("video".into());
        assert_eq!(facts(&mix), "playlist · 114 items");

        let empty = Item {
            kind: Some("playlist".into()),
            leaves: Some(0),
            smart: Some(true),
            ..Item::default()
        };
        assert_eq!(facts(&empty), "playlist · smart");
    }

    #[test]
    fn a_show_still_says_how_much_of_it_has_been_watched() {
        let show = Item {
            kind: Some("show".into()),
            leaves: Some(24),
            played_leaves: Some(3),
            ..Item::default()
        };
        assert_eq!(facts(&show), "show · 3/24 watched");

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

    fn parsed(json: &str) -> Item {
        crate::plex::Container::parse(&format!(r#"{{"MediaContainer":{{"Metadata":[{json}]}}}}"#))
            .expect("the fixture parses")
            .items
            .remove(0)
    }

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
                "truehd 7.1 Atmos",
                "mkv",
                "18.3 GiB",
                "66.8 Mbps",
            ]
        );
    }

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
            ["flac 24-bit 96 kHz stereo", "85.4 MiB", "3037 kbps",]
        );
    }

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
                "hevc 10-bit",
                "truehd 7.1 Atmos",
                "mkv",
                "18.3 GiB",
                "66.8 Mbps",
            ]
        );
    }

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
    fn the_column_after_a_vs16_emoji_is_never_written() {
        let area = Rect::new(0, 0, 10, 1);
        let before = Buffer::with_lines(["abcdefghij"]);
        let mut after = Buffer::empty(area);
        after.set_string(0, 0, "\u{2764}\u{FE0F} Tracks", Style::new());
        skip_after_vs16(&mut after);

        let written: Vec<u16> = before.diff(&after).iter().map(|(x, _, _)| *x).collect();
        assert!(!written.contains(&1), "{written:?}");
        assert!(written.contains(&2), "{written:?}");
    }

    #[test]
    fn only_an_episode_is_numbered_by_season() {
        let item = |kind: &str| Item {
            kind: Some(kind.into()),
            grandparent_title: Some("Annahstasia".into()),
            parent_index: Some(1),
            index: Some(4),
            ..Default::default()
        };
        assert_eq!(
            context(&item("episode")).as_deref(),
            Some("Annahstasia · S01E04")
        );
        assert_eq!(context(&item("track")).as_deref(), Some("Annahstasia"));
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
