// ============================================================================
// Module:       ui::tables
// Description:  The main table for each view: sessions, projects, models,
//               and daily history, with columns that come and go by width.
//
// Dependencies: ratatui; crate::app, crate::format, crate::pricing;
//               ui::widgets for the table itself
// ============================================================================

//! The four tables.
//!
//! Each table lists its columns with the terminal width at which they
//! appear, most important first, so a narrow terminal drops the least
//! useful numbers rather than squeezing every column illegible. Names take
//! whatever width is left over.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Cell;

use super::theme::{self, ACCENT, AMBER, DIM, FAINT, RED, TEXT};
use super::widgets::{self, Column, DataTable};
use crate::app::{App, Sort, View};
use crate::format;
use crate::pricing;
use crate::snapshot::{SessionState, Snapshot, SourceHealth};

/// Draws the current view's table in a titled panel.
pub(super) fn draw(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let view = app.view();
    let inner = widgets::panel(frame, area, panel_title(app, view));
    let table = match view {
        View::Sessions => sessions(app, inner.width),
        View::Projects => projects(app, inner.width),
        View::Models => models(app, inner.width),
        View::History => history(app, inner.width),
        View::Sources => sources(app, inner.width),
    };
    table.draw(frame, inner);
}

/// The panel title: view, count, sort, and filter.
fn panel_title(app: &App, view: View) -> Line<'static> {
    let mut spans = vec![
        Span::styled(format!(" {} ", view.label()), theme::bold(TEXT)),
        Span::styled(format!("{} ", app.row_count(view)), theme::fg(DIM)),
    ];
    if matches!(view, View::Sessions | View::Projects) {
        let (sort, reversed) = app.sort();
        let arrow = if reversed { "↑" } else { "↓" };
        spans.push(Span::styled(
            format!("· by {} {arrow} ", sort.label()),
            theme::fg(FAINT),
        ));
    }
    if !app.filter().is_empty() {
        spans.push(Span::styled(
            format!("· filter “{}” ", app.filter()),
            theme::fg(ACCENT),
        ));
    }
    Line::from(spans)
}

/// The marker cell: over budget wins over the state, and a busy session
/// spins so activity is visible at a glance.
fn flag(over: bool, state: SessionState, ticks: u64) -> Cell<'static> {
    const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    if over {
        widgets::text_cell("▲", theme::bold(RED))
    } else if state == SessionState::Busy {
        let frame = SPINNER[usize::try_from(ticks % 10).unwrap_or(0)];
        widgets::text_cell(frame, theme::fg(theme::state(state)))
    } else {
        widgets::text_cell(theme::state_glyph(state), theme::fg(theme::state(state)))
    }
}

/// A sessions column and the width it needs to appear.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionColumn {
    Flag,
    Name,
    Project,
    Source,
    State,
    Load,
    Gauge,
    Spend,
    FiveHour,
    Today,
    Context,
    Model,
    Trend,
    Last,
}

/// Session columns with the inner width at which each appears.
const SESSION_COLUMNS: [(SessionColumn, u16); 14] = [
    (SessionColumn::Flag, 0),
    (SessionColumn::Name, 0),
    (SessionColumn::Project, 92),
    (SessionColumn::Source, 104),
    (SessionColumn::State, 0),
    (SessionColumn::Load, 0),
    (SessionColumn::Gauge, 0),
    (SessionColumn::Spend, 100),
    (SessionColumn::FiveHour, 118),
    (SessionColumn::Today, 128),
    (SessionColumn::Context, 140),
    (SessionColumn::Model, 156),
    (SessionColumn::Trend, 176),
    (SessionColumn::Last, 0),
];

/// The sessions table.
fn sessions(app: &App, width: u16) -> DataTable {
    // The source column only earns its width when there is more than one.
    let several_sources = app.data().sources.len() > 1;
    let source_width = app
        .data()
        .sources
        .iter()
        .map(|source| u16::try_from(source.name.chars().count()).unwrap_or(u16::MAX))
        .max()
        .unwrap_or(6)
        .clamp(6, 16);
    let shown: Vec<SessionColumn> = SESSION_COLUMNS
        .iter()
        .filter(|(column, at)| {
            width >= *at && (*column != SessionColumn::Source || several_sources)
        })
        .map(|(column, _)| *column)
        .collect();
    let fixed_width = |column: SessionColumn| match column {
        SessionColumn::Flag => 1,
        SessionColumn::Name | SessionColumn::Project => 0,
        SessionColumn::Source => source_width,
        SessionColumn::State => 7,
        SessionColumn::Load => 9,
        SessionColumn::Gauge => 8,
        SessionColumn::Spend | SessionColumn::FiveHour | SessionColumn::Today => 8,
        SessionColumn::Context => 9,
        SessionColumn::Model => 10,
        SessionColumn::Trend => 16,
        SessionColumn::Last => 6,
    };
    let fixed: u16 = shown.iter().map(|column| fixed_width(*column)).sum();
    let has_project = shown.contains(&SessionColumn::Project);
    let weights: &[u16] = if has_project { &[3, 2] } else { &[1] };
    let flexible = widgets::flex(width, fixed, shown.len(), weights);
    let name_width = flexible.first().copied().unwrap_or(16).max(12);
    let project_width = flexible.get(1).copied().unwrap_or(0).max(8);

    let columns = shown
        .iter()
        .map(|column| match column {
            SessionColumn::Flag => Column::left("", 1),
            SessionColumn::Name => Column::left("SESSION", name_width),
            SessionColumn::Project => Column::left("PROJECT", project_width),
            SessionColumn::Source => Column::left("SOURCE", source_width),
            SessionColumn::State => Column::left("STATE", 7),
            SessionColumn::Load => Column::right(sort_mark(app, Sort::Load, "LOAD/MIN"), 9),
            SessionColumn::Gauge => Column::left("", 8),
            SessionColumn::Spend => Column::right(sort_mark(app, Sort::Spend, "$/HOUR"), 8),
            SessionColumn::FiveHour => Column::right(sort_mark(app, Sort::FiveHour, "5H"), 8),
            SessionColumn::Today => Column::right(sort_mark(app, Sort::Today, "TODAY"), 8),
            SessionColumn::Context => Column::right(sort_mark(app, Sort::Context, "CTX"), 9),
            SessionColumn::Model => Column::left("MODEL", 10),
            SessionColumn::Trend => Column::left("TREND 20m", 16),
            SessionColumn::Last => Column::right(sort_mark(app, Sort::Recent, "LAST"), 6),
        })
        .collect();

    let rows = app
        .session_rows()
        .into_iter()
        .map(|session| {
            shown
                .iter()
                .map(|column| session_cell(*column, session, app, name_width, project_width))
                .collect()
        })
        .collect();
    let empty = if app.filter().is_empty() {
        Line::from(vec![
            Span::styled("no active sessions", theme::fg(DIM)),
            Span::styled(
                "  — start Claude Code, or press a to include ended ones",
                theme::fg(FAINT),
            ),
        ])
    } else {
        Line::from(Span::styled("nothing matches the filter", theme::fg(DIM)))
    };
    DataTable {
        columns,
        rows,
        selected: app.selected(View::Sessions),
        empty,
    }
}

/// One cell of the sessions table.
fn session_cell(
    column: SessionColumn,
    session: &Snapshot,
    app: &App,
    name_width: u16,
    project_width: u16,
) -> Cell<'static> {
    let budget = app.budget();
    let burn = theme::burn(session.load_per_min, budget);
    match column {
        SessionColumn::Flag => flag(
            app.over_budget(session.load_per_min),
            session.state,
            app.ticks(),
        ),
        SessionColumn::Name => {
            let color = match session.state {
                SessionState::Busy => ACCENT,
                SessionState::Ended => DIM,
                SessionState::Waiting | SessionState::Idle | SessionState::Live => TEXT,
            };
            widgets::text_cell(
                format::truncate(&session.label(), usize::from(name_width)),
                theme::fg(color),
            )
        }
        SessionColumn::Project => widgets::text_cell(
            format::truncate(&session.project, usize::from(project_width)),
            theme::fg(DIM),
        ),
        SessionColumn::Source => {
            widgets::text_cell(format::truncate(&session.source, 16), theme::fg(FAINT))
        }
        SessionColumn::State => widgets::text_cell(
            session.state.label(),
            theme::fg(theme::state(session.state)),
        ),
        SessionColumn::Load => widgets::number_cell(format::load(session.load_per_min), burn),
        SessionColumn::Gauge => widgets::spans_cell(widgets::gauge(
            session.load_per_min / budget.max(1.0),
            8,
            burn,
        )),
        SessionColumn::Spend => widgets::number_cell(
            format::dollars(session.cost_per_hour),
            if session.cost_per_hour > 0.0 {
                AMBER
            } else {
                FAINT
            },
        ),
        SessionColumn::FiveHour => widgets::number_cell(format::load(session.load_5h), DIM),
        SessionColumn::Today => widgets::number_cell(format::load(session.load_today), DIM),
        SessionColumn::Context => {
            let fraction = session.context_fraction();
            widgets::number_cell(
                format!(
                    "{} {:>2.0}%",
                    format::tokens(session.context),
                    (fraction * 100.0).min(99.0)
                ),
                theme::context(fraction),
            )
        }
        SessionColumn::Model => widgets::text_cell(
            session
                .model
                .as_deref()
                .map_or_else(|| "—".to_owned(), pricing::short_name),
            theme::fg(DIM),
        ),
        SessionColumn::Trend => widgets::text_cell(
            widgets::sparkline(&session.trend, 16),
            theme::fg(if session.load_per_min > 0.0 {
                burn
            } else {
                FAINT
            }),
        ),
        SessionColumn::Last => widgets::number_cell(format::age(session.last_seen_secs), DIM),
    }
}

/// `title` with an arrow when the table is sorted by `sort`.
fn sort_mark(app: &App, sort: Sort, title: &'static str) -> &'static str {
    let (current, reversed) = app.sort();
    if current != sort {
        return title;
    }
    // Static strings keep `Column` free of allocation; the set is small.
    match (title, reversed) {
        ("LOAD/MIN", false) => "LOAD/MIN▾",
        ("LOAD/MIN", true) => "LOAD/MIN▴",
        ("$/HOUR", false) => "$/HOUR▾",
        ("$/HOUR", true) => "$/HOUR▴",
        ("5H", false) => "5H▾",
        ("5H", true) => "5H▴",
        ("TODAY", false) => "TODAY▾",
        ("TODAY", true) => "TODAY▴",
        ("CTX", false) => "CTX▾",
        ("CTX", true) => "CTX▴",
        ("LAST", false) => "LAST▾",
        ("LAST", true) => "LAST▴",
        (other, _) => other,
    }
}

/// The projects table.
fn projects(app: &App, width: u16) -> DataTable {
    let wide = width >= 110;
    let widest = width >= 140;
    let mut columns = vec![
        Column::left("", 1),
        Column::left("PROJECT", 0),
        Column::right("SESS", 5),
        Column::right("BUSY", 5),
        Column::right(sort_mark(app, Sort::Load, "LOAD/MIN"), 9),
        Column::left("", 8),
        Column::right(sort_mark(app, Sort::Spend, "$/HOUR"), 8),
    ];
    if wide {
        columns.push(Column::right(sort_mark(app, Sort::FiveHour, "5H"), 8));
        columns.push(Column::right(sort_mark(app, Sort::Today, "TODAY"), 8));
    }
    if widest {
        columns.push(Column::right("READ/MIN", 9));
        columns.push(Column::right("$ TODAY", 8));
    }
    columns.push(Column::right(sort_mark(app, Sort::Recent, "LAST"), 6));
    let fixed: u16 = columns.iter().map(|column| column.width).sum();
    let name_width = widgets::flex(width, fixed, columns.len(), &[1])
        .first()
        .copied()
        .unwrap_or(16)
        .max(12);
    if let Some(column) = columns.get_mut(1) {
        column.width = name_width;
    }

    let budget = app.budget();
    let rows = app
        .project_rows()
        .into_iter()
        .map(|row| {
            let burn = theme::burn(row.load_per_min, budget);
            let marker = if row.flagged > 0 {
                widgets::text_cell("▲", theme::bold(RED))
            } else if row.busy > 0 {
                widgets::text_cell("●", theme::fg(theme::state(SessionState::Busy)))
            } else {
                widgets::text_cell("○", theme::fg(DIM))
            };
            let mut cells = vec![
                marker,
                widgets::text_cell(
                    format::truncate(&row.name, usize::from(name_width)),
                    theme::fg(TEXT),
                ),
                widgets::number_cell(row.sessions.to_string(), DIM),
                widgets::number_cell(row.busy.to_string(), theme::state(SessionState::Busy)),
                widgets::number_cell(format::load(row.load_per_min), burn),
                widgets::spans_cell(widgets::gauge(row.load_per_min / budget.max(1.0), 8, burn)),
                widgets::number_cell(format::dollars(row.cost_per_hour), AMBER),
            ];
            if wide {
                cells.push(widgets::number_cell(format::load(row.load_5h), DIM));
                cells.push(widgets::number_cell(format::load(row.load_today), DIM));
            }
            if widest {
                cells.push(widgets::number_cell(
                    format::load(row.cache_read_per_min),
                    DIM,
                ));
                cells.push(widgets::number_cell(format::dollars(row.cost_today), AMBER));
            }
            cells.push(widgets::number_cell(format::age(row.last_seen_secs), DIM));
            cells
        })
        .collect();
    DataTable {
        columns,
        rows,
        selected: app.selected(View::Projects),
        empty: Line::from(Span::styled(
            "no projects with visible sessions",
            theme::fg(DIM),
        )),
    }
}

/// The models table.
fn models(app: &App, width: u16) -> DataTable {
    let wide = width >= 100;
    let mut columns = vec![
        Column::left("MODEL", 0),
        Column::right("SESS", 5),
        Column::right("REQ/MO", 8),
        Column::right("TODAY", 8),
    ];
    if wide {
        columns.push(Column::right("WEEK", 8));
        columns.push(Column::right("MONTH", 8));
    }
    columns.push(Column::right("$ TODAY", 8));
    columns.push(Column::right("$ MONTH", 8));
    let show_share = width >= 84;
    if show_share {
        columns.push(Column::left("SHARE OF $ MONTH", 18));
    }
    if wide {
        columns.push(Column::right("$ ALL", 8));
    }
    let fixed: u16 = columns.iter().map(|column| column.width).sum();
    let name_width = widgets::flex(width, fixed, columns.len(), &[1])
        .first()
        .copied()
        .unwrap_or(14)
        .max(12);
    if let Some(column) = columns.first_mut() {
        column.width = name_width;
    }

    let rows_data = app.model_rows();
    let month_cost: f64 = rows_data.iter().map(|m| m.totals.month.cost).sum();
    let rows = rows_data
        .into_iter()
        .map(|model| {
            let totals = model.totals;
            let share = totals.month.cost / month_cost.max(f64::MIN_POSITIVE);
            let mut share_cell = widgets::gauge(share, 12, ACCENT);
            share_cell.push(Span::styled(
                format!(" {:>3.0}%", share * 100.0),
                theme::fg(DIM),
            ));
            let name = format!("{}  {}", pricing::short_name(&model.model), model.model);
            let mut cells = vec![
                widgets::text_cell(
                    format::truncate(&name, usize::from(name_width)),
                    theme::fg(TEXT),
                ),
                widgets::number_cell(model.sessions.to_string(), DIM),
                widgets::number_cell(totals.month.requests.to_string(), DIM),
                widgets::number_cell(format::load(totals.today.load), TEXT),
            ];
            if wide {
                cells.push(widgets::number_cell(format::load(totals.week.load), DIM));
                cells.push(widgets::number_cell(format::load(totals.month.load), DIM));
            }
            cells.push(widgets::number_cell(
                format::dollars(totals.today.cost),
                AMBER,
            ));
            cells.push(widgets::number_cell(
                format::dollars(totals.month.cost),
                AMBER,
            ));
            if show_share {
                cells.push(widgets::spans_cell(share_cell));
            }
            if wide {
                cells.push(widgets::number_cell(
                    format::dollars(totals.all_time.cost),
                    DIM,
                ));
            }
            cells
        })
        .collect();
    DataTable {
        columns,
        rows,
        selected: app.selected(View::Models),
        empty: Line::from(Span::styled("no usage recorded yet", theme::fg(DIM))),
    }
}

/// The daily history table, newest first, with a bar per day.
fn history(app: &App, width: u16) -> DataTable {
    let mut columns = vec![
        Column::left("DAY", 9),
        Column::right("LOAD", 8),
        Column::left("", 0),
        Column::right("REQ", 6),
        Column::right("EST. $", 8),
    ];
    let wide = width >= 100;
    if wide {
        columns.push(Column::right("FRESH", 8));
        columns.push(Column::right("CACHE-RD", 9));
        columns.push(Column::right("OUTPUT", 8));
    }
    let fixed: u16 = columns.iter().map(|column| column.width).sum();
    let bar_width = widgets::flex(width, fixed, columns.len(), &[1])
        .first()
        .copied()
        .unwrap_or(10)
        .clamp(4, 60);
    if let Some(column) = columns.get_mut(2) {
        column.width = bar_width;
    }

    let days = app.day_rows();
    let peak = days.iter().map(|d| d.totals.load).fold(0.0, f64::max);
    let today = days.first().map(|d| d.date);
    let rows = days
        .into_iter()
        .map(|day| {
            let totals = day.totals;
            let is_today = Some(day.date) == today;
            let label_style = if is_today {
                theme::bold(TEXT)
            } else {
                theme::fg(DIM)
            };
            let weekend = matches!(
                day.date.weekday(),
                jiff::civil::Weekday::Saturday | jiff::civil::Weekday::Sunday
            );
            let bar_color = if is_today {
                ACCENT
            } else if weekend {
                FAINT
            } else {
                DIM
            };
            let mut cells = vec![
                widgets::text_cell(day.date.strftime("%a %m-%d").to_string(), label_style),
                widgets::number_cell(
                    format::load(totals.load),
                    if totals.requests > 0 { TEXT } else { FAINT },
                ),
                widgets::spans_cell(widgets::gauge(
                    totals.load / peak.max(1.0),
                    usize::from(bar_width),
                    bar_color,
                )),
                widgets::number_cell(totals.requests.to_string(), DIM),
                widgets::number_cell(format::dollars(totals.cost), AMBER),
            ];
            if wide {
                cells.push(widgets::number_cell(
                    format::tokens(totals.tokens.fresh()),
                    DIM,
                ));
                cells.push(widgets::number_cell(
                    format::tokens(totals.tokens.cache_read),
                    DIM,
                ));
                cells.push(widgets::number_cell(
                    format::tokens(totals.tokens.output),
                    DIM,
                ));
            }
            cells
        })
        .collect();
    DataTable {
        columns,
        rows,
        selected: app.selected(View::History),
        empty: Line::from(Span::styled("no history yet", theme::fg(DIM))),
    }
}

/// The sources table: one row per place sessions come from.
fn sources(app: &App, width: u16) -> DataTable {
    let mut columns = vec![
        Column::left("", 1),
        Column::left("SOURCE", 0),
        Column::left("KIND", 5),
        Column::left("STATUS", 10),
        Column::right("SESS", 5),
        Column::right("LIVE", 5),
        Column::right("LOAD/MIN", 9),
        Column::right("$/HOUR", 8),
    ];
    let wide = width >= 90;
    if wide {
        columns.push(Column::right("$ TODAY", 8));
        columns.push(Column::right("UPDATED", 8));
    }
    let fixed: u16 = columns.iter().map(|column| column.width).sum();
    let name_width = widgets::flex(width, fixed, columns.len(), &[1])
        .first()
        .copied()
        .unwrap_or(12)
        .max(10);
    if let Some(column) = columns.get_mut(1) {
        column.width = name_width;
    }
    let budget = app.budget();
    let rows = app
        .data()
        .sources
        .iter()
        .map(|source| {
            let (glyph, color) = health_mark(source.health);
            let mut cells = vec![
                widgets::text_cell(glyph, theme::bold(color)),
                widgets::text_cell(
                    format::truncate(&source.name, usize::from(name_width)),
                    theme::fg(TEXT),
                ),
                widgets::text_cell(source.kind.label(), theme::fg(DIM)),
                widgets::text_cell(health_label(source.health), theme::fg(color)),
                widgets::number_cell(source.sessions.to_string(), DIM),
                widgets::number_cell(source.live.to_string(), theme::state(SessionState::Busy)),
                widgets::number_cell(
                    format::load(source.load_per_min),
                    theme::burn(source.load_per_min, budget),
                ),
                widgets::number_cell(format::dollars(source.cost_per_hour), AMBER),
            ];
            if wide {
                cells.push(widgets::number_cell(
                    format::dollars(source.cost_today),
                    AMBER,
                ));
                cells.push(widgets::number_cell(
                    source
                        .updated_secs
                        .map_or_else(|| "live".to_owned(), format::age),
                    DIM,
                ));
            }
            cells
        })
        .collect();
    DataTable {
        columns,
        rows,
        selected: app.selected(View::Sources),
        empty: Line::from(Span::styled("no sources", theme::fg(DIM))),
    }
}

/// The marker and colour for a source's health.
pub(super) fn health_mark(health: SourceHealth) -> (&'static str, ratatui::style::Color) {
    match health {
        SourceHealth::Ok => ("●", theme::state(SessionState::Busy)),
        SourceHealth::Connecting => ("◐", AMBER),
        SourceHealth::Error => ("▲", RED),
    }
}

/// A source's health in a word.
pub(super) fn health_label(health: SourceHealth) -> &'static str {
    match health {
        SourceHealth::Ok => "ok",
        SourceHealth::Connecting => "connecting",
        SourceHealth::Error => "error",
    }
}
