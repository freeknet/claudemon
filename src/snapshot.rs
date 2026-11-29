// ============================================================================
// Module:       snapshot
// Description:  The read-only views the store hands out: one per session,
//               per calendar period, per day, and per model.
//
// Dependencies: jiff, serde (these serialise straight into --json)
// ============================================================================

//! What the rest of the app sees of the store.
//!
//! Everything here is a plain value computed at one instant. The UI and the
//! reports never reach into the store's parse state, so nothing they do can
//! disturb the incremental reader.

use jiff::civil::Date;
use serde::{Deserialize, Serialize};

use crate::pricing;

/// Token counts by kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Tokens {
    /// Uncached input.
    pub(crate) input: u64,
    /// Written to the prompt cache (either TTL).
    pub(crate) cache_write: u64,
    /// Read back from the prompt cache.
    pub(crate) cache_read: u64,
    /// Output, thinking included.
    pub(crate) output: u64,
}

impl Tokens {
    /// Cost-weighted load (see [`pricing`]).
    pub(crate) fn load(self) -> f64 {
        pricing::weighted(self.input, self.cache_write, self.cache_read, self.output)
    }

    /// Tokens the model actually had to process or produce: everything but
    /// cache reads.
    pub(crate) fn fresh(self) -> u64 {
        self.input + self.cache_write + self.output
    }

    /// Every token, however it was billed.
    pub(crate) fn total(self) -> u64 {
        self.fresh() + self.cache_read
    }

    /// Adds `other` into `self`.
    pub(crate) fn add(&mut self, other: Self) {
        self.input += other.input;
        self.cache_write += other.cache_write;
        self.cache_read += other.cache_read;
        self.output += other.output;
    }
}

/// What Claude Code says a live session is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum SessionState {
    /// A request is in flight or a tool is running.
    Busy,
    /// Blocked on the user: a permission prompt or a question.
    Waiting,
    /// Running, waiting for the next prompt.
    Idle,
    /// Running, in a state this build does not know the name of.
    Live,
    /// No live process; only the transcript remains.
    Ended,
}

impl SessionState {
    /// From the `status` field of a session sidecar, or [`Self::Ended`]
    /// when there is no sidecar.
    pub(crate) fn from_status(status: Option<&str>, has_sidecar: bool) -> Self {
        match status {
            Some("busy") => Self::Busy,
            Some("waiting") => Self::Waiting,
            Some("idle") => Self::Idle,
            Some(_) => Self::Live,
            None if has_sidecar => Self::Live,
            None => Self::Ended,
        }
    }

    /// The lowercase name shown in tables.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Busy => "busy",
            Self::Waiting => "waiting",
            Self::Idle => "idle",
            Self::Live => "live",
            Self::Ended => "ended",
        }
    }

    /// Whether a Claude Code process still owns the session.
    pub(crate) fn is_live(self) -> bool {
        !matches!(self, Self::Ended)
    }
}

/// One session as of the moment the snapshot was taken.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Snapshot {
    /// Where the session runs: `local`, `wsl:<distro>`, or `ssh:<host>`.
    #[serde(default)]
    pub(crate) source: String,
    /// The session UUID (the transcript's file stem).
    pub(crate) id: String,
    /// The user-given or generated name, from the live sidecar.
    pub(crate) name: Option<String>,
    /// The working directory's last component, or the project slug.
    pub(crate) project: String,
    /// The full working directory, when known.
    pub(crate) cwd: Option<String>,
    /// Busy, idle, ended…
    pub(crate) state: SessionState,
    /// Seconds since the state last changed, when the sidecar says.
    pub(crate) state_secs: Option<i64>,
    /// The model of the latest request.
    pub(crate) model: Option<String>,
    /// The Claude Code process, while live.
    pub(crate) pid: Option<u32>,
    /// Claude Code's version, while live.
    pub(crate) version: Option<String>,
    /// How Claude Code was started (`cli`, `claude-desktop`, …), while live.
    pub(crate) entrypoint: Option<String>,
    /// Load per minute over the rolling window.
    pub(crate) load_per_min: f64,
    /// Fresh (non-cache-read) tokens per minute over the window.
    pub(crate) fresh_per_min: f64,
    /// Cache-read tokens per minute over the window.
    pub(crate) cache_read_per_min: f64,
    /// Output tokens per minute over the window.
    pub(crate) output_per_min: f64,
    /// Estimated dollars per hour at the window's rate.
    pub(crate) cost_per_hour: f64,
    /// Load over the last five hours.
    pub(crate) load_5h: f64,
    /// Load today (local calendar day).
    pub(crate) load_today: f64,
    /// Load this week (Monday start).
    pub(crate) load_week: f64,
    /// Load this calendar month.
    pub(crate) load_month: f64,
    /// Estimated dollars today.
    pub(crate) cost_today: f64,
    /// Estimated dollars over the session's whole life.
    pub(crate) cost_total: f64,
    /// Token counts over the session's whole life.
    pub(crate) totals: Tokens,
    /// Tokens in the latest request's prompt: the live context size.
    pub(crate) context: u64,
    /// The latest model's context window.
    pub(crate) context_window: u64,
    /// API requests made.
    pub(crate) requests: u64,
    /// Of those, made by subagents.
    pub(crate) sidechain_requests: u64,
    /// Seconds since the first request.
    pub(crate) started_secs: i64,
    /// Seconds since the transcript last changed.
    pub(crate) last_seen_secs: i64,
    /// Most-used tools, busiest first, at most five.
    pub(crate) top_tools: Vec<(String, u64)>,
    /// The latest thing the user typed, on one line.
    pub(crate) last_prompt: Option<String>,
    /// Load per 30-second bin over the last 20 minutes, oldest first.
    #[serde(default)]
    pub(crate) trend: Vec<u64>,
}

impl Snapshot {
    /// The first eight characters of the id.
    pub(crate) fn short_id(&self) -> &str {
        self.id.get(..8).unwrap_or(&self.id)
    }

    /// The name, or `#` and the short id when the session has none.
    pub(crate) fn label(&self) -> String {
        match self.name.as_deref().map(str::trim) {
            Some(name) if !name.is_empty() => name.to_owned(),
            Some(_) | None => format!("#{}", self.short_id()),
        }
    }

    /// The fraction of the context window in use.
    pub(crate) fn context_fraction(&self) -> f64 {
        self.context as f64 / self.context_window.max(1) as f64
    }

    /// The command that reopens this session in Claude Code: for a session
    /// known only from claude.ai, its page there.
    pub(crate) fn resume_command(&self) -> String {
        if self.id.starts_with("session_") {
            format!("https://claude.ai/code/{}", self.id)
        } else {
            format!("claude --resume {}", self.id)
        }
    }
}

/// Usage summed over a span of days.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PeriodTotals {
    /// Token counts by kind.
    pub(crate) tokens: Tokens,
    /// Cost-weighted load.
    pub(crate) load: f64,
    /// API requests.
    pub(crate) requests: u64,
    /// Estimated dollars (requests to unknown models count as zero).
    pub(crate) cost: f64,
}

impl PeriodTotals {
    /// Adds another period's figures into this one.
    pub(crate) fn merge(&mut self, other: Self) {
        self.tokens.add(other.tokens);
        self.load += other.load;
        self.requests += other.requests;
        self.cost += other.cost;
    }

    /// Adds one day-and-model bucket.
    pub(crate) fn add(&mut self, tokens: Tokens, requests: u64, cost: f64) {
        self.tokens.add(tokens);
        self.load += tokens.load();
        self.requests += requests;
        self.cost += cost;
    }
}

/// Usage over the standard calendar periods.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Totals {
    /// Today, local time.
    pub(crate) today: PeriodTotals,
    /// Yesterday, local time.
    pub(crate) yesterday: PeriodTotals,
    /// Since Monday.
    pub(crate) week: PeriodTotals,
    /// Since the first of the month.
    pub(crate) month: PeriodTotals,
    /// Everything on disk.
    pub(crate) all_time: PeriodTotals,
}

impl Totals {
    /// Adds another set of totals into this one, period by period.
    pub(crate) fn merge(&mut self, other: Self) {
        self.today.merge(other.today);
        self.yesterday.merge(other.yesterday);
        self.week.merge(other.week);
        self.month.merge(other.month);
        self.all_time.merge(other.all_time);
    }

    /// The periods with their display names, in display order.
    pub(crate) fn named(&self) -> [(&'static str, PeriodTotals); 5] {
        [
            ("Today", self.today),
            ("Yesterday", self.yesterday),
            ("This week", self.week),
            ("This month", self.month),
            ("All time", self.all_time),
        ]
    }
}

/// One local calendar day.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DailyTotal {
    /// The day.
    pub(crate) date: Date,
    /// Usage on it.
    #[serde(flatten)]
    pub(crate) totals: PeriodTotals,
}

/// One model across every session.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ModelTotal {
    /// The model id as Claude Code logged it.
    pub(crate) model: String,
    /// Sessions that used it.
    pub(crate) sessions: usize,
    /// Usage over the standard periods.
    pub(crate) totals: Totals,
}

/// How a source is reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum SourceKind {
    /// This machine's Claude Code directory.
    Local,
    /// A running WSL distribution's, read through `\wsl.localhost`.
    Wsl,
    /// A remote machine's, streamed from `claudemon --stream` over SSH.
    Ssh,
    /// The claude.ai account: Remote Control sessions on other machines,
    /// and cloud sessions.
    #[serde(rename = "claude.ai")]
    ClaudeAi,
}

impl SourceKind {
    /// The lowercase name shown in tables.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Wsl => "wsl",
            Self::Ssh => "ssh",
            Self::ClaudeAi => "claude.ai",
        }
    }
}

/// Whether a source's figures are current.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum SourceHealth {
    /// Read or received on the last refresh.
    Ok,
    /// Waiting for the first data (an SSH connection being made).
    Connecting,
    /// The last attempt failed; see the message.
    Error,
}

/// One source of sessions, for the Sources view and the JSON report.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SourceStatus {
    /// `local`, `wsl:<distro>`, or `ssh:<host>`.
    pub(crate) name: String,
    /// How it is reached.
    pub(crate) kind: SourceKind,
    /// Whether its figures are current.
    pub(crate) health: SourceHealth,
    /// The directory read, or the command run.
    pub(crate) location: String,
    /// What went wrong, or what is happening, when not plainly ok.
    pub(crate) message: Option<String>,
    /// Sessions it reports.
    pub(crate) sessions: usize,
    /// Of those, live.
    pub(crate) live: usize,
    /// Summed load per minute.
    pub(crate) load_per_min: f64,
    /// Summed spend per hour.
    pub(crate) cost_per_hour: f64,
    /// Spend today.
    pub(crate) cost_today: f64,
    /// Seconds since its data last changed hands, for remote sources.
    pub(crate) updated_secs: Option<i64>,
}

#[cfg(test)]
mod tests {
    use super::{SessionState, Tokens};

    #[test]
    fn tokens_sum_and_weigh() -> anyhow::Result<()> {
        let mut tokens = Tokens {
            input: 10,
            cache_write: 100,
            cache_read: 1_000,
            output: 20,
        };
        assert_eq!(tokens.fresh(), 130, "fresh excludes cache reads");
        assert_eq!(tokens.total(), 1_130, "total includes everything");
        assert!(
            (tokens.load() - 335.0).abs() < 1e-9,
            "10 + 125 + 100 + 100 = 335, got {}",
            tokens.load()
        );
        tokens.add(tokens);
        assert_eq!(tokens.output, 40, "adding doubles");
        Ok(())
    }

    #[test]
    fn states_come_from_sidecar_status() -> anyhow::Result<()> {
        assert_eq!(
            SessionState::from_status(Some("busy"), true),
            SessionState::Busy,
            "busy"
        );
        assert_eq!(
            SessionState::from_status(Some("new"), true),
            SessionState::Live,
            "unknown"
        );
        assert_eq!(
            SessionState::from_status(None, true),
            SessionState::Live,
            "no status"
        );
        assert_eq!(
            SessionState::from_status(None, false),
            SessionState::Ended,
            "no sidecar"
        );
        assert!(!SessionState::Ended.is_live(), "ended is not live");
        Ok(())
    }
}
