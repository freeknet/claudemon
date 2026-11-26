// ============================================================================
// Module:       ui::help
// Description:  The help overlay: every key binding, the row markers, and
//               what "load" and the dollar figures mean.
//
// Dependencies: ratatui; crate::app (BINDINGS)
// ============================================================================

//! The `?` overlay. Its key list is read from [`BINDINGS`], so it cannot
//! fall out of step with what the keys actually do.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap};

use super::theme::{self, ACCENT, AMBER, DIM, FAINT, GREEN, PANEL_BG, RED, TEXT};
use crate::app::BINDINGS;

/// Draws the overlay centred in `area`.
pub(super) fn draw(frame: &mut Frame<'_>, area: Rect) {
    let width = area.width.saturating_sub(4).min(76);
    let height = area.height.saturating_sub(2).min(32);
    let popup = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    };
    frame.render_widget(Clear, popup);
    let block = Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::fg(ACCENT))
        .style(Style::new().bg(PANEL_BG))
        .title(Span::styled(" claudemon · keys ", theme::bold(ACCENT)))
        .title_bottom(Span::styled(" ? or esc closes ", theme::fg(FAINT)));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let hints: Vec<Line<'static>> = BINDINGS
        .iter()
        .filter_map(|binding| binding.hint)
        .map(|hint| {
            Line::from(vec![
                Span::styled(format!("  {:<10}", hint.key), theme::bold(ACCENT)),
                Span::styled(hint.does, theme::fg(TEXT)),
            ])
        })
        .collect();
    let half = hints.len().div_ceil(2);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let column = usize::from(inner.width / 2);
    for index in 0..half {
        let left = hints.get(index).cloned().unwrap_or_default();
        let right = hints.get(index + half).cloned().unwrap_or_default();
        let pad = column.saturating_sub(left.width());
        let mut spans = left.spans;
        spans.push(Span::raw(" ".repeat(pad)));
        spans.extend(right.spans);
        lines.push(Line::from(spans));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled("  Legend", theme::heading())));
    lines.push(Line::from(vec![
        Span::styled("  ▲ ", theme::bold(RED)),
        Span::styled("over budget   ", theme::fg(DIM)),
        Span::styled("● ", theme::fg(GREEN)),
        Span::styled("busy   ", theme::fg(DIM)),
        Span::styled("◐ ", theme::fg(AMBER)),
        Span::styled("waiting   ", theme::fg(DIM)),
        Span::styled("○ ", theme::fg(DIM)),
        Span::styled("idle   ", theme::fg(DIM)),
        Span::styled("· ", theme::fg(FAINT)),
        Span::styled("ended", theme::fg(DIM)),
    ]));
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "  Load is cost-weighted tokens: input 1x, cache-write 1.25x, cache-read 0.1x, \
         output 5x, so cache-heavy and output-heavy sessions share one scale. The budget \
         is load per minute over the rolling window.",
        theme::fg(DIM),
    )));
    lines.push(Line::from(Span::styled(
        "  Dollar figures are estimates at API list prices per model (1h cache writes at 2x \
         input, fast mode at 2x). On a subscription they show what the work would cost on \
         the API.",
        theme::fg(DIM),
    )));
    lines.push(Line::from(Span::styled(
        "  Mouse: click a tab or a row; the wheel scrolls.",
        theme::fg(FAINT),
    )));
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}
