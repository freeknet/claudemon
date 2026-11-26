// ============================================================================
// Module:       ui::widgets
// Description:  Small drawing pieces shared by every view: gauges, text
//               sparklines, aligned cells, the scrolling table, and panels.
//
// Dependencies: ratatui; ui::theme
// ============================================================================

//! Building blocks for the views.
//!
//! [`DataTable`] is the one table every view draws through. It does its own
//! scrolling (keeping the selection in view) rather than leaning on
//! ratatui's `TableState`, so [`visible_range`] can answer "which row is at
//! this screen line" for mouse clicks without a frame having been drawn.

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, BorderType, Borders, Cell, Paragraph, Row, Table};

use super::theme::{self, DIM, FAINT, SELECT_BG};

/// Characters for eighths of a cell, emptiest first.
const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// A horizontal gauge: `fraction` of `width` cells filled in `color`.
pub(super) fn gauge(fraction: f64, width: usize, color: Color) -> Vec<Span<'static>> {
    let fraction = if fraction.is_finite() {
        fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let filled = ((fraction * width as f64).round() as usize).min(width);
    let mut spans = Vec::with_capacity(2);
    if filled > 0 {
        spans.push(Span::styled("█".repeat(filled), theme::fg(color)));
    }
    if filled < width {
        spans.push(Span::styled("░".repeat(width - filled), theme::fg(FAINT)));
    }
    spans
}

/// A sparkline in block characters, `width` cells, each the peak of the
/// bins it covers, scaled to the largest bin.
pub(super) fn sparkline(bins: &[u64], width: usize) -> String {
    let max = bins.iter().copied().max().unwrap_or(0);
    if width == 0 || max == 0 {
        return " ".repeat(width);
    }
    (0..width)
        .map(|index| {
            let start = index * bins.len() / width;
            let end = ((index + 1) * bins.len() / width).max(start + 1);
            let peak = bins
                .get(start..end.min(bins.len()))
                .and_then(|slice| slice.iter().copied().max())
                .unwrap_or(0);
            let level = ((peak as f64 / max as f64) * 7.0).round() as usize;
            BLOCKS[level.min(7)]
        })
        .collect()
}

/// A left-aligned cell.
pub(super) fn text_cell(text: impl Into<String>, style: Style) -> Cell<'static> {
    Cell::from(Line::from(Span::styled(text.into(), style)))
}

/// A right-aligned cell, for numbers.
pub(super) fn number_cell(text: impl Into<String>, color: Color) -> Cell<'static> {
    Cell::from(Text::from(
        Line::from(Span::styled(text.into(), theme::fg(color))).alignment(Alignment::Right),
    ))
}

/// A cell made of several spans.
pub(super) fn spans_cell(spans: Vec<Span<'static>>) -> Cell<'static> {
    Cell::from(Line::from(spans))
}

/// A bordered panel with a title, returning the area inside it.
pub(super) fn panel(frame: &mut Frame<'_>, area: Rect, title: Line<'static>) -> Rect {
    let block = Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::fg(FAINT))
        .title(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    inner
}

/// The rows of a `len`-row table shown when `visible` fit and `selected`
/// must be among them: `(first, end)`, end exclusive.
pub(crate) fn visible_range(len: usize, selected: usize, visible: usize) -> (usize, usize) {
    if len == 0 || visible == 0 {
        return (0, 0);
    }
    if len <= visible {
        return (0, len);
    }
    let start = selected.saturating_sub(visible / 2).min(len - visible);
    (start, start + visible)
}

/// A column: heading, width, and whether its values are right-aligned.
#[derive(Clone, Copy, Debug)]
pub(super) struct Column {
    /// Heading text.
    pub(super) title: &'static str,
    /// Width.
    pub(super) width: u16,
    /// Right-align the heading (numbers).
    pub(super) right: bool,
}

impl Column {
    /// A left-aligned column.
    pub(super) const fn left(title: &'static str, width: u16) -> Self {
        Self {
            title,
            width,
            right: false,
        }
    }

    /// A right-aligned column.
    pub(super) const fn right(title: &'static str, width: u16) -> Self {
        Self {
            title,
            width,
            right: true,
        }
    }
}

/// A table with its columns, rows, and selection, drawn inside `area`
/// (which already excludes any panel border).
pub(super) struct DataTable {
    /// Columns, in order.
    pub(super) columns: Vec<Column>,
    /// Every row; only the visible ones are drawn.
    pub(super) rows: Vec<Vec<Cell<'static>>>,
    /// Index of the selected row.
    pub(super) selected: usize,
    /// Shown instead of rows when there are none.
    pub(super) empty: Line<'static>,
}

impl DataTable {
    /// Draws the heading row and the slice of rows that keeps the selection visible.
    pub(super) fn draw(self, frame: &mut Frame<'_>, area: Rect) {
        let header = Row::new(self.columns.iter().map(|column| {
            let line = Line::from(column.title);
            Cell::from(if column.right {
                line.right_aligned()
            } else {
                line
            })
        }))
        .style(theme::heading());
        let widths: Vec<Constraint> = self
            .columns
            .iter()
            .map(|column| Constraint::Length(column.width))
            .collect();
        if self.rows.is_empty() {
            frame.render_widget(
                Table::new(Vec::<Row<'_>>::new(), widths).header(header),
                area,
            );
            let below = Rect {
                y: area.y.saturating_add(2),
                height: area.height.saturating_sub(2),
                ..area
            };
            frame.render_widget(
                Paragraph::new(self.empty).alignment(Alignment::Center),
                below,
            );
            return;
        }
        let visible = usize::from(area.height.saturating_sub(1));
        let (start, end) = visible_range(self.rows.len(), self.selected, visible);
        let selected = self.selected;
        let rows: Vec<Row<'_>> = self
            .rows
            .into_iter()
            .enumerate()
            .skip(start)
            .take(end - start)
            .map(|(index, cells)| {
                let row = Row::new(cells);
                if index == selected {
                    row.style(Style::new().bg(SELECT_BG))
                } else {
                    row
                }
            })
            .collect();
        frame.render_widget(
            Table::new(rows, widths).header(header).column_spacing(1),
            area,
        );
    }
}

/// Splits `total` width between flexible columns by weight, after `fixed`
/// and one space between each of `count` columns.
pub(super) fn flex(total: u16, fixed: u16, count: usize, weights: &[u16]) -> Vec<u16> {
    let gaps = u16::try_from(count.saturating_sub(1)).unwrap_or(u16::MAX);
    let free = total.saturating_sub(fixed.saturating_add(gaps));
    let sum: u16 = weights.iter().sum::<u16>().max(1);
    weights
        .iter()
        .map(|weight| (u32::from(free) * u32::from(*weight) / u32::from(sum)) as u16)
        .collect()
}

/// A dim "label value" pair for detail panes and tiles.
pub(super) fn fact(label: &str, value: String, color: Color) -> [Span<'static>; 2] {
    [
        Span::styled(format!("{label} "), theme::fg(DIM)),
        Span::styled(value, theme::fg(color)),
    ]
}

#[cfg(test)]
mod tests {
    use super::{flex, gauge, sparkline, visible_range};
    use ratatui::style::Color;

    #[test]
    fn the_visible_range_keeps_the_selection_centred() -> anyhow::Result<()> {
        assert_eq!(visible_range(5, 4, 10), (0, 5), "everything fits");
        assert_eq!(visible_range(100, 50, 10), (45, 55), "centred");
        assert_eq!(visible_range(100, 99, 10), (90, 100), "clamped at the end");
        assert_eq!(visible_range(0, 0, 10), (0, 0), "empty");
        Ok(())
    }

    #[test]
    fn gauges_and_sparklines_fill_their_width() -> anyhow::Result<()> {
        let width: usize = gauge(0.5, 10, Color::Red)
            .iter()
            .map(|span| span.content.chars().count())
            .sum();
        assert_eq!(width, 10, "a gauge is exactly its width");
        assert_eq!(sparkline(&[0, 0], 4), "    ", "no data is blank");
        assert_eq!(sparkline(&[0, 10], 2), "▁█", "scaled to the peak");
        assert_eq!(flex(100, 40, 5, &[3, 1]), [42, 14], "flex splits by weight");
        Ok(())
    }
}
