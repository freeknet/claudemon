// ============================================================================
// Module:       ui::theme
// Description:  The palette, and the rules that pick a colour from a number:
//               burn level against the budget, context fill, session state.
//
// Dependencies: ratatui (style types); crate::snapshot
// ============================================================================

//! Colours, chosen to read on dark terminals and survive light ones.
//!
//! Colour carries meaning here, never decoration: green is working, amber is
//! "watch this", red is over budget. Everything else is a shade of grey so
//! the meaningful colours stand out.

use ratatui::style::{Color, Modifier, Style};

use crate::snapshot::SessionState;

/// Brand and selection accent.
pub(super) const ACCENT: Color = Color::Rgb(120, 210, 225);
/// Over budget.
pub(super) const RED: Color = Color::Rgb(240, 105, 105);
/// Approaching budget; estimates in dollars.
pub(super) const AMBER: Color = Color::Rgb(230, 180, 90);
/// Working, under budget.
pub(super) const GREEN: Color = Color::Rgb(125, 200, 145);
/// Secondary text.
pub(super) const DIM: Color = Color::Rgb(150, 156, 168);
/// Tertiary text, rules, empty gauge.
pub(super) const FAINT: Color = Color::Rgb(96, 102, 114);
/// Primary text.
pub(super) const TEXT: Color = Color::Rgb(228, 231, 238);
/// Selected row background.
pub(super) const SELECT_BG: Color = Color::Rgb(40, 50, 64);
/// Background of the active tab and the help overlay.
pub(super) const PANEL_BG: Color = Color::Rgb(26, 30, 38);

/// Plain foreground.
pub(super) fn fg(color: Color) -> Style {
    Style::new().fg(color)
}

/// Bold foreground.
pub(super) fn bold(color: Color) -> Style {
    Style::new().fg(color).add_modifier(Modifier::BOLD)
}

/// Column headings and section rails.
pub(super) fn heading() -> Style {
    bold(FAINT)
}

/// How hot a load is relative to the budget.
pub(super) fn burn(load: f64, budget: f64) -> Color {
    if load >= budget {
        RED
    } else if load >= budget * 0.6 {
        AMBER
    } else if load > 0.0 {
        GREEN
    } else {
        DIM
    }
}

/// How full a context window is.
pub(super) fn context(fraction: f64) -> Color {
    if fraction >= 0.8 {
        RED
    } else if fraction >= 0.5 {
        AMBER
    } else {
        DIM
    }
}

/// The colour a session state is written in.
pub(super) fn state(state: SessionState) -> Color {
    match state {
        SessionState::Busy => GREEN,
        SessionState::Waiting => AMBER,
        SessionState::Idle => DIM,
        SessionState::Live => ACCENT,
        SessionState::Ended => FAINT,
    }
}

/// The one-cell marker for a session state.
pub(super) fn state_glyph(state: SessionState) -> &'static str {
    match state {
        SessionState::Busy => "●",
        SessionState::Waiting => "◐",
        SessionState::Idle | SessionState::Live => "○",
        SessionState::Ended => "·",
    }
}

#[cfg(test)]
mod tests {
    use super::{AMBER, DIM, GREEN, RED, burn, context};

    #[test]
    fn burn_levels_follow_the_budget() -> anyhow::Result<()> {
        assert_eq!(burn(0.0, 100.0), DIM, "nothing");
        assert_eq!(burn(10.0, 100.0), GREEN, "light");
        assert_eq!(burn(60.0, 100.0), AMBER, "60% is a warning");
        assert_eq!(burn(100.0, 100.0), RED, "at budget is over");
        assert_eq!(context(0.9), RED, "a nearly full context is red");
        Ok(())
    }
}
