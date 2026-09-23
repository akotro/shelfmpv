use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, Borders, Clear, LineGauge, List, ListItem, Padding, Paragraph, Wrap,
};
use ratatui::Frame;

use super::theme;
use crate::app::App;
use crate::plex::models::Metadata;
use crate::screen::{Pick, Row, Screen};

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
/// The bar cannot hold every key and truncates from the right, so the three that
/// refine a library are named together and `?` carries the full list.
const HINTS: &str =
    "j/k move  enter play  esc back  / filter  f search  s/F/i refine  tab server  ? keys  q quit";

/// Share of the detail pane the artwork may take, and a ceiling so a tall terminal does
/// not turn the poster into a billboard.
const POSTER_SHARE: u16 = 45;
const POSTER_MAX: u16 = 20;

const KEYS: [(&str, &str); 18] = [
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
    ("w", "toggle watched"),
    ("r", "refresh this screen"),
    ("tab", "switch server"),
    ("< / >", "previous / next episode (in mpv)"),
    ("space", "play / pause (in mpv)"),
    ("q", "quit"),
    ("?", "this help"),
    ("any key", "close this help"),
];

pub fn draw(frame: &mut Frame, app: &mut App) {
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

    if app.help {
        draw_help(frame, body);
    }
}

fn draw_header(frame: &mut Frame, app: &App, area: Rect) {
    let mut spans = vec![Span::styled("▌ ", Style::new().fg(theme::ACCENT))];
    let last = app.stack.len().saturating_sub(1);
    for (depth, screen) in app.stack.iter().enumerate() {
        if depth > 0 {
            spans.push(Span::styled(" › ", Style::new().fg(theme::FAINT)));
        }
        let style = match depth == last {
            true => Style::new().fg(theme::TEXT).bold(),
            false => Style::new().fg(theme::MUTED),
        };
        spans.push(Span::styled(screen.title.as_str(), style));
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
}

/// Who is driving from elsewhere, how much of the current screen is on show, and the
/// spinner while more is on its way.
fn tally(app: &App) -> Line<'static> {
    let mut spans = Vec::new();
    let controllers = app
        .cast
        .as_ref()
        .map(|cast| cast.controllers())
        .unwrap_or_default();
    spans.extend(controlling(&controllers));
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
        Row::Server { name, current, .. } => Line::from(vec![
            Span::styled(
                if *current { "* " } else { "  " },
                Style::default().fg(theme::ACCENT),
            ),
            Span::raw(name.clone()),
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

fn marker(item: &Metadata) -> Span<'static> {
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
        Some(Row::Item(item)) => item.rating_key.clone(),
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

    if let Some(Row::Item(item)) = app.screen().and_then(|s| s.selected()) {
        draw_facts(frame, item, rest);
    }
    if let Some(key) = &key {
        app.posters.draw(frame, key, art);
    }
}

fn draw_facts(frame: &mut Frame, item: &Metadata, area: Rect) {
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
    if let Some(media) = item.best_media() {
        let specs: Vec<String> = [
            media
                .width
                .zip(media.height)
                .map(|(w, h)| format!("{w}x{h}")),
            media.video_codec.clone(),
            media.audio_codec.clone(),
            media.container.clone(),
        ]
        .into_iter()
        .flatten()
        .collect();
        if !specs.is_empty() {
            lines.push(Line::default());
            lines.push(Line::styled(
                specs.join("  "),
                Style::new().fg(theme::FAINT),
            ));
        }
    }
    frame.render_widget(
        Paragraph::new(Text::from(lines)).wrap(Wrap { trim: false }),
        body,
    );
}

/// The show an episode belongs to, with its place in the run. Nothing for anything else.
fn context(item: &Metadata) -> Option<String> {
    let show = item.grandparent_title.as_deref()?;
    match (item.parent_index, item.index) {
        (Some(season), Some(episode)) => Some(format!("{show} · S{season:02}E{episode:02}")),
        _ => Some(show.to_string()),
    }
}

fn remaining(item: &Metadata) -> Option<i64> {
    Some(item.duration? - item.view_offset.unwrap_or(0))
}

fn facts(item: &Metadata) -> String {
    let mut parts = Vec::new();
    if let Some(kind) = item.kind.as_deref() {
        parts.push(kind.to_string());
    }
    if let Some(year) = item.year {
        parts.push(year.to_string());
    }
    if item.duration.is_some() {
        parts.push(format_ms(item.duration));
    }
    match (item.viewed_leaf_count, item.leaf_count) {
        (Some(seen), Some(total)) if total > 0 => parts.push(format!("{seen}/{total} watched")),
        _ => {}
    }
    parts.join(" · ")
}

fn draw_status(frame: &mut Frame, app: &App, area: Rect) {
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
            format!(" {HINTS}"),
            Style::new().fg(theme::FAINT),
        )),
    };
    frame.render_widget(Paragraph::new(line), area);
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
    use super::*;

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

    #[test]
    fn facts_join_only_the_parts_that_exist() {
        let show = Metadata {
            kind: Some("show".into()),
            year: Some(2022),
            duration: Some(3_600_000),
            leaf_count: Some(47),
            viewed_leaf_count: Some(46),
            ..Default::default()
        };
        assert_eq!(facts(&show), "show · 2022 · 1h00m · 46/47 watched");

        assert_eq!(facts(&Metadata::default()), "");
    }

    #[test]
    fn facts_omit_leaf_tallies_for_leaf_items() {
        let movie = Metadata {
            kind: Some("movie".into()),
            year: Some(1982),
            ..Default::default()
        };
        assert_eq!(facts(&movie), "movie · 1982");
    }

    #[test]
    fn markers_distinguish_partial_watched_and_unseen() {
        let partial = Metadata {
            duration: Some(1000),
            view_offset: Some(800),
            ..Default::default()
        };
        assert_eq!(marker(&partial).content, " 80% ");

        let watched = Metadata {
            view_count: Some(1),
            ..Default::default()
        };
        assert_eq!(marker(&watched).content, "   ✓ ");

        assert_eq!(marker(&Metadata::default()).content, "   • ");
    }

    #[test]
    fn a_zero_offset_is_unseen_rather_than_zero_percent() {
        let untouched = Metadata {
            duration: Some(1000),
            view_offset: Some(0),
            ..Default::default()
        };
        assert_eq!(marker(&untouched).content, "   • ");
    }
}
