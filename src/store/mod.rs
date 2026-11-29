// ============================================================================
// Module:       store
// Description:  Follows every Claude Code transcript on disk and answers
//               questions about them: per session, per period, per model.
//
// Dependencies: jiff; submodules transcript (parsing), cache (persistence),
//               live (session sidecars)
// ============================================================================

//! The incremental reader over Claude Code's on-disk state.
//!
//! Claude Code writes one JSONL transcript per session under
//! `<config>/projects/<project-slug>/<session-id>.jsonl`. [`Store::refresh`]
//! walks that tree and reads only the bytes appended to each file since the
//! last call; a partially written last line is left for the next one.
//! Subagents write their own transcripts under
//! `<project-slug>/<session-id>/subagents/`; each is followed like a session
//! and folded into its parent's snapshot, counted as sidechain requests.
//!
//! Everything the UI shows is computed on demand from the summed state by
//! [`Store::snapshots`], [`Store::totals`], [`Store::daily`] and
//! [`Store::models`], each a pure read.

mod cache;
mod live;
mod transcript;

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use jiff::civil::Date;

use crate::pricing;
use crate::snapshot::{
    DailyTotal, ModelTotal, PeriodTotals, SessionState, Snapshot, Tokens, Totals,
};
use cache::CachedFile;
use live::LiveMeta;
use transcript::{Sample, SessionData, Tracked};

/// An ended session stays listed this long after its last activity, unless
/// every session is being shown.
const VISIBLE_IDLE_MS: i64 = 15 * 60 * 1000;
/// Trend bins: 40 of 30 seconds is the last 20 minutes.
const TREND_BINS: usize = 40;
/// Width of one trend bin.
const TREND_BIN_MS: i64 = 30_000;
/// Rates are never averaged over less than this, so one request in the
/// first second of a window does not read as a huge per-minute rate.
const MIN_RATE_SPAN_MS: i64 = 15_000;
/// The rolling "5h" figure.
const FIVE_HOURS_MS: i64 = 5 * 3600 * 1000;
/// The cache is written at most this often unless forced.
const CACHE_SAVE_INTERVAL: Duration = Duration::from_secs(10);

/// Where Claude Code keeps its state: `$CLAUDE_CONFIG_DIR`, else `~/.claude`.
pub(crate) fn default_config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR") {
        return PathBuf::from(dir);
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .unwrap_or_default();
    PathBuf::from(home).join(".claude")
}

/// Where the parse cache goes by default; see [`Store::new`].
pub(crate) fn default_cache_path() -> Option<PathBuf> {
    cache::default_path()
}

/// Where the parse cache for a non-local source (`wsl:Debian`, say) goes:
/// beside the default one, named after the source.
pub(crate) fn cache_path_for(source: &str) -> Option<PathBuf> {
    let slug: String = source
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    cache::named_path(&format!("history-{slug}"))
}

/// A directory named `name` beside the parse caches, for data a source
/// keeps between runs (the claude.ai mirror).
pub(crate) fn data_dir(name: &str) -> Option<PathBuf> {
    cache::named_path(name).map(|path| path.with_extension(""))
}

/// The local calendar periods, fixed at one instant.
#[derive(Clone, Copy, Debug)]
struct Calendar {
    today: Date,
    yesterday: Date,
    week_start: Date,
    month_start: Date,
}

impl Calendar {
    fn now() -> Self {
        let today = jiff::ZonedDateTime::now().date();
        let monday = i64::from(today.weekday().to_monday_zero_offset());
        Self {
            today,
            yesterday: days_before(today, 1),
            week_start: days_before(today, monday),
            month_start: today.first_of_month(),
        }
    }

    /// Adds a bucket on `date` into each period of `totals` that contains it.
    fn add(&self, totals: &mut Totals, date: Date, tokens: Tokens, requests: u64, cost: f64) {
        if date == self.today {
            totals.today.add(tokens, requests, cost);
        }
        if date == self.yesterday {
            totals.yesterday.add(tokens, requests, cost);
        }
        if date >= self.week_start && date <= self.today {
            totals.week.add(tokens, requests, cost);
        }
        if date >= self.month_start && date <= self.today {
            totals.month.add(tokens, requests, cost);
        }
        totals.all_time.add(tokens, requests, cost);
    }
}

/// Every transcript being followed, plus the live sidecars.
#[derive(Debug)]
pub(crate) struct Store {
    config_dir: PathBuf,
    include_all: bool,
    files: HashMap<PathBuf, Tracked>,
    live: HashMap<String, LiveMeta>,
    cache_path: Option<PathBuf>,
    pending_cache: HashMap<PathBuf, CachedFile>,
    cache_loaded: bool,
    dirty: bool,
    last_save: Instant,
    machine_id: std::cell::OnceCell<Option<String>>,
}

impl Store {
    /// A store over `config_dir` that persists its parse state at
    /// `cache_path` (`None` reindexes every run). `include_all` also lists
    /// sessions that ended long ago.
    pub(crate) fn new(config_dir: PathBuf, include_all: bool, cache_path: Option<PathBuf>) -> Self {
        Self {
            config_dir,
            include_all,
            files: HashMap::new(),
            live: HashMap::new(),
            cache_path,
            pending_cache: HashMap::new(),
            cache_loaded: false,
            dirty: false,
            last_save: Instant::now(),
            machine_id: std::cell::OnceCell::new(),
        }
    }

    /// Whether long-ended sessions are listed.
    pub(crate) fn set_include_all(&mut self, include_all: bool) {
        self.include_all = include_all;
    }

    /// The config directory being read.
    pub(crate) fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    /// The Remote Control machine id Claude Code recorded for this
    /// directory, read once. claude.ai tags the sessions this machine
    /// bridges with it, which is how they are recognised as already counted.
    pub(crate) fn machine_id(&self) -> Option<String> {
        self.machine_id
            .get_or_init(|| live::machine_id(&self.config_dir))
            .clone()
    }

    /// Re-reads the sidecars and appends anything new from the transcripts.
    ///
    /// A transcript that cannot be read this time is skipped and retried
    /// on the next call; one that has disappeared is dropped.
    pub(crate) fn refresh(&mut self) {
        if !self.cache_loaded {
            if let Some(path) = &self.cache_path {
                self.pending_cache = cache::read(path);
            }
            self.cache_loaded = true;
        }
        self.live = live::load(&self.config_dir);

        let mut present: HashSet<PathBuf> = HashSet::new();
        let Ok(projects) = fs::read_dir(self.config_dir.join("projects")) else {
            return;
        };
        for project in projects.flatten() {
            let project_dir = project.path();
            if !project_dir.is_dir() {
                continue;
            }
            let slug = project.file_name().to_string_lossy().into_owned();
            let Ok(files) = fs::read_dir(&project_dir) else {
                continue;
            };
            for file in files.flatten() {
                let path = file.path();
                if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
                    continue;
                }
                let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else {
                    continue;
                };
                if !is_session_id(id) {
                    continue;
                }
                let id = id.to_owned();
                // Subagents write their own transcripts beside the session,
                // under `<session-id>/subagents/`; they are folded into it.
                let mut transcripts = vec![path];
                if let Ok(agents) = fs::read_dir(project_dir.join(&id).join("subagents")) {
                    transcripts.extend(agents.flatten().map(|agent| agent.path()).filter(
                        |agent| agent.extension().and_then(|ext| ext.to_str()) == Some("jsonl"),
                    ));
                }
                for transcript in transcripts {
                    present.insert(transcript.clone());
                    if let Err(error) = self.ingest(&transcript, &id, &slug) {
                        log::warn!("skipping {} this pass: {error}", transcript.display());
                    }
                }
            }
        }
        self.files.retain(|path, _| present.contains(path));
    }

    /// Reads whatever has been appended to one transcript.
    fn ingest(&mut self, path: &Path, id: &str, slug: &str) -> std::io::Result<()> {
        let meta = fs::metadata(path)?;
        let len = meta.len();
        let mtime_ms = meta
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
            .unwrap_or(0);

        let pending = &mut self.pending_cache;
        let tracked =
            self.files
                .entry(path.to_path_buf())
                .or_insert_with(|| match pending.remove(path) {
                    Some(cached) if cached.offset() <= len => cached.restore(id, slug),
                    Some(_) | None => Tracked::new(id, slug),
                });
        if len < tracked.offset {
            // Rewritten from the start (or truncated): read it again.
            *tracked = Tracked::new(id, slug);
        }
        // The mtime keeps "last seen" honest for sessions without usage yet.
        tracked.data.last_ms = tracked.data.last_ms.max(mtime_ms);
        if len == tracked.offset {
            return Ok(());
        }

        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(tracked.offset))?;
        let mut reader = BufReader::with_capacity(256 * 1024, file);
        let mut line = Vec::new();
        let mut consumed = 0u64;
        loop {
            line.clear();
            let read = reader.read_until(b'\n', &mut line)?;
            if read == 0 || line.last() != Some(&b'\n') {
                // End of file, or a line still being written.
                break;
            }
            consumed += read as u64;
            tracked.parse_line(&line);
        }
        tracked.offset += consumed;
        if consumed > 0 {
            self.dirty = true;
        }
        Ok(())
    }

    /// Writes the parse cache if it has changed and enough time has passed;
    /// `force` writes it regardless (on exit).
    ///
    /// # Errors
    ///
    /// Returns an error when the cache file cannot be written.
    pub(crate) fn save_cache(&mut self, force: bool) -> anyhow::Result<()> {
        let Some(path) = self.cache_path.clone() else {
            return Ok(());
        };
        if !force && (!self.dirty || self.last_save.elapsed() < CACHE_SAVE_INTERVAL) {
            return Ok(());
        }
        cache::write(
            &path,
            self.files.iter(),
            jiff::Timestamp::now().as_millisecond(),
        )?;
        self.dirty = false;
        self.last_save = Instant::now();
        Ok(())
    }

    /// One snapshot per visible session, busiest first.
    pub(crate) fn snapshots(&self, window: Duration) -> Vec<Snapshot> {
        let now = jiff::Timestamp::now().as_millisecond();
        let calendar = Calendar::now();
        let window_ms = i64::try_from(window.as_millis())
            .unwrap_or(i64::MAX)
            .max(1_000);
        let mut subagents: HashMap<&str, Vec<&SessionData>> = HashMap::new();
        let mut sessions: Vec<&SessionData> = Vec::new();
        for (path, tracked) in &self.files {
            if is_subagent(path) {
                subagents
                    .entry(tracked.data.id.as_str())
                    .or_default()
                    .push(&tracked.data);
            } else {
                sessions.push(&tracked.data);
            }
        }
        let mut out: Vec<Snapshot> = sessions
            .into_iter()
            .filter_map(|data| {
                let data: Cow<'_, SessionData> = match subagents.get(data.id.as_str()) {
                    Some(agents) => {
                        let mut merged = data.clone();
                        for agent in agents {
                            merged.absorb(agent);
                        }
                        Cow::Owned(merged)
                    }
                    None => Cow::Borrowed(data),
                };
                let live = self.live.get(&data.id);
                let age_ms = (now - data.last_ms).max(0);
                let visible = self.include_all
                    || live.is_some()
                    || (data.requests > 0 && age_ms <= VISIBLE_IDLE_MS);
                visible.then(|| snapshot(&data, live, now, window_ms, &calendar))
            })
            .collect();
        out.sort_by(|a, b| {
            b.load_per_min
                .total_cmp(&a.load_per_min)
                .then(a.last_seen_secs.cmp(&b.last_seen_secs))
        });
        out
    }

    /// Calendar totals over every transcript on disk.
    pub(crate) fn totals(&self) -> Totals {
        let calendar = Calendar::now();
        let mut totals = Totals::default();
        for tracked in self.files.values() {
            for ((date, _), bucket) in &tracked.data.usage {
                calendar.add(
                    &mut totals,
                    *date,
                    bucket.tokens,
                    bucket.requests,
                    bucket.cost,
                );
            }
        }
        totals
    }

    /// One entry per local day for the last `days` days, oldest first,
    /// days without usage included.
    pub(crate) fn daily(&self, days: usize) -> Vec<DailyTotal> {
        let today = jiff::ZonedDateTime::now().date();
        let span = i64::try_from(days.max(1)).unwrap_or(1) - 1;
        let start = days_before(today, span);
        let mut by_day: BTreeMap<Date, PeriodTotals> = start
            .series(jiff::Span::new().days(1))
            .take_while(|date| *date <= today)
            .map(|date| (date, PeriodTotals::default()))
            .collect();
        for tracked in self.files.values() {
            for ((date, _), bucket) in &tracked.data.usage {
                if let Some(day) = by_day.get_mut(date) {
                    day.add(bucket.tokens, bucket.requests, bucket.cost);
                }
            }
        }
        by_day
            .into_iter()
            .map(|(date, totals)| DailyTotal { date, totals })
            .collect()
    }

    /// Per-model totals across every transcript, most expensive this month first.
    pub(crate) fn models(&self) -> Vec<ModelTotal> {
        let calendar = Calendar::now();
        let mut by_model: BTreeMap<String, (Totals, HashSet<&str>)> = BTreeMap::new();
        for tracked in self.files.values() {
            for ((date, model), bucket) in &tracked.data.usage {
                let name = if model.is_empty() {
                    "unknown"
                } else {
                    model.as_str()
                };
                let (totals, sessions) = by_model.entry(name.to_owned()).or_default();
                calendar.add(totals, *date, bucket.tokens, bucket.requests, bucket.cost);
                sessions.insert(tracked.data.id.as_str());
            }
        }
        let mut out: Vec<ModelTotal> = by_model
            .into_iter()
            .filter(|(model, _)| model != "<synthetic>")
            .map(|(model, (totals, sessions))| ModelTotal {
                model,
                sessions: sessions.len(),
                totals,
            })
            .collect();
        out.sort_by(|a, b| {
            b.totals
                .month
                .cost
                .total_cmp(&a.totals.month.cost)
                .then(b.totals.all_time.load.total_cmp(&a.totals.all_time.load))
        });
        out
    }
}

/// The snapshot of one session at `now`.
fn snapshot(
    data: &SessionData,
    live: Option<&LiveMeta>,
    now: i64,
    window_ms: i64,
    calendar: &Calendar,
) -> Snapshot {
    let cutoff = now - window_ms;
    let mut window = Tokens::default();
    let mut window_cost = 0.0;
    let mut oldest = now;
    let mut load_5h = 0.0;
    for sample in &data.samples {
        if sample.ts_ms >= now - FIVE_HOURS_MS {
            load_5h += sample.tokens.load();
        }
        if sample.ts_ms >= cutoff {
            window.add(sample.tokens);
            window_cost += sample.cost;
            oldest = oldest.min(sample.ts_ms);
        }
    }
    let mut periods = Totals::default();
    for ((date, _), bucket) in &data.usage {
        calendar.add(
            &mut periods,
            *date,
            bucket.tokens,
            bucket.requests,
            bucket.cost,
        );
    }

    // Average over the span actually covered (or the whole window once the
    // session predates it), so a burst is not diluted by idle time at startup.
    let span_ms = (now - oldest).clamp(MIN_RATE_SPAN_MS, window_ms);
    let per_minute = 60_000.0 / span_ms as f64;

    let cwd = data
        .cwd
        .clone()
        .or_else(|| live.and_then(|l| l.cwd.clone()));
    let project = cwd
        .as_deref()
        .and_then(project_name)
        .map(str::to_owned)
        .unwrap_or_else(|| data.project_slug.clone());
    let state = SessionState::from_status(live.and_then(|l| l.status.as_deref()), live.is_some());
    let mut top_tools: Vec<(String, u64)> = data
        .tools
        .iter()
        .map(|(name, count)| (name.clone(), *count))
        .collect();
    top_tools.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    top_tools.truncate(5);
    let model = data.model.clone();

    Snapshot {
        source: String::new(),
        id: data.id.clone(),
        name: live.and_then(|l| l.name.clone()),
        project,
        cwd,
        state,
        state_secs: live
            .and_then(|l| l.status_updated_at)
            .map(|at| (now - at).max(0) / 1000),
        context_window: model.as_deref().map_or(200_000, pricing::context_window),
        model,
        pid: live.and_then(|l| l.pid),
        version: live.and_then(|l| l.version.clone()),
        entrypoint: live.and_then(|l| l.entrypoint.clone()),
        load_per_min: window.load() * per_minute,
        fresh_per_min: window.fresh() as f64 * per_minute,
        cache_read_per_min: window.cache_read as f64 * per_minute,
        output_per_min: window.output as f64 * per_minute,
        cost_per_hour: window_cost * per_minute * 60.0,
        load_5h,
        load_today: periods.today.load,
        load_week: periods.week.load,
        load_month: periods.month.load,
        cost_today: periods.today.cost,
        cost_total: data.cost_total,
        totals: data.totals,
        context: data.context,
        requests: data.requests,
        sidechain_requests: data.sidechain_requests,
        started_secs: if data.started_ms > 0 {
            (now - data.started_ms).max(0) / 1000
        } else {
            0
        },
        last_seen_secs: (now - data.last_ms).max(0) / 1000,
        top_tools,
        last_prompt: data.last_prompt.clone(),
        trend: trend(&data.samples, now),
    }
}

/// Load per trend bin over the last [`TREND_BINS`] × [`TREND_BIN_MS`].
fn trend(samples: &[Sample], now: i64) -> Vec<u64> {
    let mut bins = vec![0u64; TREND_BINS];
    let start = now - TREND_BINS as i64 * TREND_BIN_MS;
    for sample in samples {
        if sample.ts_ms < start || sample.ts_ms > now {
            continue;
        }
        let index = usize::try_from((sample.ts_ms - start) / TREND_BIN_MS).unwrap_or(0);
        if let Some(bin) = bins.get_mut(index.min(TREND_BINS - 1)) {
            *bin += sample.tokens.load().round() as u64;
        }
    }
    bins
}

/// Whether a transcript belongs to a subagent (it sits in a `subagents/` directory).
fn is_subagent(path: &Path) -> bool {
    path.parent()
        .and_then(Path::file_name)
        .is_some_and(|name| name == "subagents")
}

/// The project a working directory belongs to: its last component, except
/// inside a Claude Code worktree (`<repo>/.claude/worktrees/<name>`), where
/// it is the repository the worktree was made from.
fn project_name(cwd: &str) -> Option<&str> {
    let parts: Vec<&str> = cwd
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();
    let worktree = parts
        .windows(2)
        .rposition(|pair| pair[0] == ".claude" && pair[1] == "worktrees");
    match worktree {
        Some(at) if at > 0 => parts.get(at - 1).copied(),
        Some(_) | None => last_component(cwd),
    }
}

/// The last non-empty component of a path, splitting on both `/` and `\`:
/// a transcript written on Windows names its cwd with backslashes, which
/// `Path` on other platforms does not treat as separators.
fn last_component(path: &str) -> Option<&str> {
    path.rsplit(['/', '\\']).find(|part| !part.is_empty())
}

/// The date `days` before `date` (the same date if that underflows).
fn days_before(date: Date, days: i64) -> Date {
    date.checked_sub(jiff::Span::new().days(days))
        .unwrap_or(date)
}

/// Whether a file stem is a session id: a UUID, as Claude Code names its
/// transcripts, or a claude.ai `session_…` id, as the claude.ai mirror
/// names its own. Subagent transcripts (`agent-…`) are neither.
fn is_session_id(id: &str) -> bool {
    if let Some(rest) = id.strip_prefix("session_") {
        return !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_alphanumeric());
    }
    id.len() == 36
        && id.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

#[cfg(test)]
mod tests {
    use super::{Store, is_session_id, last_component, project_name};
    use std::fs;
    use std::io::Write as _;
    use std::time::Duration;

    const ID: &str = "43f6f42e-20c0-4582-9429-ffe434c0067e";

    #[test]
    fn worktrees_are_named_after_their_repository() -> anyhow::Result<()> {
        assert_eq!(
            project_name(r"C:\dev\aivideoeditor\.claude\worktrees\agent-a4e301ff"),
            Some("aivideoeditor"),
            "a Windows worktree"
        );
        assert_eq!(
            project_name("/home/me/strobe/.claude/worktrees/release-v0.5.0/"),
            Some("strobe"),
            "a Unix worktree"
        );
        assert_eq!(
            project_name(r"C:\dev\demo"),
            Some("demo"),
            "an ordinary directory"
        );
        Ok(())
    }

    #[test]
    fn project_names_split_on_either_separator() -> anyhow::Result<()> {
        assert_eq!(last_component(r"C:\dev\demo"), Some("demo"), "windows path");
        assert_eq!(
            last_component("/home/me/demo/"),
            Some("demo"),
            "trailing slash"
        );
        assert_eq!(last_component(""), None, "empty");
        Ok(())
    }

    #[test]
    fn session_ids_are_recognised() -> anyhow::Result<()> {
        assert!(is_session_id(ID), "a UUID is a session id");
        assert!(
            !is_session_id("agent-43f6f42e"),
            "subagent transcripts are not"
        );
        assert!(
            !is_session_id("43f6f42e20c045829429ffe434c0067e"),
            "hyphens are required"
        );
        assert!(
            is_session_id("session_01W2BaQjRy495GFK5BavEk3F"),
            "a claude.ai session id is one"
        );
        assert!(!is_session_id("session_"), "but not an empty one");
        assert!(
            !is_session_id("session_../x"),
            "nor one with path characters"
        );
        Ok(())
    }

    /// A unique scratch directory under the system temp directory.
    fn scratch(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("claudemon-{name}-{}", std::process::id()))
    }

    fn line(id: &str, output: u64) -> String {
        let now = jiff::Timestamp::now().to_string();
        format!(
            r#"{{"timestamp":"{now}","cwd":"C:\\dev\\demo","message":{{"id":"{id}","model":"claude-opus-5-5","usage":{{"input_tokens":5,"cache_creation_input_tokens":50,"cache_read_input_tokens":2000,"output_tokens":{output}}}}}}}"#
        )
    }

    #[test]
    fn the_cache_round_trips_and_only_the_tail_is_read() -> anyhow::Result<()> {
        let dir = scratch("cache");
        let _ = fs::remove_dir_all(&dir);
        let config = dir.join("config");
        let projects = config.join("projects").join("C--dev-demo");
        fs::create_dir_all(&projects)?;
        let transcript = projects.join(format!("{ID}.jsonl"));
        fs::write(&transcript, format!("{}\n", line("msg_1", 20)))?;
        let cache_path = dir.join("history.json");

        let mut store = Store::new(config.clone(), false, Some(cache_path.clone()));
        store.refresh();
        let first = store.snapshots(Duration::from_secs(300));
        assert_eq!(
            first.first().map(|s| s.requests),
            Some(1),
            "one request read"
        );
        store.save_cache(true)?;
        assert!(cache_path.exists(), "the cache was written");

        let mut file = fs::OpenOptions::new().append(true).open(&transcript)?;
        writeln!(file, "{}", line("msg_2", 40))?;
        drop(file);

        let mut reopened = Store::new(config, false, Some(cache_path));
        reopened.refresh();
        let snapshots = reopened.snapshots(Duration::from_secs(300));
        let session = snapshots
            .first()
            .ok_or_else(|| anyhow::anyhow!("no session"))?;
        assert_eq!(snapshots.len(), 1, "one session");
        assert_eq!(session.requests, 2, "the cached line is not recounted");
        assert_eq!(session.totals.output, 60, "both requests' output is summed");
        assert_eq!(session.project, "demo", "the project comes from the cwd");
        assert!(session.load_per_min > 0.0, "recent requests produce a rate");
        assert!(session.cost_today > 0.0, "known models are priced");

        let agents = projects.join(ID).join("subagents");
        fs::create_dir_all(&agents)?;
        let agent_line = line("msg_agent", 10).replacen('{', r#"{"isSidechain":true,"#, 1);
        fs::write(
            agents.join("agent-a1.jsonl"),
            format!(
                "{agent_line}
"
            ),
        )?;
        reopened.refresh();
        let snapshots = reopened.snapshots(Duration::from_secs(300));
        let session = snapshots
            .first()
            .ok_or_else(|| anyhow::anyhow!("no session"))?;
        assert_eq!(snapshots.len(), 1, "a subagent is not a session of its own");
        assert_eq!(
            session.requests, 3,
            "subagent requests count toward the session"
        );
        assert_eq!(
            session.sidechain_requests, 1,
            "and are marked as subagent requests"
        );
        assert_eq!(session.totals.output, 70, "subagent tokens are summed in");

        let totals = reopened.totals();
        assert_eq!(
            totals.today.requests, 3,
            "today's totals include the subagent"
        );
        let models = reopened.models();
        assert_eq!(
            models.first().map(|m| m.model.as_str()),
            Some("claude-opus-5-5"),
            "usage is attributed to its model"
        );
        let daily = reopened.daily(7);
        assert_eq!(daily.len(), 7, "a week of days, empty ones included");
        assert_eq!(
            daily.last().map(|d| d.totals.requests),
            Some(3),
            "today is last"
        );
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn a_partial_last_line_waits_for_its_newline() -> anyhow::Result<()> {
        let dir = scratch("partial");
        let _ = fs::remove_dir_all(&dir);
        let projects = dir.join("projects").join("p");
        fs::create_dir_all(&projects)?;
        let transcript = projects.join(format!("{ID}.jsonl"));
        let whole = line("msg_1", 20);
        let (head, rest) = whole.split_at(40);
        fs::write(&transcript, head)?;

        let mut store = Store::new(dir.clone(), true, None);
        store.refresh();
        let requests = |store: &Store| {
            store
                .snapshots(Duration::from_secs(300))
                .first()
                .map_or(0, |s| s.requests)
        };
        assert_eq!(requests(&store), 0, "half a line is not parsed");
        let mut file = fs::OpenOptions::new().append(true).open(&transcript)?;
        writeln!(file, "{rest}")?;
        drop(file);
        store.refresh();
        assert_eq!(requests(&store), 1, "the finished line is parsed whole");
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
