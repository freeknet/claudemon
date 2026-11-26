// ============================================================================
// Module:       ui::chrome
// Description:  Everything around the table: the title bar with its tabs,
//               the KPI tiles, and the status line.
//
// Dependencies: ratatui, jiff (the clock); crate::app, crate::format
// ============================================================================

//! The frame's fixed parts.
//!
//! The tab positions are computed by [`tab_extents`] from the same strings
//! [`title`] draws, so a click maps to the tab under it without a frame
//! having been rendered.

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};

use super::theme::{self, ACCENT, AMBER, DIM, FAINT, GREEN, PANEL_BG, RED, TEXT};
use crate::app::{App, BINDINGS, Mode, View};
use crate::format;
use crate::snapshot::SessionState;

/// The brand at the left of the title bar.
const BRAND: &str = " ◆ claudemon ";

/// Each tab's label as drawn.
fn tab_label(index: usize, view: View) -> String {
    format!(" {} {} ", index + 1, view.label())
}

/// Each tab and the columns it covers, `[start, end)`, from the bar's left edge.
fn tab_extents() -> Vec<(View, u16, u16)> {
    let mut x = u16::try_from(BRAND.chars().count()).unwrap_or(0) + 1;
    View::ALL
        .iter()
        .enumerate()
        .map(|(index, view)| {
            let width = u16::try_from(tab_label(index, *view).chars().count()).unwrap_or(0);
            let extent = (*view, x, x + width);
            x += width;
            extent
        })
        .collect()
}

/// The tab at column `x` of the title bar at `area`.
pub(super) fn tab_at(area: Rect, x: u16) -> Option<View> {
    let x = x.checked_sub(area.x)?;
    tab_extents()
        .into_iter()
        .find(|(_, start, end)| (*start..*end).contains(&x))
        .map(|(view, _, _)| view)
}

/// The title bar: brand, tabs, then the clock and settings at the right.
pub(super) fn title(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let mut spans = vec![Span::styled(BRAND, theme::bold(ACCENT)), Span::raw(" ")];
    for (index, view) in View::ALL.iter().enumerate() {
        let style = if *view == app.view() {
            Style::new()
                .fg(PANEL_BG)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD)
        } else {
            theme::fg(DIM)
        };
        spans.push(Span::styled(tab_label(index, *view), style));
    }
    let left_width: usize = spans.iter().map(|span| span.content.chars().count()).sum();
    frame.render_widget(Paragraph::new(Line::from(spans)), area);

    let mut right = vec![Span::styled(
        format!(
            "{}  ·  {} window  ·  budget {}/min ",
            jiff::ZonedDateTime::now().strftime("%H:%M:%S"),
            format::window(app.window()),
            format::load(app.budget()),
        ),
        theme::fg(DIM),
    )];
    for (on, flag, color) in [
        (app.paused(), "paused", AMBER),
        (app.all(), "all", ACCENT),
        (app.bell(), "bell", ACCENT),
    ] {
        if on {
            right.insert(0, Span::styled(format!("[{flag}] "), theme::fg(color)));
        }
    }
    let right_width: usize = right.iter().map(|span| span.content.chars().count()).sum();
    if left_width + right_width + 2 <= usize::from(area.width) {
        frame.render_widget(
            Paragraph::new(Line::from(right)).alignment(Alignment::Right),
            area,
        );
    }
}

/// One KPI tile's content.
struct Tile {
    label: &'static str,
    value: String,
    color: Color,
    note: String,
}

/// The KPI tiles that fit the width, side by side.
pub(super) fn tiles(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let data = app.data();
    let sessions = &data.sessions;
    let count = |state| sessions.iter().filter(|s| s.state == state).count();
    let live = sessions.iter().filter(|s| s.state.is_live()).count();
    let load: f64 = sessions.iter().map(|s| s.load_per_min).sum();
    let hottest = sessions.iter().map(|s| s.load_per_min).fold(0.0, f64::max);
    let fresh: f64 = sessions.iter().map(|s| s.fresh_per_min).sum();
    let read: f64 = sessions.iter().map(|s| s.cache_read_per_min).sum();
    let spend: f64 = sessions.iter().map(|s| s.cost_per_hour).sum();
    let flagged: Vec<String> = sessions
        .iter()
        .filter(|s| app.over_budget(s.load_per_min))
        .map(|s| s.label())
        .collect();
    let totals = data.totals;

    let waiting = count(SessionState::Waiting);
    let mut sessions_note = format!(
        "{} busy · {} idle",
        count(SessionState::Busy),
        count(SessionState::Idle)
    );
    if waiting > 0 {
        sessions_note.push_str(&format!(" · {waiting} waiting"));
    }
    let all = [
        Tile {
            label: "SESSIONS",
            value: format!("{live} live"),
            color: TEXT,
            note: sessions_note,
        },
        Tile {
            label: "LOAD/MIN",
            value: format::load(load),
            color: theme::burn(hottest, app.budget()),
            note: format!(
                "fresh {} · read {}",
                format::load(fresh),
                format::load(read)
            ),
        },
        Tile {
            label: "SPEND/HOUR",
            value: format::dollars(spend),
            color: AMBER,
            note: "est. at current burn".to_owned(),
        },
        Tile {
            label: "TODAY",
            value: format::dollars(totals.today.cost),
            color: TEXT,
            note: format!(
                "{} load · {} req",
                format::load(totals.today.load),
                totals.today.requests
            ),
        },
        Tile {
            label: "THIS MONTH",
            value: format::dollars(totals.month.cost),
            color: TEXT,
            note: format!(
                "{} load · {} req",
                format::load(totals.month.load),
                totals.month.requests
            ),
        },
        Tile {
            label: "OVER BUDGET",
            value: flagged.len().to_string(),
            color: if flagged.is_empty() { GREEN } else { RED },
            note: flagged.first().map_or_else(
                || format!("budget {}/min", format::load(app.budget())),
                |first| match flagged.len() {
                    1 => first.clone(),
                    n => format!("{first} +{}", n - 1),
                },
            ),
        },
    ];
    let shown: Vec<&Tile> = if area.width >= 132 {
        all.iter().collect()
    } else if area.width >= 88 {
        all.iter().take(4).collect()
    } else {
        all.iter().skip(1).take(3).collect()
    };
    let width = area.width / u16::try_from(shown.len().max(1)).unwrap_or(1);
    for (index, tile) in shown.into_iter().enumerate() {
        let x = area.x + width * u16::try_from(index).unwrap_or(0);
        let rect = Rect {
            x,
            width: width.saturating_sub(1),
            height: area.height.saturating_sub(1),
            ..area
        };
        let block = Block::new()
            .borders(Borders::LEFT)
            .border_type(BorderType::Thick)
            .border_style(theme::fg(tile.color));
        let inner = block.inner(rect);
        frame.render_widget(block, rect);
        let room = usize::from(inner.width.saturating_sub(1));
        let lines = vec![
            Line::from(Span::styled(format!(" {}", tile.label), theme::heading())),
            Line::from(Span::styled(
                format!(" {}", format::truncate(&tile.value, room)),
                theme::bold(tile.color),
            )),
            Line::from(Span::styled(
                format!(" {}", format::truncate(&tile.note, room)),
                theme::fg(DIM),
            )),
        ];
        frame.render_widget(Paragraph::new(lines), inner);
    }
}

/// The status line: the filter prompt, or key hints and a message.
pub(super) fn status(frame: &mut Frame<'_>, area: Rect, app: &App) {
    if app.mode() == Mode::Filter {
        let line = Line::from(vec![
            Span::styled(" / ", theme::bold(ACCENT)),
            Span::styled(app.filter().to_owned(), theme::fg(TEXT)),
            Span::styled("▌", theme::fg(ACCENT)),
            Span::styled("   enter keep · esc clear · ^U erase", theme::fg(FAINT)),
        ]);
        frame.render_widget(Paragraph::new(line), area);
        return;
    }

    let (note, note_style) = status_note(app);
    let note_width = note.chars().count() + 2;
    let room = usize::from(area.width).saturating_sub(note_width);
    let mut spans = vec![Span::raw(" ")];
    let mut used = 1;
    for hint in BINDINGS.iter().filter_map(|binding| binding.hint) {
        if !hint.status {
            continue;
        }
        let width = hint.key.chars().count() + hint.does.chars().count() + 3;
        if used + width > room {
            break;
        }
        spans.push(Span::styled(hint.key, theme::bold(ACCENT)));
        spans.push(Span::styled(format!(" {}  ", hint.does), theme::fg(DIM)));
        used += width;
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(format!("{note} "), note_style)))
            .alignment(Alignment::Right),
        area,
    );
}

/// The right side of the status line: a fresh message, else the budget state.
fn status_note(app: &App) -> (String, Style) {
    if let Some(message) = app.message() {
        return (message.to_owned(), theme::fg(ACCENT));
    }
    let flagged: Vec<String> = app
        .data()
        .sessions
        .iter()
        .filter(|s| app.over_budget(s.load_per_min))
        .map(|s| s.label())
        .collect();
    match flagged.first() {
        None => (
            format!("nothing over {}/min", format::load(app.budget())),
            theme::fg(FAINT),
        ),
        Some(first) => {
            let more = match flagged.len() {
                1 => String::new(),
                n => format!(" +{}", n - 1),
            };
            (
                format!("▲ over budget: {}{more}", format::truncate(first, 28)),
                theme::bold(RED),
            )
        }
    }
}
