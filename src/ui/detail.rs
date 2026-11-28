// ============================================================================
// Module:       ui::detail
// Description:  The detail pane: everything known about the selected row,
//               with a trend chart beside it when there is room.
//
// Dependencies: ratatui; crate::app, crate::format, crate::pricing
// ============================================================================

//! The pane under the table.
//!
//! Each line starts with a short rail label (`RATES`, `CONTEXT`, …) so the
//! eye can find a figure by category without reading every number.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Sparkline, Wrap};

use super::theme::{self, ACCENT, AMBER, DIM, FAINT, TEXT};
use super::widgets;
use crate::app::{App, View};
use crate::format;
use crate::pricing;
use crate::snapshot::{PeriodTotals, Snapshot};

/// Width of the rail labels.
const RAIL: usize = 9;

/// Draws the pane for the current view's selection.
pub(super) fn draw(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let inner = widgets::panel(
        frame,
        area,
        Line::from(Span::styled(" detail ", theme::fg(DIM))),
    );
    match app.view() {
        View::Sessions => sessions(frame, inner, app),
        View::Projects => projects(frame, inner, app),
        View::Models => models(frame, inner, app),
        View::History => history(frame, inner, app),
        View::Sources => sources(frame, inner, app),
    }
}

/// A rail label followed by `spans`.
fn rail(label: &str, spans: impl IntoIterator<Item = Span<'static>>) -> Line<'static> {
    let mut line = vec![Span::styled(format!(" {label:<RAIL$}"), theme::heading())];
    line.extend(spans);
    Line::from(line)
}

/// `label value` pairs separated by gaps.
fn facts(pairs: &[(&str, String, ratatui::style::Color)]) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (index, (label, value, color)) in pairs.iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw("   "));
        }
        spans.extend(widgets::fact(label, value.clone(), *color));
    }
    spans
}

/// Splits `area` into text and, when wide enough, a chart column.
fn with_chart(area: Rect) -> (Rect, Option<Rect>) {
    if area.width < 110 {
        return (area, None);
    }
    let chart = (area.width / 4).clamp(24, 48);
    let [text, chart] =
        Layout::horizontal([Constraint::Min(40), Constraint::Length(chart)]).areas(area);
    (text, Some(chart))
}

/// A sparkline with a left rule and a caption.
fn chart(
    frame: &mut Frame<'_>,
    area: Rect,
    data: &[u64],
    caption: &str,
    color: ratatui::style::Color,
) {
    let max = data.iter().copied().max().unwrap_or(1).max(1);
    let spark = Sparkline::default()
        .data(data)
        .max(max)
        .style(theme::fg(color))
        .block(
            Block::new()
                .borders(Borders::LEFT)
                .border_style(theme::fg(FAINT))
                .title(Span::styled(format!(" {caption} "), theme::fg(DIM))),
        );
    frame.render_widget(spark, area);
}

/// The selected session.
fn sessions(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let Some(session) = app.selected_session() else {
        frame.render_widget(
            Paragraph::new(Span::styled(
                " no session selected — start Claude Code and it will appear here",
                theme::fg(DIM),
            )),
            area,
        );
        return;
    };
    let (text_area, chart_area) = with_chart(area);
    let lines = session_lines(session, app, text_area.width);
    frame.render_widget(Paragraph::new(lines), text_area);
    if let Some(chart_area) = chart_area {
        let color = theme::burn(session.load_per_min, app.budget());
        chart(frame, chart_area, &session.trend, "load · 20 min", color);
    }
}

/// The lines describing one session.
fn session_lines(session: &Snapshot, app: &App, width: u16) -> Vec<Line<'static>> {
    let budget = app.budget();
    let burn = theme::burn(session.load_per_min, budget);
    let room = usize::from(width).saturating_sub(RAIL + 2);

    let mut heading = vec![
        Span::styled(
            format!(
                " {} ",
                format::truncate(&session.label(), room.saturating_sub(40).max(16))
            ),
            theme::bold(ACCENT),
        ),
        Span::styled(format!("{}  ", session.short_id()), theme::fg(FAINT)),
    ];
    if app.data().sources.len() > 1 {
        heading.push(Span::styled(
            format!("{}  ", session.source),
            theme::fg(DIM),
        ));
    }
    if let Some(model) = &session.model {
        heading.push(Span::styled(
            format!("{}  ", pricing::short_name(model)),
            theme::fg(DIM),
        ));
    }
    let state = match session.state_secs {
        Some(secs) => format!("{} {}  ", session.state.label(), format::age(secs)),
        None => format!("{}  ", session.state.label()),
    };
    heading.push(Span::styled(state, theme::fg(theme::state(session.state))));
    let process: Vec<String> = [
        session.pid.map(|pid| format!("pid {pid}")),
        session.version.as_ref().map(|v| format!("v{v}")),
        session.entrypoint.clone(),
    ]
    .into_iter()
    .flatten()
    .collect();
    heading.push(Span::styled(process.join(" · "), theme::fg(FAINT)));

    let requests = if session.sidechain_requests > 0 {
        format!("{} ({} sub)", session.requests, session.sidechain_requests)
    } else {
        session.requests.to_string()
    };
    let totals = session.totals;
    let fraction = session.context_fraction();
    let budget_fraction = session.load_per_min / budget.max(1.0);
    let tools = if session.top_tools.is_empty() {
        vec![Span::styled("none yet", theme::fg(FAINT))]
    } else {
        session
            .top_tools
            .iter()
            .enumerate()
            .flat_map(|(index, (name, count))| {
                let gap = if index > 0 { "  ·  " } else { "" };
                [
                    Span::styled(gap, theme::fg(FAINT)),
                    Span::styled(tool_label(name), theme::fg(TEXT)),
                    Span::styled(format!(" {count}"), theme::fg(DIM)),
                ]
            })
            .collect()
    };

    vec![
        Line::from(heading),
        rail(
            "RATES",
            facts(&[
                ("load/min", format::load(session.load_per_min), burn),
                ("fresh", format::load(session.fresh_per_min), TEXT),
                ("cache-rd", format::load(session.cache_read_per_min), DIM),
                ("out", format::load(session.output_per_min), DIM),
                (
                    "≈",
                    format!("{}/h", format::dollars(session.cost_per_hour)),
                    AMBER,
                ),
            ]),
        ),
        rail(
            "PERIODS",
            facts(&[
                ("5h", format::load(session.load_5h), DIM),
                ("today", format::load(session.load_today), TEXT),
                ("week", format::load(session.load_week), DIM),
                ("month", format::load(session.load_month), DIM),
                ("today $", format::dollars(session.cost_today), AMBER),
            ]),
        ),
        rail(
            "USAGE",
            facts(&[
                ("requests", requests, DIM),
                ("age", format::age(session.started_secs), DIM),
                ("life $", format::dollars(session.cost_total), AMBER),
                (
                    "tokens",
                    format!(
                        "{} in · {} wr · {} rd · {} out",
                        format::tokens(totals.input),
                        format::tokens(totals.cache_write),
                        format::tokens(totals.cache_read),
                        format::tokens(totals.output)
                    ),
                    DIM,
                ),
            ]),
        ),
        rail("CONTEXT", {
            let color = theme::context(fraction);
            let mut spans = widgets::gauge(fraction, 20, color);
            spans.push(Span::styled(
                format!(
                    "  {} of {}  {:.0}%",
                    format::tokens(session.context),
                    format::tokens(session.context_window),
                    fraction * 100.0
                ),
                theme::fg(color),
            ));
            spans
        }),
        rail("BUDGET", {
            let mut spans = widgets::gauge(budget_fraction, 20, burn);
            spans.push(Span::styled(
                format!(
                    "  {:.0}% of {}/min",
                    (budget_fraction * 100.0).min(9_999.0),
                    format::load(budget)
                ),
                theme::fg(burn),
            ));
            spans
        }),
        rail(
            "PROMPT",
            [Span::styled(
                session
                    .last_prompt
                    .clone()
                    .unwrap_or_else(|| "—".to_owned()),
                theme::fg(DIM),
            )],
        ),
        rail("TOOLS", tools),
        rail(
            "DIR",
            [Span::styled(
                format::tail(session.cwd.as_deref().unwrap_or("unknown"), room),
                theme::fg(DIM),
            )],
        ),
        rail(
            "RESUME",
            [
                Span::styled(session.resume_command(), theme::fg(TEXT)),
                Span::styled("   c copies · o opens the folder", theme::fg(FAINT)),
            ],
        ),
    ]
}

/// A tool name as shown: MCP tools (`mcp__server__tool`) become `server/tool`.
fn tool_label(name: &str) -> String {
    match name
        .strip_prefix("mcp__")
        .and_then(|rest| rest.split_once("__"))
    {
        Some((server, tool)) => format!("{server}/{tool}"),
        None => name.to_owned(),
    }
}

/// The selected project and its sessions.
fn projects(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let rows = app.project_rows();
    let Some(project) = rows.get(app.selected(View::Projects)) else {
        frame.render_widget(
            Paragraph::new(Span::styled(" no projects", theme::fg(DIM))),
            area,
        );
        return;
    };
    let budget = app.budget();
    let mut lines = vec![
        Line::from(vec![
            Span::styled(format!(" {} ", project.name), theme::bold(ACCENT)),
            Span::styled(
                format!("{} sessions · {} busy", project.sessions, project.busy),
                theme::fg(DIM),
            ),
        ]),
        rail(
            "NOW",
            facts(&[
                (
                    "load/min",
                    format::load(project.load_per_min),
                    theme::burn(project.load_per_min, budget),
                ),
                (
                    "≈",
                    format!("{}/h", format::dollars(project.cost_per_hour)),
                    AMBER,
                ),
                ("5h", format::load(project.load_5h), DIM),
                ("today", format::load(project.load_today), TEXT),
                ("today $", format::dollars(project.cost_today), AMBER),
            ]),
        ),
    ];
    let name_width = usize::from(area.width)
        .saturating_sub(RAIL + 50)
        .clamp(12, 48);
    let mut members: Vec<&Snapshot> = app
        .session_rows()
        .into_iter()
        .filter(|session| session.project == project.name)
        .collect();
    members.sort_by(|a, b| b.load_per_min.total_cmp(&a.load_per_min));
    for (index, session) in members.iter().enumerate() {
        let label = if index == 0 { "SESSIONS" } else { "" };
        lines.push(rail(
            label,
            [
                Span::styled(
                    format!("{} ", theme::state_glyph(session.state)),
                    theme::fg(theme::state(session.state)),
                ),
                Span::styled(
                    format!(
                        "{:<name_width$}",
                        format::truncate(&session.label(), name_width)
                    ),
                    theme::fg(TEXT),
                ),
                Span::styled(
                    format!("{:>8}/min", format::load(session.load_per_min)),
                    theme::fg(theme::burn(session.load_per_min, budget)),
                ),
                Span::styled(
                    format!("{:>9}/h", format::dollars(session.cost_per_hour)),
                    theme::fg(AMBER),
                ),
                Span::styled(
                    format!("   ctx {}", format::tokens(session.context)),
                    theme::fg(DIM),
                ),
            ],
        ));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

/// One period's figures, for the models and history panes.
fn period_spans(period: PeriodTotals) -> Vec<Span<'static>> {
    facts(&[
        ("load", format::load(period.load), TEXT),
        ("req", period.requests.to_string(), DIM),
        ("fresh", format::tokens(period.tokens.fresh()), DIM),
        ("est.", format::dollars(period.cost), AMBER),
    ])
}

/// The selected model: its price card and its usage by period.
fn models(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let rows = app.model_rows();
    let Some(model) = rows.get(app.selected(View::Models)) else {
        frame.render_widget(
            Paragraph::new(Span::styled(" no models", theme::fg(DIM))),
            area,
        );
        return;
    };
    let price = match pricing::price_for(&model.model) {
        Some(price) => facts(&[
            ("in", format!("${}", price.input), TEXT),
            ("out", format!("${}", price.output), TEXT),
            ("cache-rd", format!("${}", price.cache_read), DIM),
            ("write 5m", format!("${}", price.cache_write_5m()), DIM),
            ("write 1h", format!("${}", price.cache_write_1h()), DIM),
            ("per", "MTok".to_owned(), FAINT),
        ]),
        None => vec![Span::styled("unknown model — not priced", theme::fg(FAINT))],
    };
    let mut lines = vec![
        Line::from(vec![
            Span::styled(
                format!(" {} ", pricing::short_name(&model.model)),
                theme::bold(ACCENT),
            ),
            Span::styled(format!("{}  ", model.model), theme::fg(DIM)),
            Span::styled(
                format!(
                    "{} context · {} sessions",
                    format::tokens(pricing::context_window(&model.model)),
                    model.sessions
                ),
                theme::fg(FAINT),
            ),
        ]),
        rail("PRICE", price),
    ];
    for (name, period) in model.totals.named() {
        lines.push(rail(name, period_spans(period)));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

/// The selected day, the calendar totals, and a 30-day chart.
fn history(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let (text_area, chart_area) = with_chart(area);
    let days = app.day_rows();
    let mut lines = Vec::new();
    if let Some(day) = days.get(app.selected(View::History)) {
        lines.push(Line::from(vec![
            Span::styled(
                format!(" {} ", day.date.strftime("%A %Y-%m-%d")),
                theme::bold(ACCENT),
            ),
            Span::styled(
                format!(
                    "{} in · {} wr · {} rd · {} out",
                    format::tokens(day.totals.tokens.input),
                    format::tokens(day.totals.tokens.cache_write),
                    format::tokens(day.totals.tokens.cache_read),
                    format::tokens(day.totals.tokens.output),
                ),
                theme::fg(DIM),
            ),
        ]));
        lines.push(rail("DAY", period_spans(day.totals)));
    }
    let active: Vec<f64> = days
        .iter()
        .filter(|day| day.totals.requests > 0)
        .map(|day| day.totals.cost)
        .collect();
    if !active.is_empty() {
        let average = active.iter().sum::<f64>() / active.len() as f64;
        lines.push(rail(
            "AVERAGE",
            facts(&[
                ("active days", active.len().to_string(), DIM),
                ("est. per active day", format::dollars(average), AMBER),
            ]),
        ));
    }
    for (name, period) in app.data().totals.named() {
        lines.push(rail(name, period_spans(period)));
    }
    frame.render_widget(Paragraph::new(lines), text_area);
    if let Some(chart_area) = chart_area {
        let data: Vec<u64> = app
            .data()
            .daily
            .iter()
            .map(|day| day.totals.load.round() as u64)
            .collect();
        let caption = format!("load · {} days", data.len());
        chart(frame, chart_area, &data, &caption, ACCENT);
    }
}

/// The selected source: where it reads from, its state, and its figures.
fn sources(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let Some(source) = app.data().sources.get(app.selected(View::Sources)) else {
        frame.render_widget(
            Paragraph::new(Span::styled(" no sources", theme::fg(DIM))),
            area,
        );
        return;
    };
    let (glyph, color) = super::tables::health_mark(source.health);
    let room = usize::from(area.width).saturating_sub(RAIL + 2);
    let mut lines = vec![
        Line::from(vec![
            Span::styled(format!(" {glyph} "), theme::bold(color)),
            Span::styled(format!("{} ", source.name), theme::bold(ACCENT)),
            Span::styled(
                format!(
                    "{}  {}",
                    source.kind.label(),
                    super::tables::health_label(source.health)
                ),
                theme::fg(color),
            ),
        ]),
        rail(
            "NOW",
            facts(&[
                ("sessions", source.sessions.to_string(), DIM),
                ("live", source.live.to_string(), TEXT),
                (
                    "load/min",
                    format::load(source.load_per_min),
                    theme::burn(source.load_per_min, app.budget()),
                ),
                (
                    "≈",
                    format!("{}/h", format::dollars(source.cost_per_hour)),
                    AMBER,
                ),
                ("today $", format::dollars(source.cost_today), AMBER),
            ]),
        ),
        rail(
            "READS",
            [Span::styled(
                format::tail(&source.location, room),
                theme::fg(DIM),
            )],
        ),
    ];
    if let Some(message) = &source.message {
        lines.push(rail(
            "STATUS",
            [Span::styled(message.clone(), theme::fg(color))],
        ));
    }
    if let Some(secs) = source.updated_secs {
        lines.push(rail(
            "UPDATED",
            [Span::styled(
                format!("{} ago", format::age(secs)),
                theme::fg(DIM),
            )],
        ));
    }
    if app.data().sources.len() == 1 {
        lines.push(Line::from(""));
        lines.push(rail(
            "ADD",
            [Span::styled(
                "WSL: --wsl or [[source]] wsl = \"auto\"   ·   SSH hosts: --ssh HOST or \
                 [[source]] ssh = \"HOST\" (claudemon --init-config writes examples)",
                theme::fg(FAINT),
            )],
        ));
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

#[cfg(test)]
mod tests {
    use super::tool_label;

    #[test]
    fn mcp_tool_names_are_shortened() -> anyhow::Result<()> {
        assert_eq!(tool_label("Bash"), "Bash", "built-in tools are unchanged");
        assert_eq!(
            tool_label("mcp__claude-in-chrome__browser_batch"),
            "claude-in-chrome/browser_batch",
            "MCP tools drop the prefix"
        );
        Ok(())
    }
}
