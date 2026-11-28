// ============================================================================
// Module:       ui
// Description:  Drawing: the frame's layout, one pass over the app state,
//               and mapping a mouse click back to what was drawn there.
//
// Dependencies: ratatui; crate::app; submodules chrome, tables, detail,
//               help, theme, widgets
// ============================================================================

//! One frame, drawn from the state.
//!
//! [`draw`] only reads the [`App`]; it never changes it, which is what lets
//! the tests render into ratatui's in-memory `TestBackend` and check the
//! text. The frame, top to bottom:
//!
//! - a title bar with the view tabs and the clock;
//! - KPI tiles (sessions, load, spend, today, month, over budget), when the
//!   terminal is tall enough;
//! - the current view's table;
//! - a detail pane for the selected row;
//! - a status line with key hints, messages, and the filter prompt.
//!
//! [`layout`] is a pure function of the terminal size and the state, so
//! [`hit_test`] can answer what a click landed on by recomputing it.

mod chrome;
mod detail;
mod help;
mod tables;
mod theme;
mod widgets;

use ratatui::Frame;
use ratatui::layout::Rect;

use crate::app::{App, View};

/// The widest the content gets; past this, rows stretch so far that a name
/// and its numbers lose their relationship.
const MAX_WIDTH: u16 = 240;

/// Where each part of the frame goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Layout {
    /// Title bar and tabs.
    pub(crate) title: Rect,
    /// KPI tiles (zero height when the terminal is short).
    pub(crate) tiles: Rect,
    /// The table panel, border included.
    pub(crate) table: Rect,
    /// The detail panel (zero height when the terminal is short).
    pub(crate) detail: Rect,
    /// Key hints and messages.
    pub(crate) status: Rect,
}

impl Layout {
    /// The table's body: inside the border, below the heading row.
    fn table_rows(&self) -> Rect {
        Rect {
            x: self.table.x + 1,
            y: self.table.y + 2,
            width: self.table.width.saturating_sub(2),
            height: self.table.height.saturating_sub(3),
        }
    }
}

/// Splits `area` for `app`.
pub(crate) fn layout(area: Rect, app: &App) -> Layout {
    let width = area.width.min(MAX_WIDTH);
    let area = Rect {
        x: area.x + (area.width - width) / 2,
        width,
        ..area
    };
    let tiles_height = if area.height >= 26 { 4 } else { 0 };
    let chrome = 1 + tiles_height + 1;
    let room = area.height.saturating_sub(chrome);
    // The table keeps at least six lines (border, heading, four rows); the
    // detail pane takes what is asked for out of the rest, or nothing.
    let detail_height = if room >= 16 {
        app.detail_rows().min(room - 8)
    } else {
        0
    };
    let table_height = room - detail_height;
    let mut y = area.y;
    let mut take = |height: u16| {
        let rect = Rect { y, height, ..area };
        y += height;
        rect
    };
    Layout {
        title: take(1),
        tiles: take(tiles_height),
        table: take(table_height),
        detail: take(detail_height),
        status: take(1),
    }
}

/// What a click landed on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hit {
    /// A view tab.
    Tab(View),
    /// A table row, by index into the view's rows.
    Row(usize),
}

/// What is drawn at column `x`, row `y` of a frame of size `area`.
pub(crate) fn hit_test(area: Rect, app: &App, x: u16, y: u16) -> Option<Hit> {
    if app.help() {
        // The overlay covers the frame; nothing under it is clickable.
        return None;
    }
    let regions = layout(area, app);
    if y == regions.title.y {
        return chrome::tab_at(regions.title, x).map(Hit::Tab);
    }
    let rows = regions.table_rows();
    if rows.height == 0
        || y < rows.y
        || y >= rows.y + rows.height
        || x < rows.x
        || x >= rows.x + rows.width
    {
        return None;
    }
    let view = app.view();
    let (start, end) = widgets::visible_range(
        app.row_count(view),
        app.selected(view),
        usize::from(rows.height),
    );
    let index = start + usize::from(y - rows.y);
    (index < end).then_some(Hit::Row(index))
}

/// How many rows the table shows at this size, for paging.
pub(crate) fn page_rows(area: Rect, app: &App) -> usize {
    usize::from(layout(area, app).table_rows().height)
}

/// Draws the whole frame.
pub(crate) fn draw(frame: &mut Frame<'_>, app: &App) {
    let regions = layout(frame.area(), app);
    chrome::title(frame, regions.title, app);
    if regions.tiles.height > 0 {
        chrome::tiles(frame, regions.tiles, app);
    }
    tables::draw(frame, regions.table, app);
    if regions.detail.height > 0 {
        detail::draw(frame, regions.detail, app);
    }
    chrome::status(frame, regions.status, app);
    if app.help() {
        help::draw(frame, frame.area());
    }
}

#[cfg(test)]
mod tests {
    use super::{Hit, draw, hit_test, layout};
    use crate::app::tests::{app_with, session};
    use crate::app::{Action, App, Data, View};
    use crate::snapshot::{
        DailyTotal, ModelTotal, PeriodTotals, SourceHealth, SourceKind, SourceStatus, Tokens,
        Totals,
    };

    fn source(name: &str, kind: SourceKind, health: SourceHealth) -> SourceStatus {
        SourceStatus {
            name: name.to_owned(),
            kind,
            health,
            location: format!("{name} location"),
            message: (health == SourceHealth::Error)
                .then(|| "ssh failed: Could not resolve hostname devbox".to_owned()),
            sessions: 3,
            live: 2,
            load_per_min: 528_000.0,
            cost_per_hour: 52.8,
            cost_today: 42.5,
            updated_secs: None,
        }
    }
    use ratatui::layout::Rect;

    fn period(load: f64, requests: u64, cost: f64) -> PeriodTotals {
        PeriodTotals {
            tokens: Tokens {
                input: 1_000,
                cache_write: 200_000,
                cache_read: 15_000_000,
                output: 400_000,
            },
            load,
            requests,
            cost,
        }
    }

    /// An app with three sessions, two models and two days of history.
    fn full_app() -> App {
        let mut app = app_with(Vec::new());
        let totals = Totals {
            today: period(94_200_000.0, 1_204, 42.5),
            yesterday: period(31_400_000.0, 400, 12.0),
            week: period(150_000_000.0, 2_000, 70.0),
            month: period(521_000_000.0, 9_000, 240.0),
            all_time: period(1_200_000_000.0, 30_000, 800.0),
        };
        let day = |d, load, requests| -> anyhow::Result<DailyTotal> {
            Ok(DailyTotal {
                date: jiff::civil::Date::new(2026, 11, d)?,
                totals: period(load, requests, load / 2e6),
            })
        };
        let daily = [day(25, 31_400_000.0, 400), day(26, 94_200_000.0, 1_204)]
            .into_iter()
            .collect::<anyhow::Result<Vec<_>>>()
            .unwrap_or_default();
        app.set_data(Data {
            sessions: vec![
                session("aaaa", "Strobe NDI work", 408_000.0),
                session("bbbb", "Agentic inbox", 120_000.0),
                session("cccc", "Lookmovie issue", 0.0),
            ],
            totals,
            daily,
            models: vec![
                ModelTotal {
                    model: "claude-opus-5-5".to_owned(),
                    sessions: 9,
                    totals,
                },
                ModelTotal {
                    model: "claude-sonnet-5-5".to_owned(),
                    sessions: 2,
                    totals: Totals::default(),
                },
            ],
            sources: vec![
                source("local", SourceKind::Local, SourceHealth::Ok),
                source("ssh:devbox", SourceKind::Ssh, SourceHealth::Error),
            ],
        });
        app
    }

    fn render(app: &App, width: u16, height: u16) -> anyhow::Result<String> {
        let backend = ratatui::backend::TestBackend::new(width, height);
        let mut terminal = ratatui::Terminal::new(backend)?;
        terminal.draw(|frame| draw(frame, app))?;
        let buffer = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }
        Ok(text)
    }

    #[test]
    fn the_sessions_view_shows_tiles_rows_and_detail() -> anyhow::Result<()> {
        let text = render(&full_app(), 160, 40)?;
        for expected in [
            "claudemon",
            "Sessions",
            "History",
            "Strobe NDI work",
            "408.0k",
            "SPEND/HOUR",
            "OVER BUDGET",
            "$42.50",
            "RATES",
            "CONTEXT",
            "PROMPT",
            "Make the NDI output",
            "Bash 40",
            "claude --resume",
            "help",
        ] {
            assert!(text.contains(expected), "{expected:?} missing:\n{text}");
        }
        Ok(())
    }

    #[test]
    fn every_view_draws_at_several_sizes() -> anyhow::Result<()> {
        let mut app = full_app();
        let checks = [
            (View::Sessions, "SESSION"),
            (View::Projects, "PROJECT"),
            (View::Models, "opus 5.5"),
            (View::History, "Thu 11-26"),
            (View::Sources, "ssh:devbox"),
        ];
        for (view, expected) in checks {
            app.update(Action::Show(view));
            for (width, height) in [(70, 14), (100, 30), (200, 50)] {
                let text = render(&app, width, height)?;
                assert!(
                    text.contains(expected),
                    "{view:?} at {width}x{height} lacks {expected:?}:\n{text}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn narrow_terminals_drop_optional_columns() -> anyhow::Result<()> {
        let app = full_app();
        let narrow = render(&app, 80, 30)?;
        assert!(
            !narrow.contains("PROJECT"),
            "no project column at 80:\n{narrow}"
        );
        let wide = render(&app, 200, 30)?;
        for column in ["PROJECT", "$/HOUR", "MODEL", "TREND", "CTX"] {
            assert!(wide.contains(column), "{column} missing at 200:\n{wide}");
        }
        Ok(())
    }

    #[test]
    fn the_help_overlay_lists_every_hint() -> anyhow::Result<()> {
        let mut app = full_app();
        app.update(Action::ToggleHelp);
        let text = render(&app, 120, 40)?;
        for expected in ["copy resume", "reverse sort", "budget bell", "Legend"] {
            assert!(text.contains(expected), "{expected:?} missing:\n{text}");
        }
        Ok(())
    }

    #[test]
    fn clicks_map_to_tabs_and_rows() -> anyhow::Result<()> {
        let app = full_app();
        let area = Rect::new(0, 0, 160, 40);
        let regions = layout(area, &app);
        let first_row = regions.table.y + 2;
        assert_eq!(
            hit_test(area, &app, 10, first_row),
            Some(Hit::Row(0)),
            "first row"
        );
        assert_eq!(
            hit_test(area, &app, 10, first_row + 2),
            Some(Hit::Row(2)),
            "third row"
        );
        assert_eq!(
            hit_test(area, &app, 10, first_row + 3),
            None,
            "below the rows"
        );
        assert_eq!(
            hit_test(area, &app, 159, first_row),
            None,
            "the panel border"
        );
        let mut with_help = app.clone();
        with_help.update(Action::ToggleHelp);
        assert_eq!(
            hit_test(area, &with_help, 10, first_row),
            None,
            "nothing under the help overlay is clickable"
        );
        let text = render(&app, 160, 40)?;
        let title: String = text.lines().next().unwrap_or_default().to_owned();
        let column = title
            .find("History")
            .ok_or_else(|| anyhow::anyhow!("no History tab in {title:?}"))?;
        let x = u16::try_from(title.get(..column).unwrap_or_default().chars().count())?;
        assert_eq!(
            hit_test(area, &app, x, 0),
            Some(Hit::Tab(View::History)),
            "tab"
        );
        Ok(())
    }
}
