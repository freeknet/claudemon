// ============================================================================
// Module:       app
// Description:  App state and every way it can change: views, sorting, the
//               filter, selection, and the key bindings that drive them.
//
// Dependencies: crossterm (key types only); crate::snapshot
// ============================================================================

//! The app's state, and the only code that changes it.
//!
//! A key press reaches [`App::update`] as an [`Action`], never as a terminal
//! event, so every transition is a unit test that needs no terminal. Side
//! effects the app cannot perform itself (reading the disk, the clipboard,
//! opening a folder) come back out of `update` as a [`Command`] for the
//! event loop to carry out.
//!
//! [`BINDINGS`] is the single source for which key does what. The key
//! handling, the status-line hints and the help overlay all read it, so none
//! of them can advertise a key that does nothing.
//!
//! The selection follows a row's identity (a session id, a project name),
//! not its index, so a refresh that reorders the table leaves the cursor on
//! the same session.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::snapshot::{DailyTotal, ModelTotal, SessionState, Snapshot, SourceStatus, Totals};

/// How long a status message stays up.
const MESSAGE_TTL: Duration = Duration::from_secs(4);
/// Detail pane height bounds.
const DETAIL_MIN: u16 = 6;
/// See [`DETAIL_MIN`].
const DETAIL_MAX: u16 = 40;

/// Which table is showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum View {
    /// One row per session.
    Sessions,
    /// Sessions grouped by working directory.
    Projects,
    /// Usage per model, all sessions.
    Models,
    /// Usage per day, with calendar totals.
    History,
    /// Where sessions come from: this machine, WSL, SSH hosts.
    Sources,
}

impl View {
    /// Every view, in tab order.
    pub(crate) const ALL: [Self; 5] = [
        Self::Sessions,
        Self::Projects,
        Self::Models,
        Self::History,
        Self::Sources,
    ];

    /// The tab label.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Sessions => "Sessions",
            Self::Projects => "Projects",
            Self::Models => "Models",
            Self::History => "History",
            Self::Sources => "Sources",
        }
    }

    /// Position in [`Self::ALL`].
    fn index(self) -> usize {
        match self {
            Self::Sessions => 0,
            Self::Projects => 1,
            Self::Models => 2,
            Self::History => 3,
            Self::Sources => 4,
        }
    }

    /// The next tab, wrapping.
    fn next(self) -> Self {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }

    /// The previous tab, wrapping.
    fn previous(self) -> Self {
        Self::ALL[(self.index() + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// What the session and project tables are ordered by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sort {
    /// Load per minute.
    Load,
    /// Estimated spend per hour.
    Spend,
    /// Load over five hours.
    FiveHour,
    /// Load today.
    Today,
    /// Context size.
    Context,
    /// Most recently active.
    Recent,
    /// Alphabetical.
    Name,
}

impl Sort {
    /// The next sort key, wrapping.
    fn next(self) -> Self {
        match self {
            Self::Load => Self::Spend,
            Self::Spend => Self::FiveHour,
            Self::FiveHour => Self::Today,
            Self::Today => Self::Context,
            Self::Context => Self::Recent,
            Self::Recent => Self::Name,
            Self::Name => Self::Load,
        }
    }

    /// How the sort is named on screen.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Load => "load/min",
            Self::Spend => "$/hour",
            Self::FiveHour => "5h load",
            Self::Today => "today",
            Self::Context => "context",
            Self::Recent => "recent",
            Self::Name => "name",
        }
    }
}

/// Everything the app can be asked to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    /// Move the selection up a row.
    Up,
    /// Move the selection down a row.
    Down,
    /// Move the selection up a page.
    PageUp,
    /// Move the selection down a page.
    PageDown,
    /// Jump to the first row.
    First,
    /// Jump to the last row.
    Last,
    /// Next tab.
    NextView,
    /// Previous tab.
    PreviousView,
    /// A specific tab.
    Show(View),
    /// Select a row by its position in the table (a mouse click).
    Select(usize),
    /// Cycle the sort key.
    CycleSort,
    /// Reverse the sort order.
    ReverseSort,
    /// Start typing a filter.
    StartFilter,
    /// List long-ended sessions too, or stop.
    ToggleAll,
    /// Stop or resume automatic refreshes.
    TogglePause,
    /// Refresh now.
    Refresh,
    /// Raise the budget 15%.
    BudgetUp,
    /// Lower the budget 13%.
    BudgetDown,
    /// Grow the detail pane.
    PaneGrow,
    /// Shrink the detail pane.
    PaneShrink,
    /// Copy the selected session's resume command.
    CopyResume,
    /// Open the selected session's working directory.
    OpenDir,
    /// Ring the bell when a session crosses the budget, or stop.
    ToggleBell,
    /// Show or hide the key reference.
    ToggleHelp,
    /// Close the help, clear the filter, or quit, in that order.
    Back,
    /// Leave the app.
    Quit,
    /// Time passed; animation and message expiry.
    Tick,
}

/// Work for the event loop that the app cannot do itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Command {
    /// Re-read the transcripts now.
    Refresh,
    /// Change whether long-ended sessions are listed, then refresh.
    IncludeAll(bool),
    /// Put this text on the clipboard.
    Copy(String),
    /// Open this directory in the platform's file manager.
    Open(String),
}

/// One key binding.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Binding {
    /// The key.
    pub(crate) code: KeyCode,
    /// Modifiers that must be held, exactly.
    pub(crate) modifiers: KeyModifiers,
    /// What it does.
    pub(crate) action: Action,
    /// How the status line and help show it; `None` for aliases.
    pub(crate) hint: Option<Hint>,
}

/// A hint: the key as shown, what it does, and whether the status line
/// shows it (the help overlay shows every hint).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Hint {
    /// The key as shown.
    pub(crate) key: &'static str,
    /// What it does, in a word or two.
    pub(crate) does: &'static str,
    /// Shown in the status line, not only in the help.
    pub(crate) status: bool,
}

/// A binding with no modifiers.
const fn plain(code: KeyCode, action: Action, hint: Option<Hint>) -> Binding {
    Binding {
        code,
        modifiers: KeyModifiers::NONE,
        action,
        hint,
    }
}

/// A hint shown in the status line and the help.
const fn shown(key: &'static str, does: &'static str) -> Option<Hint> {
    Some(Hint {
        key,
        does,
        status: true,
    })
}

/// A hint shown only in the help.
const fn help(key: &'static str, does: &'static str) -> Option<Hint> {
    Some(Hint {
        key,
        does,
        status: false,
    })
}

/// Every key the app responds to outside filter input.
pub(crate) const BINDINGS: &[Binding] = &[
    plain(KeyCode::Char('q'), Action::Quit, shown("q", "quit")),
    plain(KeyCode::Char('?'), Action::ToggleHelp, shown("?", "help")),
    plain(KeyCode::Tab, Action::NextView, shown("tab", "view")),
    plain(
        KeyCode::BackTab,
        Action::PreviousView,
        help("S-tab", "previous view"),
    ),
    plain(
        KeyCode::Char('1'),
        Action::Show(View::Sessions),
        help("1-5", "jump to view"),
    ),
    plain(KeyCode::Char('2'), Action::Show(View::Projects), None),
    plain(KeyCode::Char('3'), Action::Show(View::Models), None),
    plain(KeyCode::Char('4'), Action::Show(View::History), None),
    plain(KeyCode::Char('5'), Action::Show(View::Sources), None),
    plain(KeyCode::Up, Action::Up, shown("↑↓", "move")),
    plain(KeyCode::Down, Action::Down, None),
    plain(KeyCode::Char('k'), Action::Up, help("j/k", "move")),
    plain(KeyCode::Char('j'), Action::Down, None),
    plain(KeyCode::PageUp, Action::PageUp, help("PgUp/PgDn", "page")),
    plain(KeyCode::PageDown, Action::PageDown, None),
    plain(
        KeyCode::Char('g'),
        Action::First,
        help("g/G", "first / last"),
    ),
    plain(KeyCode::Char('G'), Action::Last, None),
    plain(KeyCode::Home, Action::First, None),
    plain(KeyCode::End, Action::Last, None),
    plain(
        KeyCode::Char('/'),
        Action::StartFilter,
        shown("/", "filter"),
    ),
    plain(KeyCode::Char('s'), Action::CycleSort, shown("s", "sort")),
    plain(
        KeyCode::Char('S'),
        Action::ReverseSort,
        help("S", "reverse sort"),
    ),
    plain(KeyCode::Char('a'), Action::ToggleAll, shown("a", "all")),
    plain(
        KeyCode::Char('c'),
        Action::CopyResume,
        shown("c", "copy resume"),
    ),
    plain(
        KeyCode::Char('o'),
        Action::OpenDir,
        help("o", "open folder"),
    ),
    plain(KeyCode::Char('+'), Action::BudgetUp, shown("+/-", "budget")),
    plain(KeyCode::Char('='), Action::BudgetUp, None),
    plain(KeyCode::Char('-'), Action::BudgetDown, None),
    plain(
        KeyCode::Char(']'),
        Action::PaneGrow,
        help("[ ]", "detail pane size"),
    ),
    plain(KeyCode::Char('['), Action::PaneShrink, None),
    plain(
        KeyCode::Char('b'),
        Action::ToggleBell,
        help("b", "budget bell"),
    ),
    plain(KeyCode::Char('p'), Action::TogglePause, help("p", "pause")),
    plain(
        KeyCode::Char('r'),
        Action::Refresh,
        help("r", "refresh now"),
    ),
    plain(
        KeyCode::Esc,
        Action::Back,
        help("esc", "close / clear / quit"),
    ),
    Binding {
        code: KeyCode::Char('c'),
        modifiers: KeyModifiers::CONTROL,
        action: Action::Quit,
        hint: None,
    },
];

/// The action bound to `key`, if any.
pub(crate) fn action_for(key: KeyEvent) -> Option<Action> {
    // Terminals report an uppercase letter with SHIFT held; the character
    // already says which case it is, so SHIFT is ignored for characters.
    let modifiers = if let KeyCode::Char(_) = key.code {
        key.modifiers - KeyModifiers::SHIFT
    } else {
        key.modifiers
    };
    BINDINGS
        .iter()
        .find(|binding| binding.code == key.code && binding.modifiers == modifiers)
        .map(|binding| binding.action)
}

/// One row of the projects view: visible sessions grouped by project.
#[derive(Clone, Debug, Default)]
pub(crate) struct ProjectRow {
    /// The project name.
    pub(crate) name: String,
    /// Sessions in it.
    pub(crate) sessions: usize,
    /// Of those, busy.
    pub(crate) busy: usize,
    /// Of those, over budget.
    pub(crate) flagged: usize,
    /// Summed load per minute.
    pub(crate) load_per_min: f64,
    /// Summed cache reads per minute.
    pub(crate) cache_read_per_min: f64,
    /// Summed spend per hour.
    pub(crate) cost_per_hour: f64,
    /// Summed five-hour load.
    pub(crate) load_5h: f64,
    /// Summed load today.
    pub(crate) load_today: f64,
    /// Summed spend today.
    pub(crate) cost_today: f64,
    /// Most recent activity.
    pub(crate) last_seen_secs: i64,
}

/// What the store last reported.
#[derive(Clone, Debug, Default)]
pub(crate) struct Data {
    /// Visible sessions.
    pub(crate) sessions: Vec<Snapshot>,
    /// Calendar totals.
    pub(crate) totals: Totals,
    /// Per-day totals, oldest first.
    pub(crate) daily: Vec<DailyTotal>,
    /// Per-model totals.
    pub(crate) models: Vec<ModelTotal>,
    /// One status line per source.
    pub(crate) sources: Vec<SourceStatus>,
}

/// Whether keys go to the bindings or into the filter text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Keys are looked up in [`BINDINGS`].
    Normal,
    /// Keys edit the filter.
    Filter,
}

/// The settings the app starts with.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Settings {
    /// Rolling window for rates.
    pub(crate) window: Duration,
    /// Load-per-minute budget.
    pub(crate) budget: f64,
    /// List long-ended sessions.
    pub(crate) all: bool,
    /// Ring on budget crossings.
    pub(crate) bell: bool,
    /// Detail pane height.
    pub(crate) detail_rows: u16,
}

/// The whole state of the app.
#[derive(Clone, Debug)]
pub(crate) struct App {
    view: View,
    sort: Sort,
    reversed: bool,
    mode: Mode,
    filter: String,
    help: bool,
    all: bool,
    paused: bool,
    bell: bool,
    budget: f64,
    window: Duration,
    detail_rows: u16,
    /// Selected row per view, by index into that view's rows.
    selected: HashMap<&'static str, usize>,
    /// The selected row's identity, per view, to survive reordering.
    selected_key: HashMap<&'static str, String>,
    /// Rows a page holds, as last drawn.
    page: usize,
    running: bool,
    ticks: u64,
    message: Option<(String, Instant)>,
    flagged: HashSet<String>,
    /// False until the first data arrives; sessions already over budget
    /// then are not announced as crossing it.
    primed: bool,
    data: Data,
}

impl App {
    /// A fresh app with `settings` and no data yet.
    pub(crate) fn new(settings: Settings) -> Self {
        Self {
            view: View::Sessions,
            sort: Sort::Load,
            reversed: false,
            mode: Mode::Normal,
            filter: String::new(),
            help: false,
            all: settings.all,
            paused: false,
            bell: settings.bell,
            budget: settings.budget,
            window: settings.window,
            detail_rows: settings.detail_rows.clamp(DETAIL_MIN, DETAIL_MAX),
            selected: HashMap::new(),
            selected_key: HashMap::new(),
            page: 10,
            running: true,
            ticks: 0,
            message: None,
            flagged: HashSet::new(),
            primed: false,
            data: Data::default(),
        }
    }

    /// The tab showing.
    pub(crate) fn view(&self) -> View {
        self.view
    }

    /// The sort key, and whether it is reversed.
    pub(crate) fn sort(&self) -> (Sort, bool) {
        (self.sort, self.reversed)
    }

    /// Whether keys are going into the filter.
    pub(crate) fn mode(&self) -> Mode {
        self.mode
    }

    /// The filter text.
    pub(crate) fn filter(&self) -> &str {
        &self.filter
    }

    /// Whether the help overlay is up.
    pub(crate) fn help(&self) -> bool {
        self.help
    }

    /// Whether long-ended sessions are listed.
    pub(crate) fn all(&self) -> bool {
        self.all
    }

    /// Whether automatic refreshes are stopped.
    pub(crate) fn paused(&self) -> bool {
        self.paused
    }

    /// Whether budget crossings ring the bell.
    pub(crate) fn bell(&self) -> bool {
        self.bell
    }

    /// The load-per-minute budget.
    pub(crate) fn budget(&self) -> f64 {
        self.budget
    }

    /// The rolling window.
    pub(crate) fn window(&self) -> Duration {
        self.window
    }

    /// Requested detail pane height.
    pub(crate) fn detail_rows(&self) -> u16 {
        self.detail_rows
    }

    /// Whether the event loop should keep going.
    pub(crate) fn is_running(&self) -> bool {
        self.running
    }

    /// Ticks since start.
    pub(crate) fn ticks(&self) -> u64 {
        self.ticks
    }

    /// The status message, while it is fresh.
    pub(crate) fn message(&self) -> Option<&str> {
        self.message
            .as_ref()
            .filter(|(_, at)| at.elapsed() < MESSAGE_TTL)
            .map(|(text, _)| text.as_str())
    }

    /// What the store last reported.
    pub(crate) fn data(&self) -> &Data {
        &self.data
    }

    /// Records how many rows the table showed, for paging.
    pub(crate) fn set_page(&mut self, rows: usize) {
        self.page = rows.max(1);
    }

    /// Shows `text` in the status line for a few seconds.
    pub(crate) fn notify(&mut self, text: impl Into<String>) {
        self.message = Some((text.into(), Instant::now()));
    }

    /// Whether a session's load is over the budget.
    pub(crate) fn over_budget(&self, load_per_min: f64) -> bool {
        load_per_min >= self.budget
    }

    /// Replaces the data, keeps each view's selection on the same row, and
    /// returns the labels of sessions that have just crossed the budget.
    pub(crate) fn set_data(&mut self, data: Data) -> Vec<String> {
        self.data = data;
        let over: HashSet<String> = self
            .data
            .sessions
            .iter()
            .filter(|session| self.over_budget(session.load_per_min))
            .map(|session| session.id.clone())
            .collect();
        let crossed: Vec<String> = if !self.primed {
            Vec::new()
        } else {
            self.data
                .sessions
                .iter()
                .filter(|session| over.contains(&session.id) && !self.flagged.contains(&session.id))
                .map(Snapshot::label)
                .collect()
        };
        self.flagged = over;
        self.primed = true;
        for view in View::ALL {
            self.reselect(view);
        }
        crossed
    }

    /// The visible sessions, filtered and sorted.
    pub(crate) fn session_rows(&self) -> Vec<&Snapshot> {
        let needle = self.filter.to_lowercase();
        let mut rows: Vec<&Snapshot> = self
            .data
            .sessions
            .iter()
            .filter(|session| needle.is_empty() || session_matches(session, &needle))
            .collect();
        rows.sort_by(|a, b| {
            let order = match self.sort {
                Sort::Load => b.load_per_min.total_cmp(&a.load_per_min),
                Sort::Spend => b.cost_per_hour.total_cmp(&a.cost_per_hour),
                Sort::FiveHour => b.load_5h.total_cmp(&a.load_5h),
                Sort::Today => b.load_today.total_cmp(&a.load_today),
                Sort::Context => b.context.cmp(&a.context),
                Sort::Recent => a.last_seen_secs.cmp(&b.last_seen_secs),
                Sort::Name => a.label().to_lowercase().cmp(&b.label().to_lowercase()),
            };
            let order = order
                .then_with(|| live_rank(a.state).cmp(&live_rank(b.state)))
                .then(a.last_seen_secs.cmp(&b.last_seen_secs));
            if self.reversed {
                order.reverse()
            } else {
                order
            }
        });
        rows
    }

    /// Visible sessions grouped by project, filtered and sorted.
    pub(crate) fn project_rows(&self) -> Vec<ProjectRow> {
        let mut grouped: HashMap<&str, ProjectRow> = HashMap::new();
        for session in self.session_rows() {
            let row = grouped
                .entry(session.project.as_str())
                .or_insert_with(|| ProjectRow {
                    name: session.project.clone(),
                    last_seen_secs: i64::MAX,
                    ..ProjectRow::default()
                });
            row.sessions += 1;
            row.busy += usize::from(session.state == SessionState::Busy);
            row.flagged += usize::from(self.over_budget(session.load_per_min));
            row.load_per_min += session.load_per_min;
            row.cache_read_per_min += session.cache_read_per_min;
            row.cost_per_hour += session.cost_per_hour;
            row.load_5h += session.load_5h;
            row.load_today += session.load_today;
            row.cost_today += session.cost_today;
            row.last_seen_secs = row.last_seen_secs.min(session.last_seen_secs);
        }
        let mut rows: Vec<ProjectRow> = grouped.into_values().collect();
        rows.sort_by(|a, b| {
            let order = match self.sort {
                Sort::Load | Sort::Context => b.load_per_min.total_cmp(&a.load_per_min),
                Sort::Spend => b.cost_per_hour.total_cmp(&a.cost_per_hour),
                Sort::FiveHour => b.load_5h.total_cmp(&a.load_5h),
                Sort::Today => b.load_today.total_cmp(&a.load_today),
                Sort::Recent => a.last_seen_secs.cmp(&b.last_seen_secs),
                Sort::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            };
            let order = order.then_with(|| a.name.cmp(&b.name));
            if self.reversed {
                order.reverse()
            } else {
                order
            }
        });
        rows
    }

    /// Models, filtered.
    pub(crate) fn model_rows(&self) -> Vec<&ModelTotal> {
        let needle = self.filter.to_lowercase();
        self.data
            .models
            .iter()
            .filter(|model| needle.is_empty() || model.model.to_lowercase().contains(&needle))
            .collect()
    }

    /// Days, newest first.
    pub(crate) fn day_rows(&self) -> Vec<&DailyTotal> {
        self.data.daily.iter().rev().collect()
    }

    /// Rows in `view`.
    pub(crate) fn row_count(&self, view: View) -> usize {
        match view {
            View::Sessions => self.session_rows().len(),
            View::Projects => self.project_rows().len(),
            View::Models => self.model_rows().len(),
            View::History => self.data.daily.len(),
            View::Sources => self.data.sources.len(),
        }
    }

    /// Identity of row `index` in `view`.
    fn row_key(&self, view: View, index: usize) -> Option<String> {
        match view {
            View::Sessions => self.session_rows().get(index).map(|s| s.id.clone()),
            View::Projects => self.project_rows().get(index).map(|p| p.name.clone()),
            View::Models => self.model_rows().get(index).map(|m| m.model.clone()),
            View::History => self.day_rows().get(index).map(|d| d.date.to_string()),
            View::Sources => self.data.sources.get(index).map(|s| s.name.clone()),
        }
    }

    /// Index of the row with identity `key` in `view`.
    fn row_index(&self, view: View, key: &str) -> Option<usize> {
        match view {
            View::Sessions => self.session_rows().iter().position(|s| s.id == key),
            View::Projects => self.project_rows().iter().position(|p| p.name == key),
            View::Models => self.model_rows().iter().position(|m| m.model == key),
            View::History => self
                .day_rows()
                .iter()
                .position(|d| d.date.to_string() == key),
            View::Sources => self.data.sources.iter().position(|s| s.name == key),
        }
    }

    /// The selected row's index in `view`, always in range (0 when empty).
    pub(crate) fn selected(&self, view: View) -> usize {
        let last = self.row_count(view).saturating_sub(1);
        self.selected
            .get(view.label())
            .copied()
            .unwrap_or(0)
            .min(last)
    }

    /// The session under the cursor in the sessions view.
    pub(crate) fn selected_session(&self) -> Option<&Snapshot> {
        self.session_rows()
            .get(self.selected(View::Sessions))
            .copied()
    }

    /// Moves `view`'s selection to `index` and remembers which row that is.
    fn select(&mut self, view: View, index: usize) {
        let index = index.min(self.row_count(view).saturating_sub(1));
        self.selected.insert(view.label(), index);
        match self.row_key(view, index) {
            Some(key) => {
                self.selected_key.insert(view.label(), key);
            }
            None => {
                self.selected_key.remove(view.label());
            }
        }
    }

    /// Puts `view`'s selection back on its remembered row after the rows changed.
    fn reselect(&mut self, view: View) {
        let found = self
            .selected_key
            .get(view.label())
            .and_then(|key| self.row_index(view, key));
        let index = found.unwrap_or_else(|| self.selected(view));
        self.select(view, index);
    }

    /// Applies one action.
    pub(crate) fn update(&mut self, action: Action) -> Option<Command> {
        let view = self.view;
        let current = self.selected(view);
        let last = self.row_count(view).saturating_sub(1);
        match action {
            Action::Up => self.select(view, current.saturating_sub(1)),
            Action::Down => self.select(view, (current + 1).min(last)),
            Action::PageUp => self.select(view, current.saturating_sub(self.page)),
            Action::PageDown => self.select(view, (current + self.page).min(last)),
            Action::First => self.select(view, 0),
            Action::Last => self.select(view, last),
            Action::Select(index) => self.select(view, index),
            Action::NextView => self.view = view.next(),
            Action::PreviousView => self.view = view.previous(),
            Action::Show(target) => self.view = target,
            Action::CycleSort => {
                self.sort = self.sort.next();
                self.notify(format!("sorted by {}", self.sort.label()));
                self.reselect(view);
            }
            Action::ReverseSort => {
                self.reversed = !self.reversed;
                self.reselect(view);
            }
            Action::StartFilter => self.mode = Mode::Filter,
            Action::ToggleAll => {
                self.all = !self.all;
                self.notify(if self.all {
                    "showing every session on disk"
                } else {
                    "showing live and recent sessions"
                });
                return Some(Command::IncludeAll(self.all));
            }
            Action::TogglePause => {
                self.paused = !self.paused;
                self.notify(if self.paused { "paused" } else { "resumed" });
            }
            Action::Refresh => return Some(Command::Refresh),
            Action::BudgetUp => self.set_budget(self.budget * 1.15),
            Action::BudgetDown => self.set_budget(self.budget * 0.87),
            Action::PaneGrow => self.detail_rows = (self.detail_rows + 1).min(DETAIL_MAX),
            Action::PaneShrink => {
                self.detail_rows = self.detail_rows.saturating_sub(1).max(DETAIL_MIN);
            }
            Action::CopyResume => return self.copy_resume(),
            Action::OpenDir => return self.open_dir(),
            Action::ToggleBell => {
                self.bell = !self.bell;
                self.notify(if self.bell {
                    "budget bell on"
                } else {
                    "budget bell off"
                });
            }
            Action::ToggleHelp => self.help = !self.help,
            Action::Back => {
                if self.help {
                    self.help = false;
                } else if !self.filter.is_empty() {
                    self.filter.clear();
                    self.reselect(view);
                } else {
                    self.running = false;
                }
            }
            Action::Quit => self.running = false,
            Action::Tick => self.ticks = self.ticks.wrapping_add(1),
        }
        None
    }

    /// Handles a key while typing a filter.
    pub(crate) fn filter_key(&mut self, key: KeyEvent) {
        let before = self.filter.clone();
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            if key.code == KeyCode::Char('c') {
                self.running = false;
            } else if key.code == KeyCode::Char('u') {
                self.filter.clear();
            }
        } else if let KeyCode::Char(c) = key.code {
            self.filter.push(c);
        } else if key.code == KeyCode::Backspace {
            self.filter.pop();
        } else if key.code == KeyCode::Enter {
            self.mode = Mode::Normal;
        } else if key.code == KeyCode::Esc {
            self.filter.clear();
            self.mode = Mode::Normal;
        }
        // Only a changed filter moves the cursor; leaving filter mode keeps it.
        if self.filter != before {
            let view = self.view;
            self.select(view, 0);
        }
    }

    /// Sets the budget within sane bounds and says so.
    fn set_budget(&mut self, budget: f64) {
        self.budget = budget.clamp(1_000.0, 1e10);
        self.notify(format!("budget {}/min", crate::format::load(self.budget)));
    }

    /// The selected session, or a note that this needs one.
    fn session_for_command(&mut self) -> Option<Snapshot> {
        if self.view != View::Sessions {
            self.notify("select a session in the Sessions view first");
            return None;
        }
        let session = self.selected_session().cloned();
        if session.is_none() {
            self.notify("no session selected");
        }
        session
    }

    /// Copies `claude --resume <id>` for the selected session.
    fn copy_resume(&mut self) -> Option<Command> {
        let session = self.session_for_command()?;
        self.notify(format!("copied: {}", session.resume_command()));
        Some(Command::Copy(session.resume_command()))
    }

    /// Opens the selected session's working directory.
    fn open_dir(&mut self) -> Option<Command> {
        let session = self.session_for_command()?;
        let Some(cwd) = session.cwd else {
            self.notify("this session's directory is unknown");
            return None;
        };
        self.notify(format!("opening {cwd}"));
        Some(Command::Open(cwd))
    }
}

/// Whether a session matches a lowercased filter.
fn session_matches(session: &Snapshot, needle: &str) -> bool {
    let fields = [
        Some(session.label()),
        Some(session.project.clone()),
        session.model.clone(),
        Some(session.id.clone()),
        Some(session.state.label().to_owned()),
        Some(session.source.clone()),
    ];
    fields
        .into_iter()
        .flatten()
        .any(|field| field.to_lowercase().contains(needle))
}

/// Live sessions sort ahead of ended ones on ties.
fn live_rank(state: SessionState) -> u8 {
    match state {
        SessionState::Busy => 0,
        SessionState::Waiting => 1,
        SessionState::Live | SessionState::Idle => 2,
        SessionState::Ended => 3,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{Action, App, Command, Data, Mode, Settings, Sort, View, action_for};
    use crate::snapshot::{SessionState, Snapshot, Tokens};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::time::Duration;

    /// A session with the given identity and load, for tests here and in `ui`.
    pub(crate) fn session(id: &str, name: &str, load: f64) -> Snapshot {
        Snapshot {
            source: "local".to_owned(),
            id: format!("{id:0<8}-20c0-4582-9429-ffe434c0067e"),
            name: Some(name.to_owned()),
            project: format!("{name}-project").to_lowercase(),
            cwd: Some(format!(r"C:\dev\{name}")),
            state: SessionState::Busy,
            state_secs: Some(42),
            model: Some("claude-opus-5-5".to_owned()),
            pid: Some(1234),
            version: Some("2.1.330".to_owned()),
            entrypoint: Some("cli".to_owned()),
            load_per_min: load,
            fresh_per_min: load / 20.0,
            cache_read_per_min: load * 4.0,
            output_per_min: load / 100.0,
            cost_per_hour: load / 1_000.0,
            load_5h: load * 40.0,
            load_today: load * 35.0,
            load_week: load * 130.0,
            load_month: load * 500.0,
            cost_today: load / 50.0,
            cost_total: load / 10.0,
            totals: Tokens {
                input: 10,
                cache_write: 900_000,
                cache_read: 40_000_000,
                output: 50_000,
            },
            context: 190_000,
            context_window: 1_000_000,
            requests: 120,
            sidechain_requests: 7,
            started_secs: 8_100,
            last_seen_secs: 4,
            top_tools: vec![("Bash".to_owned(), 40), ("Edit".to_owned(), 12)],
            last_prompt: Some("Make the NDI output survive a restart".to_owned()),
            trend: vec![0, 100, 400, 900, 1600],
        }
    }

    /// An app holding `sessions`, budget 200k/min.
    pub(crate) fn app_with(sessions: Vec<Snapshot>) -> App {
        let mut app = App::new(Settings {
            window: Duration::from_secs(300),
            budget: 200_000.0,
            all: false,
            bell: false,
            detail_rows: 12,
        });
        app.set_data(Data {
            sessions,
            ..Data::default()
        });
        app
    }

    fn three() -> App {
        app_with(vec![
            session("aaaa", "Alpha", 100.0),
            session("bbbb", "Bravo", 300_000.0),
            session("cccc", "Charlie", 50_000.0),
        ])
    }

    fn labels(app: &App) -> Vec<String> {
        app.session_rows().iter().map(|s| s.label()).collect()
    }

    #[test]
    fn sessions_sort_by_load_and_reverse() -> anyhow::Result<()> {
        let mut app = three();
        assert_eq!(labels(&app), ["Bravo", "Charlie", "Alpha"], "busiest first");
        app.update(Action::ReverseSort);
        assert_eq!(labels(&app), ["Alpha", "Charlie", "Bravo"], "reversed");
        app.update(Action::ReverseSort);
        while app.sort().0 != Sort::Name {
            app.update(Action::CycleSort);
        }
        assert_eq!(labels(&app), ["Alpha", "Bravo", "Charlie"], "by name");
        Ok(())
    }

    #[test]
    fn the_selection_follows_its_session_across_refreshes() -> anyhow::Result<()> {
        let mut app = three();
        app.update(Action::Last);
        assert_eq!(
            app.selected_session().map(Snapshot::label).as_deref(),
            Some("Alpha"),
            "last"
        );
        // Alpha becomes the busiest and moves to the top.
        let crossed = app.set_data(Data {
            sessions: vec![
                session("aaaa", "Alpha", 900_000.0),
                session("bbbb", "Bravo", 300_000.0),
                session("cccc", "Charlie", 50_000.0),
            ],
            ..Data::default()
        });
        assert_eq!(
            app.selected(View::Sessions),
            0,
            "the cursor moved with Alpha"
        );
        assert_eq!(crossed, ["Alpha"], "Alpha newly crossed; Bravo already had");
        Ok(())
    }

    #[test]
    fn sessions_already_over_budget_at_startup_are_not_announced() -> anyhow::Result<()> {
        let mut app = App::new(Settings {
            window: Duration::from_secs(300),
            budget: 200_000.0,
            all: false,
            bell: true,
            detail_rows: 12,
        });
        let first = app.set_data(Data {
            sessions: vec![session("bbbb", "Bravo", 300_000.0)],
            ..Data::default()
        });
        assert!(
            first.is_empty(),
            "the first data is a baseline, not a crossing"
        );
        Ok(())
    }

    #[test]
    fn the_filter_narrows_rows_and_esc_clears_it_before_quitting() -> anyhow::Result<()> {
        let mut app = three();
        app.update(Action::StartFilter);
        assert_eq!(app.mode(), Mode::Filter, "slash starts filtering");
        for c in "char".chars() {
            app.filter_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        app.filter_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(labels(&app), ["Charlie"], "only the match remains");
        app.update(Action::Back);
        assert_eq!(app.session_rows().len(), 3, "esc clears the filter");
        assert!(app.is_running(), "and does not quit");
        app.update(Action::Back);
        assert!(!app.is_running(), "a second esc quits");
        Ok(())
    }

    #[test]
    fn commands_come_out_for_side_effects() -> anyhow::Result<()> {
        let mut app = three();
        let copied = app.update(Action::CopyResume);
        let expected = format!("claude --resume {}", session("bbbb", "Bravo", 0.0).id);
        assert_eq!(
            copied,
            Some(Command::Copy(expected)),
            "copy names the selected session"
        );
        assert_eq!(
            app.update(Action::OpenDir),
            Some(Command::Open(r"C:\dev\Bravo".to_owned())),
            "open names its cwd"
        );
        assert_eq!(
            app.update(Action::ToggleAll),
            Some(Command::IncludeAll(true)),
            "all"
        );
        app.update(Action::Show(View::Models));
        assert_eq!(
            app.update(Action::CopyResume),
            None,
            "copy needs the sessions view"
        );
        Ok(())
    }

    #[test]
    fn views_cycle_and_projects_group() -> anyhow::Result<()> {
        let mut app = three();
        app.update(Action::NextView);
        assert_eq!(app.view(), View::Projects, "tab moves to projects");
        app.update(Action::PreviousView);
        app.update(Action::PreviousView);
        assert_eq!(app.view(), View::Sources, "shift-tab wraps backwards");
        let projects = app.project_rows();
        assert_eq!(projects.len(), 3, "one project per session here");
        assert_eq!(
            projects.first().map(|p| p.flagged),
            Some(1),
            "the busiest project is flagged"
        );
        Ok(())
    }

    #[test]
    fn budget_and_pane_stay_in_bounds() -> anyhow::Result<()> {
        let mut app = three();
        for _ in 0..200 {
            app.update(Action::BudgetDown);
            app.update(Action::PaneShrink);
        }
        assert!((app.budget() - 1_000.0).abs() < 1e-9, "budget floor");
        assert_eq!(app.detail_rows(), 6, "pane floor");
        Ok(())
    }

    #[test]
    fn keys_map_to_actions() -> anyhow::Result<()> {
        let key = |c, modifiers| action_for(KeyEvent::new(KeyCode::Char(c), modifiers));
        assert_eq!(key('j', KeyModifiers::NONE), Some(Action::Down), "j");
        assert_eq!(key('G', KeyModifiers::SHIFT), Some(Action::Last), "G");
        assert_eq!(
            key('S', KeyModifiers::SHIFT),
            Some(Action::ReverseSort),
            "S"
        );
        assert_eq!(key('c', KeyModifiers::CONTROL), Some(Action::Quit), "^C");
        assert_eq!(key('c', KeyModifiers::NONE), Some(Action::CopyResume), "c");
        assert_eq!(
            key('3', KeyModifiers::NONE),
            Some(Action::Show(View::Models)),
            "3"
        );
        assert_eq!(key('z', KeyModifiers::NONE), None, "unbound");
        Ok(())
    }
}
