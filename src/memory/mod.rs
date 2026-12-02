// ============================================================================
// Module:       memory
// Description:  `--memory` and `--memory-watch`: how much memory the Claude
//               desktop app and each Claude Code session hold, and whether
//               it grows or is given back over time.
//
// Dependencies: serde, serde_json, jiff; crate::store::live (session
//               sidecars), crate::format
// ============================================================================

//! Memory accounting for Claude's processes.
//!
//! Every process is put in one of a few roles: the desktop app's main
//! process and its Chromium helpers (renderer, GPU, utility, crash
//! handler), Claude Code sessions (matched to a session through the pid in
//! its sidecar, so each gets its name, status and how long it has been
//! idle), and Claude Code processes with no sidecar, which nothing is
//! tracking any more.
//!
//! The figure that matters is private bytes, the memory a process has
//! committed and not given back. Where the platform does not report it the
//! resident set stands in, and the report says so.
//!
//! A watch samples on an interval and, at the end, fits a line through each
//! process's private bytes. A slope that is large and steady (a high r²) is
//! memory that is being taken and not freed; a slope that is large and
//! noisy is a process that is merely busy.

mod probe;

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::format;
use crate::store::live;
use probe::Proc;

/// A session idle this long is "long idle": it still holds a process.
const LONG_IDLE_SECS: i64 = 24 * 3600;

/// What a process is to Claude.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Role {
    /// The desktop app's browser (main) process.
    DesktopMain,
    /// A Chromium renderer: one per window, webview or tab.
    DesktopRenderer,
    /// The GPU process.
    DesktopGpu,
    /// A utility process (network, storage, node services...).
    DesktopUtility,
    /// The crash reporter.
    DesktopCrashpad,
    /// Any other `--type=` helper.
    DesktopOther,
    /// A Claude Code process with a live session sidecar.
    CodeSession,
    /// A Claude Code process with no sidecar: no session claims it.
    CodeUntracked,
}

impl Role {
    /// Short label for tables.
    fn label(self) -> &'static str {
        match self {
            Self::DesktopMain => "main",
            Self::DesktopRenderer => "renderer",
            Self::DesktopGpu => "gpu",
            Self::DesktopUtility => "utility",
            Self::DesktopCrashpad => "crashpad",
            Self::DesktopOther => "other helper",
            Self::CodeSession => "session",
            Self::CodeUntracked => "untracked",
        }
    }

    /// Whether this is part of the desktop app itself.
    fn is_desktop(self) -> bool {
        match self {
            Self::DesktopMain
            | Self::DesktopRenderer
            | Self::DesktopGpu
            | Self::DesktopUtility
            | Self::DesktopCrashpad
            | Self::DesktopOther => true,
            Self::CodeSession | Self::CodeUntracked => false,
        }
    }
}

/// The session a Claude Code process is running.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionInfo {
    /// Session id.
    id: String,
    /// The session's name, if it has one.
    name: Option<String>,
    /// `busy`, `idle`, `waiting`...
    status: Option<String>,
    /// Seconds since the status last changed.
    idle_secs: Option<i64>,
    /// What started it, e.g. `claude-desktop` or `cli`.
    entrypoint: Option<String>,
}

impl SessionInfo {
    /// The session's name, else the start of its id.
    fn label(&self) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| self.id.chars().take(8).collect())
    }

    /// Idle for a long time and still holding its process.
    fn long_idle(&self) -> bool {
        self.status.as_deref() != Some("busy")
            && self.idle_secs.is_some_and(|secs| secs >= LONG_IDLE_SECS)
    }
}

/// One classified process.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Entry {
    /// Process id.
    pid: u32,
    /// Parent process id.
    ppid: u32,
    /// What it is.
    role: Role,
    /// Private bytes, where the platform reports them.
    private_bytes: Option<u64>,
    /// Resident memory, bytes.
    working_set_bytes: u64,
    /// Open handles, where reported.
    handles: Option<u32>,
    /// The session, for a Claude Code process.
    session: Option<SessionInfo>,
}

impl Entry {
    /// The figure to judge by: private bytes, else the resident set.
    fn bytes(&self) -> u64 {
        self.private_bytes.unwrap_or(self.working_set_bytes)
    }

    /// A name for the process in tables.
    fn label(&self) -> String {
        match &self.session {
            Some(session) => session.label(),
            None => self.role.label().to_owned(),
        }
    }
}

/// Every Claude process at one moment.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Sample {
    /// When it was taken, RFC 3339.
    taken_at: String,
    /// Whether `bytes` figures are private bytes (else resident set).
    private_bytes_reported: bool,
    /// The processes, desktop first, largest first within a role.
    processes: Vec<Entry>,
}

impl Sample {
    /// Sum of `bytes()` over the processes `keep` selects.
    fn total(&self, keep: impl Fn(&Entry) -> bool) -> u64 {
        self.processes
            .iter()
            .filter(|entry| keep(entry))
            .map(Entry::bytes)
            .sum()
    }

    /// The desktop app's own processes.
    fn desktop(&self) -> u64 {
        self.total(|entry| entry.role.is_desktop())
    }

    /// Claude Code processes, tracked or not.
    fn code(&self) -> u64 {
        self.total(|entry| !entry.role.is_desktop())
    }
}

/// Takes one sample, matching Claude Code processes to the sidecars under
/// `claude_dir`.
///
/// # Errors
///
/// Returns an error when the process listing cannot be taken.
pub(crate) fn sample(claude_dir: &Path) -> anyhow::Result<Sample> {
    let procs = probe::list()?;
    let now = jiff::Timestamp::now();
    let sessions: HashMap<u32, SessionInfo> = live::load(claude_dir)
        .into_iter()
        .filter_map(|(id, meta)| {
            let pid = meta.pid?;
            let idle_secs = meta
                .status_updated_at
                .map(|ms| (now.as_millisecond() - ms) / 1000);
            Some((
                pid,
                SessionInfo {
                    id,
                    name: meta.name,
                    status: meta.status,
                    idle_secs,
                    entrypoint: meta.entrypoint,
                },
            ))
        })
        .collect();
    Ok(build(procs, &sessions, now))
}

/// Classifies `procs` into a sample.
fn build(procs: Vec<Proc>, sessions: &HashMap<u32, SessionInfo>, now: jiff::Timestamp) -> Sample {
    let private_bytes_reported = procs.iter().any(|proc| proc.private.is_some());
    let mut processes: Vec<Entry> = procs
        .into_iter()
        .filter_map(|proc| {
            let session = sessions.get(&proc.pid).cloned();
            let role = classify(&proc, session.is_some())?;
            Some(Entry {
                pid: proc.pid,
                ppid: proc.ppid,
                role,
                private_bytes: proc.private,
                working_set_bytes: proc.working_set,
                handles: proc.handles,
                session,
            })
        })
        .collect();
    processes.sort_by(|a, b| a.role.cmp(&b.role).then(b.bytes().cmp(&a.bytes())));
    Sample {
        taken_at: now.to_string(),
        private_bytes_reported,
        processes,
    }
}

/// What `proc` is, or `None` when it is not Claude's.
fn classify(proc: &Proc, has_sidecar: bool) -> Option<Role> {
    if has_sidecar {
        return Some(Role::CodeSession);
    }
    let command = proc.command.to_ascii_lowercase();
    let exe = proc
        .exe
        .as_deref()
        .unwrap_or(&proc.name)
        .to_ascii_lowercase()
        .replace('\\', "/");
    let name = proc.name.to_ascii_lowercase();
    if name.starts_with("claudemon") || exe.contains("claudemon") {
        return None;
    }
    if let Some(kind) = helper_type(&command) {
        // Chromium helpers of anything else (VS Code, browsers) never get
        // here: the listing only holds processes that name Claude.
        return Some(match kind {
            "renderer" => Role::DesktopRenderer,
            "gpu-process" => Role::DesktopGpu,
            "utility" => Role::DesktopUtility,
            "crashpad-handler" => Role::DesktopCrashpad,
            _ => Role::DesktopOther,
        });
    }
    let code_like = exe.contains("claude-code")
        || exe.contains("/.local/bin/claude")
        || command.contains("@anthropic-ai/claude-code");
    if code_like {
        return Some(Role::CodeUntracked);
    }
    let desktop_like = exe.contains("/windowsapps/claude_")
        || exe.contains("anthropicclaude")
        || exe.contains("claude.app/contents/macos/claude")
        || exe.ends_with("/app/claude.exe");
    if desktop_like {
        return Some(Role::DesktopMain);
    }
    if name == "claude.exe" || name == "claude" {
        return Some(Role::CodeUntracked);
    }
    None
}

/// The value of a Chromium `--type=` argument.
fn helper_type(command: &str) -> Option<&str> {
    let start = command.find("--type=")? + "--type=".len();
    let rest = command.get(start..)?;
    let end = rest
        .find(|c: char| c.is_whitespace() || c == '"')
        .unwrap_or(rest.len());
    rest.get(..end)
}

/// Bytes in binary units: `812 MiB`, `4.31 GiB`.
fn bytes(value: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    let mib = value as f64 / MIB;
    if mib >= 1024.0 {
        format!("{:.2} GiB", mib / 1024.0)
    } else {
        format!("{mib:.0} MiB")
    }
}

/// A signed byte change: `+12 MiB`, `-1.02 GiB`.
fn delta(value: i64) -> String {
    let sign = if value < 0 { '-' } else { '+' };
    format!("{sign}{}", bytes(value.unsigned_abs()))
}

/// `--memory`: one sample as a table.
pub(crate) fn plain(sample: &Sample) -> String {
    let mut out = String::new();
    let figure = if sample.private_bytes_reported {
        "private bytes"
    } else {
        "resident set (private bytes not reported here)"
    };
    let _ = writeln!(out, "Claude processes, by {figure}\n");

    let mut groups: BTreeMap<Role, (usize, u64, u64)> = BTreeMap::new();
    for entry in &sample.processes {
        let group = groups.entry(entry.role).or_default();
        group.0 += 1;
        group.1 += entry.bytes();
        group.2 += entry.working_set_bytes;
    }
    let _ = writeln!(
        out,
        "{:<28} {:>5} {:>11} {:>11}",
        "GROUP", "PROCS", "MEMORY", "RESIDENT"
    );
    let mut line = |label: &str, procs: usize, mem: u64, resident: u64| {
        let _ = writeln!(
            out,
            "{label:<28} {procs:>5} {:>11} {:>11}",
            bytes(mem),
            bytes(resident)
        );
    };
    for (heading, desktop) in [("Claude desktop app", true), ("Claude Code", false)] {
        let rows: Vec<_> = groups
            .iter()
            .filter(|(role, _)| role.is_desktop() == desktop)
            .collect();
        if rows.is_empty() {
            continue;
        }
        let sum = rows.iter().fold((0, 0, 0), |acc, (_, group)| {
            (acc.0 + group.0, acc.1 + group.1, acc.2 + group.2)
        });
        line(heading, sum.0, sum.1, sum.2);
        for (role, group) in rows {
            line(&format!("  {}", role.label()), group.0, group.1, group.2);
        }
    }
    let all = sample.processes.iter().fold((0, 0, 0), |acc, entry| {
        (
            acc.0 + 1,
            acc.1 + entry.bytes(),
            acc.2 + entry.working_set_bytes,
        )
    });
    line("Total", all.0, all.1, all.2);

    let code: Vec<&Entry> = sample
        .processes
        .iter()
        .filter(|entry| !entry.role.is_desktop())
        .collect();
    if !code.is_empty() {
        let _ = writeln!(
            out,
            "\n{:>7}  {:<34} {:<8} {:>7} {:>11} {:>11}",
            "PID", "SESSION", "STATUS", "IDLE", "MEMORY", "RESIDENT"
        );
        for entry in &code {
            let (status, idle) = match &entry.session {
                Some(session) => (
                    session.status.clone().unwrap_or_default(),
                    session.idle_secs.map(format::age).unwrap_or_default(),
                ),
                None => ("no sidecar".to_owned(), String::new()),
            };
            let _ = writeln!(
                out,
                "{:>7}  {:<34} {:<8} {:>7} {:>11} {:>11}",
                entry.pid,
                format::truncate(&entry.label(), 34),
                status,
                idle,
                bytes(entry.bytes()),
                bytes(entry.working_set_bytes)
            );
        }
    }

    let notes = findings(sample);
    if !notes.is_empty() {
        out.push('\n');
        for note in notes {
            let _ = writeln!(out, "• {note}");
        }
    }
    out
}

/// Things worth saying about one sample.
fn findings(sample: &Sample) -> Vec<String> {
    let mut notes = Vec::new();
    let long_idle: Vec<&Entry> = sample
        .processes
        .iter()
        .filter(|entry| entry.session.as_ref().is_some_and(SessionInfo::long_idle))
        .collect();
    if !long_idle.is_empty() {
        let held: u64 = long_idle.iter().map(|entry| entry.bytes()).sum();
        notes.push(format!(
            "{} session(s) idle for more than {} still hold {} in their own process.",
            long_idle.len(),
            format::age(LONG_IDLE_SECS),
            bytes(held)
        ));
    }
    let untracked: Vec<&Entry> = sample
        .processes
        .iter()
        .filter(|entry| entry.role == Role::CodeUntracked)
        .collect();
    if !untracked.is_empty() {
        let held: u64 = untracked.iter().map(|entry| entry.bytes()).sum();
        notes.push(format!(
            "{} Claude Code process(es) have no session sidecar and hold {}: \
             orphans, or sessions started from a terminal with another config dir.",
            untracked.len(),
            bytes(held)
        ));
    }
    if let Some(biggest) = sample
        .processes
        .iter()
        .filter(|entry| entry.role == Role::DesktopRenderer)
        .max_by_key(|entry| entry.bytes())
        && biggest.bytes() >= 1024 * 1024 * 1024
    {
        notes.push(format!(
            "One desktop renderer (pid {}) holds {} on its own; --memory-watch \
             shows whether it keeps growing.",
            biggest.pid,
            bytes(biggest.bytes())
        ));
    }
    notes
}

/// The sessions `--kill-idle` would end: status exactly `idle` (never
/// `busy`, or `waiting` on a prompt) for at least `min_idle`.
fn idle_sessions(sample: &Sample, min_idle: Duration) -> Vec<&Entry> {
    let min_secs = i64::try_from(min_idle.as_secs()).unwrap_or(i64::MAX);
    sample
        .processes
        .iter()
        .filter(|entry| {
            entry.role == Role::CodeSession
                && entry.session.as_ref().is_some_and(|session| {
                    session.status.as_deref() == Some("idle")
                        && session.idle_secs.is_some_and(|secs| secs >= min_secs)
                })
        })
        .collect()
}

/// `--kill-idle`: lists the Claude Code sessions idle for at least
/// `min_idle` and, when `confirmed`, ends their processes. A session's
/// transcript stays on disk; reopening it starts a fresh process.
///
/// # Errors
///
/// Returns an error when the process listing cannot be taken.
pub(crate) fn kill_idle(
    claude_dir: &Path,
    min_idle: Duration,
    confirmed: bool,
) -> anyhow::Result<String> {
    let before = sample(claude_dir)?;
    let targets = idle_sessions(&before, min_idle);
    let mut out = String::new();
    if targets.is_empty() {
        let _ = writeln!(
            out,
            "No Claude Code session has been idle for {} or more.",
            format::window(min_idle)
        );
        return Ok(out);
    }
    let held: u64 = targets.iter().map(|entry| entry.bytes()).sum();
    let _ = writeln!(
        out,
        "{} session(s) idle for {} or more, holding {}:\n",
        targets.len(),
        format::window(min_idle),
        bytes(held)
    );
    let mut ended = 0_usize;
    for entry in &targets {
        let (label, idle) = entry.session.as_ref().map_or_else(
            || (String::new(), String::new()),
            |session| {
                (
                    session.label(),
                    session.idle_secs.map(format::age).unwrap_or_default(),
                )
            },
        );
        let outcome = if !confirmed {
            "would end".to_owned()
        } else {
            match probe::terminate(entry.pid) {
                Ok(()) => {
                    ended += 1;
                    "ended".to_owned()
                }
                Err(error) => format!("failed: {error:#}"),
            }
        };
        let _ = writeln!(
            out,
            "{:>7}  {:<40} {:>5} {:>11}  {outcome}",
            entry.pid,
            format::truncate(&label, 40),
            idle,
            bytes(entry.bytes())
        );
    }
    if !confirmed {
        let _ = writeln!(
            out,
            "\nNothing was ended. Run again with --yes to end these processes; \
             their transcripts stay, and reopening a session starts it afresh."
        );
        return Ok(out);
    }
    // Let the processes go and the app react before measuring again.
    std::thread::sleep(Duration::from_secs(3));
    if let Ok(after) = sample(claude_dir) {
        let was = before.desktop() + before.code();
        let now = after.desktop() + after.code();
        let _ = writeln!(
            out,
            "\nEnded {ended} of {}. Claude's processes held {} before and {} now ({}).",
            targets.len(),
            bytes(was),
            bytes(now),
            delta(now as i64 - was as i64)
        );
        let gone: Vec<&Entry> = targets
            .iter()
            .filter(|target| after.processes.iter().all(|e| e.pid != target.pid))
            .copied()
            .collect();
        let removed = remove_sidecars(claude_dir, &gone);
        if removed > 0 {
            let _ = writeln!(
                out,
                "Removed {removed} sidecar(s) the ended processes left behind, \
                 so nothing still lists those sessions as running."
            );
        }
    }
    Ok(out)
}

/// Deletes `sessions/<pid>.json` for each ended process, as a clean exit
/// would have; a forced end leaves it. A file is removed only while it
/// still names the same pid and session. Returns how many were removed.
fn remove_sidecars(claude_dir: &Path, ended: &[&Entry]) -> usize {
    let mut removed = 0;
    for entry in ended {
        let Some(session) = &entry.session else {
            continue;
        };
        let path = claude_dir
            .join("sessions")
            .join(format!("{}.json", entry.pid));
        let Ok(text) = std::fs::read(&path) else {
            continue;
        };
        let Ok(meta) = serde_json::from_slice::<live::LiveMeta>(&text) else {
            continue;
        };
        let same =
            meta.pid == Some(entry.pid) && meta.session_id.as_deref() == Some(session.id.as_str());
        if same && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// `--memory --json`: one sample as JSON.
///
/// # Errors
///
/// Returns an error if serialisation fails.
pub(crate) fn json(sample: &Sample) -> anyhow::Result<String> {
    Ok(serde_json::to_string_pretty(sample)?)
}

/// A least-squares line through `points` (seconds, bytes): bytes per
/// second and r², or `None` with fewer than three points or no spread.
fn fit(points: &[(f64, f64)]) -> Option<(f64, f64)> {
    if points.len() < 3 {
        return None;
    }
    let n = points.len() as f64;
    let mean_x = points.iter().map(|p| p.0).sum::<f64>() / n;
    let mean_y = points.iter().map(|p| p.1).sum::<f64>() / n;
    let (mut sxy, mut sxx, mut syy) = (0.0, 0.0, 0.0);
    for (x, y) in points {
        sxy += (x - mean_x) * (y - mean_y);
        sxx += (x - mean_x) * (x - mean_x);
        syy += (y - mean_y) * (y - mean_y);
    }
    if sxx <= 0.0 {
        return None;
    }
    let slope = sxy / sxx;
    let r2 = if syy <= 0.0 {
        0.0
    } else {
        (sxy * sxy) / (sxx * syy)
    };
    Some((slope, r2))
}

/// One process's history over a watch.
struct Track {
    role: Role,
    label: String,
    points: Vec<(f64, f64)>,
    first_seen: f64,
    last_seen: f64,
}

/// Settings for `--memory-watch`.
#[derive(Clone, Debug)]
pub(crate) struct Watch {
    /// How long to sample for.
    pub(crate) duration: Duration,
    /// Time between samples.
    pub(crate) interval: Duration,
    /// A CSV file to append every process of every sample to.
    pub(crate) log: Option<PathBuf>,
}

/// `--memory-watch`: samples until `watch.duration` has passed, printing a
/// line per sample and a growth summary at the end.
///
/// # Errors
///
/// Returns an error when the first sample cannot be taken or the log
/// cannot be written.
pub(crate) fn watch(claude_dir: &Path, watch: &Watch) -> anyhow::Result<()> {
    let mut log = match &watch.log {
        Some(path) => Some(open_log(path)?),
        None => None,
    };
    let started = Instant::now();
    let mut tracks: BTreeMap<u32, Track> = BTreeMap::new();
    let mut first: Option<Sample> = None;
    let mut out = std::io::stdout().lock();
    writeln!(
        out,
        "Sampling Claude's memory every {} for {}. Ctrl-C stops early (the log keeps every sample).\n",
        format::window(watch.interval),
        format::window(watch.duration)
    )?;
    writeln!(
        out,
        "{:<8} {:>5} {:>11} {:>11} {:>11} {:>11}",
        "TIME", "PROCS", "DESKTOP", "Δ START", "CODE", "Δ START"
    )?;
    let (last, last_at) = loop {
        let tick = Instant::now();
        let elapsed = started.elapsed().as_secs_f64();
        let current = match sample(claude_dir) {
            Ok(current) => current,
            Err(error) if first.is_some() && started.elapsed() < watch.duration => {
                writeln!(out, "sample failed: {error:#}")?;
                std::thread::sleep(watch.interval);
                continue;
            }
            Err(error) => return Err(error),
        };
        for entry in &current.processes {
            let track = tracks.entry(entry.pid).or_insert_with(|| Track {
                role: entry.role,
                label: entry.label(),
                points: Vec::new(),
                first_seen: elapsed,
                last_seen: elapsed,
            });
            track.points.push((elapsed, entry.bytes() as f64));
            track.last_seen = elapsed;
            track.role = entry.role;
        }
        if let Some(log) = log.as_mut() {
            append_log(log, &current)?;
        }
        let base = first.get_or_insert_with(|| current.clone());
        let time = jiff::ZonedDateTime::now().strftime("%H:%M:%S").to_string();
        writeln!(
            out,
            "{time:<8} {:>5} {:>11} {:>11} {:>11} {:>11}",
            current.processes.len(),
            bytes(current.desktop()),
            delta(current.desktop() as i64 - base.desktop() as i64),
            bytes(current.code()),
            delta(current.code() as i64 - base.code() as i64),
        )?;
        out.flush()?;
        if started.elapsed() + watch.interval > watch.duration {
            break (current, elapsed);
        }
        std::thread::sleep(watch.interval.saturating_sub(tick.elapsed()));
    };
    if let Some(first) = first {
        let span = Duration::from_secs_f64(last_at);
        write!(out, "\n{}", summary(&first, &last, &tracks, span))?;
    }
    Ok(())
}

/// The end-of-watch report.
fn summary(
    first: &Sample,
    last: &Sample,
    tracks: &BTreeMap<u32, Track>,
    elapsed: Duration,
) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    let mut out = String::new();
    let hours = elapsed.as_secs_f64() / 3600.0;
    let _ = writeln!(out, "Over {}:", format::window(elapsed));
    for (label, start, end) in [
        ("Desktop app", first.desktop(), last.desktop()),
        ("Claude Code", first.code(), last.code()),
    ] {
        let change = end as i64 - start as i64;
        let per_hour = if hours > 0.0 {
            change as f64 / MIB / hours
        } else {
            0.0
        };
        let _ = writeln!(
            out,
            "  {label:<12} {} → {} ({}, {per_hour:+.0} MiB/h)",
            bytes(start),
            bytes(end),
            delta(change)
        );
    }

    let end = elapsed.as_secs_f64();
    let mut growers: Vec<(&u32, &Track, f64, f64)> = tracks
        .iter()
        .filter_map(|(pid, track)| {
            let (slope, r2) = fit(&track.points)?;
            Some((pid, track, slope * 3600.0 / MIB, r2))
        })
        .collect();
    growers.sort_by(|a, b| b.2.total_cmp(&a.2));
    let _ = writeln!(
        out,
        "\n{:>7}  {:<12} {:<28} {:>11} {:>11} {:>10} {:>5}",
        "PID", "ROLE", "WHAT", "START", "END", "MiB/h", "r²"
    );
    for (pid, track, per_hour, r2) in growers.iter().take(12) {
        let first_bytes = track.points.first().map_or(0, |p| p.1 as u64);
        let last_bytes = track.points.last().map_or(0, |p| p.1 as u64);
        let _ = writeln!(
            out,
            "{pid:>7}  {:<12} {:<28} {:>11} {:>11} {per_hour:>+10.1} {r2:>5.2}",
            track.role.label(),
            format::truncate(&track.label, 28),
            bytes(first_bytes),
            bytes(last_bytes)
        );
    }

    let leaking: Vec<_> = growers
        .iter()
        .filter(|(_, track, per_hour, r2)| {
            let grown = track.points.last().map_or(0.0, |p| p.1)
                - track.points.first().map_or(0.0, |p| p.1);
            *per_hour >= 20.0 && *r2 >= 0.6 && grown >= 32.0 * MIB
        })
        .collect();
    let exited: Vec<_> = tracks
        .values()
        .filter(|track| end - track.last_seen > 0.5)
        .collect();
    let appeared: Vec<_> = tracks
        .values()
        .filter(|track| track.first_seen > 0.5)
        .collect();
    let _ = writeln!(out);
    if leaking.is_empty() {
        let _ = writeln!(
            out,
            "• No process grew steadily (≥20 MiB/h with r² ≥ 0.6 and ≥32 MiB in total)."
        );
    } else {
        for (pid, track, per_hour, r2) in &leaking {
            let _ = writeln!(
                out,
                "• pid {pid} ({} {}) grew steadily at {per_hour:+.0} MiB/h (r² {r2:.2}): \
                 memory taken and not given back.",
                track.role.label(),
                track.label
            );
        }
    }
    if !exited.is_empty() {
        let freed: f64 = exited
            .iter()
            .map(|track| track.points.last().map_or(0.0, |p| p.1))
            .sum();
        let _ = writeln!(
            out,
            "• {} process(es) exited during the watch, releasing {}.",
            exited.len(),
            bytes(freed as u64)
        );
    }
    if !appeared.is_empty() {
        let _ = writeln!(
            out,
            "• {} process(es) started during the watch.",
            appeared.len()
        );
    }
    for note in findings(last) {
        let _ = writeln!(out, "• {note}");
    }
    out
}

/// Opens the CSV log for appending, writing the header if it is new.
fn open_log(path: &Path) -> anyhow::Result<std::fs::File> {
    let fresh = std::fs::metadata(path).map_or(true, |meta| meta.len() == 0);
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| anyhow::anyhow!("could not open {}: {error}", path.display()))?;
    if fresh {
        writeln!(
            file,
            "time,pid,ppid,role,session,status,idle_secs,private_bytes,working_set_bytes,handles"
        )?;
    }
    Ok(file)
}

/// Appends one row per process.
fn append_log(file: &mut std::fs::File, sample: &Sample) -> anyhow::Result<()> {
    let mut text = String::new();
    for entry in &sample.processes {
        let (session, status, idle) = match &entry.session {
            Some(session) => (
                csv_field(&session.label()),
                session.status.clone().unwrap_or_default(),
                session.idle_secs.map(|s| s.to_string()).unwrap_or_default(),
            ),
            None => (String::new(), String::new(), String::new()),
        };
        let _ = writeln!(
            text,
            "{},{},{},{},{session},{status},{idle},{},{},{}",
            sample.taken_at,
            entry.pid,
            entry.ppid,
            entry.role.label(),
            entry
                .private_bytes
                .map(|b| b.to_string())
                .unwrap_or_default(),
            entry.working_set_bytes,
            entry.handles.map(|h| h.to_string()).unwrap_or_default(),
        );
    }
    file.write_all(text.as_bytes())?;
    file.flush()?;
    Ok(())
}

/// Quotes a CSV field when it needs it.
fn csv_field(text: &str) -> String {
    if text.contains([',', '"', '\n']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Role, SessionInfo, build, bytes, classify, csv_field, fit, helper_type, idle_sessions,
        remove_sidecars,
    };
    use crate::memory::probe::Proc;
    use std::collections::HashMap;
    use std::time::Duration;

    fn proc(pid: u32, name: &str, exe: &str, command: &str, private: u64) -> Proc {
        Proc {
            pid,
            ppid: 1,
            name: name.to_owned(),
            exe: Some(exe.to_owned()),
            command: command.to_owned(),
            working_set: private / 2,
            private: Some(private),
            handles: Some(10),
        }
    }

    const DESKTOP: &str = r"C:\Program Files\WindowsApps\Claude_6.1.0_x64__abc\app\Claude.exe";
    const CODE: &str =
        r"C:\Users\u\AppData\Local\Claude-Data\claude_abc\claude-code\2.1\x\claude.exe";

    #[test]
    fn desktop_processes_are_told_apart_by_type() -> anyhow::Result<()> {
        let cases = [
            ("", Some(Role::DesktopMain)),
            ("\"x\" --type=renderer --foo", Some(Role::DesktopRenderer)),
            ("--type=gpu-process", Some(Role::DesktopGpu)),
            (
                "--type=utility --utility-sub-type=x",
                Some(Role::DesktopUtility),
            ),
            ("--type=crashpad-handler", Some(Role::DesktopCrashpad)),
            ("--type=zygote", Some(Role::DesktopOther)),
        ];
        for (command, expected) in cases {
            let p = proc(1, "claude.exe", DESKTOP, command, 1);
            assert_eq!(classify(&p, false), expected, "{command:?}");
        }
        Ok(())
    }

    #[test]
    fn code_processes_need_a_sidecar_to_be_sessions() -> anyhow::Result<()> {
        let p = proc(2, "claude.exe", CODE, "", 1);
        assert_eq!(classify(&p, true), Some(Role::CodeSession), "with sidecar");
        assert_eq!(classify(&p, false), Some(Role::CodeUntracked), "without");
        let node = proc(
            3,
            "node.exe",
            r"C:\node\node.exe",
            "node C:/npm/node_modules/@anthropic-ai/claude-code/cli.js",
            1,
        );
        assert_eq!(
            classify(&node, false),
            Some(Role::CodeUntracked),
            "npm install"
        );
        let other = proc(4, "node.exe", r"C:\node\node.exe", "node server.js", 1);
        assert_eq!(classify(&other, false), None, "unrelated node");
        let me = proc(5, "claudemon.exe", r"C:\bin\claudemon.exe", "", 1);
        assert_eq!(classify(&me, false), None, "claudemon itself");
        Ok(())
    }

    #[test]
    fn a_sample_matches_sessions_and_sorts() -> anyhow::Result<()> {
        let procs = vec![
            proc(10, "claude.exe", DESKTOP, "--type=renderer", 100),
            proc(11, "claude.exe", DESKTOP, "", 50),
            proc(12, "claude.exe", CODE, "", 700),
        ];
        let mut sessions = HashMap::new();
        sessions.insert(
            12,
            SessionInfo {
                id: "abc".to_owned(),
                name: Some("Spout".to_owned()),
                status: Some("idle".to_owned()),
                idle_secs: Some(200_000),
                entrypoint: Some("claude-desktop".to_owned()),
            },
        );
        let sample = build(procs, &sessions, jiff::Timestamp::UNIX_EPOCH);
        let roles: Vec<Role> = sample.processes.iter().map(|e| e.role).collect();
        assert_eq!(
            roles,
            [Role::DesktopMain, Role::DesktopRenderer, Role::CodeSession],
            "desktop first"
        );
        assert_eq!(sample.desktop(), 150, "desktop total");
        assert_eq!(sample.code(), 700, "code total");
        let notes = super::findings(&sample);
        assert!(
            notes.iter().any(|n| n.contains("idle for more than")),
            "a long-idle session is called out: {notes:?}"
        );
        Ok(())
    }

    #[test]
    fn only_long_idle_sessions_are_kill_candidates() -> anyhow::Result<()> {
        let mut sessions = HashMap::new();
        for (pid, status, idle) in [
            (1, "idle", 200_000),
            (2, "busy", 200_000),
            (3, "waiting", 200_000),
            (4, "idle", 60),
        ] {
            sessions.insert(
                pid,
                SessionInfo {
                    id: pid.to_string(),
                    name: None,
                    status: Some(status.to_owned()),
                    idle_secs: Some(idle),
                    entrypoint: None,
                },
            );
        }
        let procs = (1..=5)
            .map(|pid| proc(pid, "claude.exe", CODE, "", 1))
            .collect();
        let sample = build(procs, &sessions, jiff::Timestamp::UNIX_EPOCH);
        let pids: Vec<u32> = idle_sessions(&sample, Duration::from_secs(86_400))
            .iter()
            .map(|entry| entry.pid)
            .collect();
        assert_eq!(pids, [1], "busy, waiting, recent and untracked are spared");
        Ok(())
    }

    #[test]
    fn only_a_matching_sidecar_is_removed() -> anyhow::Result<()> {
        let dir = std::env::temp_dir().join(format!("claudemon-sidecar-{}", std::process::id()));
        let sessions_dir = dir.join("sessions");
        std::fs::create_dir_all(&sessions_dir)?;
        std::fs::write(sessions_dir.join("7.json"), r#"{"pid":7,"sessionId":"a"}"#)?;
        std::fs::write(
            sessions_dir.join("8.json"),
            r#"{"pid":8,"sessionId":"other"}"#,
        )?;
        let mut sessions = HashMap::new();
        for (pid, id) in [(7, "a"), (8, "b")] {
            sessions.insert(
                pid,
                SessionInfo {
                    id: id.to_owned(),
                    name: None,
                    status: Some("idle".to_owned()),
                    idle_secs: Some(1),
                    entrypoint: None,
                },
            );
        }
        let procs = [7, 8]
            .map(|pid| proc(pid, "claude.exe", CODE, "", 1))
            .into();
        let sample = build(procs, &sessions, jiff::Timestamp::UNIX_EPOCH);
        let ended: Vec<_> = sample.processes.iter().collect();
        let removed = remove_sidecars(&dir, &ended);
        let kept = sessions_dir.join("8.json").exists();
        let gone = !sessions_dir.join("7.json").exists();
        std::fs::remove_dir_all(&dir)?;
        assert_eq!(removed, 1, "one sidecar matched");
        assert!(gone, "the matching sidecar is removed");
        assert!(kept, "a sidecar naming another session is kept");
        Ok(())
    }

    #[test]
    fn a_line_fit_finds_steady_growth() -> anyhow::Result<()> {
        let steady: Vec<(f64, f64)> = (0..10)
            .map(|i| (f64::from(i), 5.0 * f64::from(i)))
            .collect();
        let (slope, r2) = fit(&steady).ok_or_else(|| anyhow::anyhow!("no fit"))?;
        assert!((slope - 5.0).abs() < 1e-9, "slope {slope}");
        assert!((r2 - 1.0).abs() < 1e-9, "r² {r2}");
        let flat = [(0.0, 3.0), (1.0, 3.0), (2.0, 3.0)];
        let (slope, _) = fit(&flat).ok_or_else(|| anyhow::anyhow!("no fit"))?;
        assert!(slope.abs() < 1e-9, "flat slope {slope}");
        assert!(fit(&[(0.0, 1.0), (1.0, 2.0)]).is_none(), "too few points");
        Ok(())
    }

    #[test]
    fn small_helpers() -> anyhow::Result<()> {
        assert_eq!(helper_type("x --type=renderer y"), Some("renderer"), "type");
        assert_eq!(helper_type("x"), None, "no type");
        assert_eq!(bytes(512 * 1024 * 1024), "512 MiB", "MiB");
        assert_eq!(bytes(3 * 1024 * 1024 * 1024), "3.00 GiB", "GiB");
        assert_eq!(csv_field("a,b"), "\"a,b\"", "quoted");
        assert_eq!(csv_field("plain"), "plain", "bare");
        Ok(())
    }
}
