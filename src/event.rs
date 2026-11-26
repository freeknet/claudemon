// ============================================================================
// Module:       event
// Description:  Input: crossterm's event stream reduced to key presses,
//               mouse clicks and scrolls, resizes, and a steady tick.
//
// Dependencies: crossterm
// ============================================================================

//! Input, as the app sees it.
//!
//! The loop blocks on [`Events::wait`] instead of spinning, so an idle app
//! uses no CPU. A tick still arrives every interval, which is what drives
//! the clock and data refreshes: the wait for input is bounded by the time
//! left until the next tick, so a burst of key presses never starves it.

use std::time::{Duration, Instant};

use crossterm::event::{KeyEvent, KeyEventKind, MouseButton, MouseEventKind};

/// Something the app should react to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    /// The tick interval elapsed.
    Tick,
    /// A key was pressed (releases and repeats are filtered out).
    Key(KeyEvent),
    /// The left button was pressed at this column and row.
    Click(u16, u16),
    /// The wheel moved: negative is up.
    Scroll(i8),
    /// The terminal changed size; the next frame should be redrawn.
    Resize,
}

/// The input source: crossterm's events plus a tick.
#[derive(Debug)]
pub(crate) struct Events {
    /// Time between ticks.
    tick: Duration,
    /// When the last tick was delivered.
    last_tick: Instant,
}

impl Events {
    /// Starts an input source that ticks every `tick`.
    pub(crate) fn new(tick: Duration) -> Self {
        Self {
            tick,
            last_tick: Instant::now(),
        }
    }

    /// Waits for the next event.
    ///
    /// # Errors
    ///
    /// Returns an error when the terminal cannot be read.
    pub(crate) fn wait(&mut self) -> std::io::Result<Event> {
        loop {
            let timeout = self.tick.saturating_sub(self.last_tick.elapsed());
            if !crossterm::event::poll(timeout)? {
                self.last_tick = Instant::now();
                return Ok(Event::Tick);
            }
            let event = crossterm::event::read()?;
            // Windows reports both press and release; acting on both would
            // move the selection twice per key.
            if let crossterm::event::Event::Key(key) = event
                && key.kind == KeyEventKind::Press
            {
                return Ok(Event::Key(key));
            }
            if let crossterm::event::Event::Mouse(mouse) = event {
                if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
                    return Ok(Event::Click(mouse.column, mouse.row));
                }
                if let MouseEventKind::ScrollUp = mouse.kind {
                    return Ok(Event::Scroll(-1));
                }
                if let MouseEventKind::ScrollDown = mouse.kind {
                    return Ok(Event::Scroll(1));
                }
            }
            if let crossterm::event::Event::Resize(_, _) = event {
                return Ok(Event::Resize);
            }
            // Moves, drags, focus and paste are not used; keep waiting.
        }
    }
}
