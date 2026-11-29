// ============================================================================
// Module:       sources
// Description:  Every place sessions come from (this machine, running WSL
//               distributions, SSH hosts, the claude.ai account) and the
//               merge into one view.
//
// Dependencies: crate::store for local reading; submodules wsl (discovery),
//               ssh (remote streams), stream (the frame format), claude_ai
//               (the account's sessions)
// ============================================================================

//! Sources of sessions, and merging them.
//!
//! A source is anything that yields a [`SourceData`]: a [`Store`] over a
//! Claude Code directory this process can read (the local one, or a WSL
//! distribution's through `\\wsl.localhost`), an SSH host streaming
//! frames from its own claudemon, or the claude.ai account's sessions,
//! mirrored to disk in the background. [`Sources::collect`] tags each
//! session with where it runs and sums the rest, so the UI and reports see
//! one machine-spanning picture plus a status line per source.
//!
//! WSL distributions come and go, so they are rediscovered every
//! [`WSL_RESCAN`]. A remote source whose last frame is older than
//! [`Query::stale_after`] keeps its calendar figures (still true) but
//! contributes no live sessions (no longer known).
//!
//! The claude.ai source is told on every refresh which machines and
//! directories the other sources cover, so a Remote Control session one of
//! them already reads is not counted again.

mod claude_ai;
mod ssh;
mod stream;
mod wsl;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use jiff::civil::Date;

use crate::app::Data;
use crate::snapshot::{
    DailyTotal, ModelTotal, PeriodTotals, SessionState, Snapshot, SourceHealth, SourceKind,
    SourceStatus, Totals,
};
use crate::store::{self, Store};

use claude_ai::{ClaudeAiSource, Known};

pub(crate) use ssh::Target;
pub(crate) use stream::encode;

/// How often running WSL distributions are looked for again.
const WSL_RESCAN: Duration = Duration::from_secs(60);

/// What one source reports: the same shape the store answers with.
#[derive(Clone, Debug, Default)]
pub(crate) struct SourceData {
    /// Its visible sessions.
    pub(crate) sessions: Vec<Snapshot>,
    /// Its calendar totals.
    pub(crate) totals: Totals,
    /// Its per-day totals, oldest first.
    pub(crate) daily: Vec<DailyTotal>,
    /// Its per-model totals.
    pub(crate) models: Vec<ModelTotal>,
    /// The Remote Control machine id of the machine it reads, when known.
    pub(crate) machine_id: Option<String>,
}

impl SourceData {
    /// Everything `store` knows, for the query's window and day span.
    pub(crate) fn from_store(store: &Store, query: &Query) -> Self {
        Self {
            sessions: store.snapshots(query.window),
            totals: store.totals(),
            daily: store.daily(query.days),
            models: store.models(),
            machine_id: store.machine_id(),
        }
    }
}

/// The figures every source is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Query {
    /// Rolling window for rates.
    pub(crate) window: Duration,
    /// How often sources refresh.
    pub(crate) interval: Duration,
    /// Days of history.
    pub(crate) days: usize,
    /// Whether long-ended sessions are listed.
    pub(crate) all: bool,
}

impl Query {
    /// How old a remote frame may be before its live sessions are dropped.
    fn stale_after(&self) -> Duration {
        (self.interval * 5).max(Duration::from_secs(30))
    }
}

/// Which WSL distributions to read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WslFilter {
    /// Every running distribution.
    All,
    /// Only these, when running.
    Only(Vec<String>),
}

impl WslFilter {
    fn admits(&self, distro: &str) -> bool {
        match self {
            Self::All => true,
            Self::Only(names) => names.iter().any(|name| name.eq_ignore_ascii_case(distro)),
        }
    }
}

/// A store with the name and kind it is shown under.
#[derive(Debug)]
struct Named {
    name: String,
    kind: SourceKind,
    store: Store,
}

/// The WSL side: what to look for, and what was found.
#[derive(Debug)]
struct Wsl {
    filter: WslFilter,
    stores: Vec<Named>,
    scanned: Option<Instant>,
}

/// Every source being read.
#[derive(Debug)]
pub(crate) struct Sources {
    query: Query,
    local: Option<Named>,
    wsl: Option<Wsl>,
    ssh: Vec<ssh::SshSource>,
    claude_ai: Option<ClaudeAiSource>,
}

impl Sources {
    /// Sources reading `local` (if any), WSL distributions matching `wsl`
    /// (if any), each SSH `target`, and, when `claude_ai` names the Claude
    /// Code directory whose sign-in to use, the claude.ai account. SSH
    /// connections and the claude.ai mirror start at once.
    pub(crate) fn new(
        query: Query,
        local: Option<Store>,
        wsl: Option<WslFilter>,
        targets: Vec<Target>,
        claude_ai: Option<PathBuf>,
    ) -> Self {
        let local = local.map(|store| Named {
            name: "local".to_owned(),
            kind: SourceKind::Local,
            store,
        });
        let claude_ai = claude_ai.map(|config_dir| {
            let known = Known {
                machine_ids: local
                    .iter()
                    .filter_map(|named| named.store.machine_id())
                    .collect(),
                dirs: local
                    .iter()
                    .map(|named| named.store.config_dir().to_path_buf())
                    .collect(),
            };
            ClaudeAiSource::start(config_dir, query.days, query.all, known)
        });
        Self {
            query,
            local,
            wsl: wsl.map(|filter| Wsl {
                filter,
                stores: Vec::new(),
                scanned: None,
            }),
            ssh: targets
                .into_iter()
                .map(|target| ssh::SshSource::start(target, query))
                .collect(),
            claude_ai,
        }
    }

    /// Whether any source is remote, so a one-shot report should wait for it.
    pub(crate) fn has_remote(&self) -> bool {
        !self.ssh.is_empty() || self.claude_ai.is_some()
    }

    /// Re-reads the local and WSL directories, rediscovering WSL when due,
    /// and the claude.ai mirror. SSH sources and the mirror's downloads
    /// update on their own threads.
    pub(crate) fn refresh(&mut self) {
        if let Some(local) = &mut self.local {
            local.store.refresh();
        }
        if let Some(wsl) = &mut self.wsl {
            if wsl.scanned.is_none_or(|at| at.elapsed() >= WSL_RESCAN) {
                rescan(wsl, self.query.all);
            }
            for named in &mut wsl.stores {
                named.store.refresh();
            }
        }
        let known = self.known();
        if let Some(claude_ai) = &mut self.claude_ai {
            claude_ai.set_known(known);
            claude_ai.store_mut().refresh();
        }
    }

    /// The machines and directories every source but claude.ai covers.
    fn known(&self) -> Known {
        let stores: Vec<&Named> = self
            .local
            .iter()
            .chain(self.wsl.iter().flat_map(|wsl| wsl.stores.iter()))
            .collect();
        let mut machine_ids: std::collections::HashSet<String> = stores
            .iter()
            .filter_map(|named| named.store.machine_id())
            .collect();
        machine_ids.extend(self.ssh.iter().filter_map(ssh::SshSource::machine_id));
        Known {
            machine_ids,
            dirs: stores
                .iter()
                .map(|named| named.store.config_dir().to_path_buf())
                .collect(),
        }
    }

    /// Writes each store's parse cache if due (`force`: regardless).
    pub(crate) fn save_caches(&mut self, force: bool) {
        let stores = self
            .local
            .iter_mut()
            .map(|named| (named.name.as_str(), &mut named.store))
            .chain(
                self.wsl
                    .iter_mut()
                    .flat_map(|wsl| wsl.stores.iter_mut())
                    .map(|named| (named.name.as_str(), &mut named.store)),
            )
            .chain(
                self.claude_ai
                    .iter_mut()
                    .map(|source| (claude_ai::NAME, source.store_mut())),
            );
        for (name, store) in stores {
            if let Err(error) = store.save_cache(force) {
                log::warn!("could not save the {name} parse cache: {error:#}");
            }
        }
    }

    /// Lists long-ended sessions too, or stops. SSH streams are restarted
    /// so the remote side applies it.
    pub(crate) fn set_include_all(&mut self, all: bool) {
        self.query.all = all;
        let stores = self
            .local
            .iter_mut()
            .chain(self.wsl.iter_mut().flat_map(|wsl| wsl.stores.iter_mut()));
        for named in stores {
            named.store.set_include_all(all);
        }
        if let Some(claude_ai) = &mut self.claude_ai {
            claude_ai.store_mut().set_include_all(all);
        }
        let targets: Vec<Target> = self.ssh.iter().map(|s| s.target().clone()).collect();
        self.ssh.clear();
        self.ssh = targets
            .into_iter()
            .map(|target| ssh::SshSource::start(target, self.query))
            .collect();
    }

    /// Waits until every SSH source has sent a frame or failed, and the
    /// claude.ai mirror has finished a pass, or `timeout`.
    pub(crate) fn wait_for_remotes(&self, timeout: Duration) {
        let until = Instant::now() + timeout;
        let settled = |sources: &Self| {
            sources.ssh.iter().all(ssh::SshSource::settled)
                && sources
                    .claude_ai
                    .as_ref()
                    .is_none_or(ClaudeAiSource::settled)
        };
        while Instant::now() < until && !settled(self) {
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Everything, merged, with a status line per source.
    pub(crate) fn collect(&self) -> Data {
        let mut parts: Vec<(SourceStatus, SourceData)> = Vec::new();
        let stores = self
            .local
            .iter()
            .chain(self.wsl.iter().flat_map(|wsl| wsl.stores.iter()));
        for named in stores {
            let data = SourceData::from_store(&named.store, &self.query);
            let status = status_for(
                &named.name,
                named.kind,
                SourceHealth::Ok,
                named.store.config_dir().display().to_string(),
                None,
                None,
                &data,
            );
            parts.push((status, data));
        }
        for source in &self.ssh {
            let report = source.report();
            let mut data = report.data.unwrap_or_default();
            let age = report.received.map(|at| at.elapsed());
            let stale = age.is_none_or(|age| age > self.query.stale_after());
            if stale {
                data.sessions.clear();
            }
            let status = status_for(
                &source.target().name(),
                SourceKind::Ssh,
                report.health,
                source.command_line(),
                report.message,
                age.map(|age| i64::try_from(age.as_secs()).unwrap_or(i64::MAX)),
                &data,
            );
            parts.push((status, data));
        }
        if let Some(source) = &self.claude_ai {
            let report = source.report();
            let mut data = SourceData::from_store(source.store(), &self.query);
            if report.stale {
                // The sidecars say what was live when it last worked.
                data.sessions.clear();
            }
            let status = status_for(
                claude_ai::NAME,
                SourceKind::ClaudeAi,
                report.health,
                source.location(),
                report.message,
                report
                    .synced
                    .map(|age| i64::try_from(age.as_secs()).unwrap_or(i64::MAX)),
                &data,
            );
            parts.push((status, data));
        }
        merge(parts, self.query.days)
    }
}

/// Looks for WSL Claude directories again, keeping stores already open and
/// saving the cache of any that went away.
fn rescan(wsl: &mut Wsl, all: bool) {
    wsl.scanned = Some(Instant::now());
    let found: Vec<wsl::Found> = wsl::running_distros()
        .into_iter()
        .filter(|distro| wsl.filter.admits(distro))
        .flat_map(|distro| wsl::claude_dirs(&distro))
        .collect();
    let named: Vec<(String, PathBuf)> = found
        .iter()
        .map(|dir| {
            let users = found
                .iter()
                .filter(|other| other.distro == dir.distro)
                .count();
            (wsl::source_name(dir, users), dir.dir.clone())
        })
        .collect();
    let mut kept: Vec<Named> = Vec::new();
    for mut old in std::mem::take(&mut wsl.stores) {
        if named.iter().any(|(name, _)| *name == old.name) {
            kept.push(old);
        } else {
            if let Err(error) = old.store.save_cache(true) {
                log::warn!("could not save the {} parse cache: {error:#}", old.name);
            }
            log::info!("{} is no longer running", old.name);
        }
    }
    for (name, dir) in named {
        if kept.iter().any(|existing| existing.name == name) {
            continue;
        }
        log::info!("reading {name} at {}", dir.display());
        let cache = store::cache_path_for(&name);
        kept.push(Named {
            name,
            kind: SourceKind::Wsl,
            store: Store::new(dir, all, cache),
        });
    }
    kept.sort_by(|a, b| a.name.cmp(&b.name));
    wsl.stores = kept;
}

/// The status line for one source.
fn status_for(
    name: &str,
    kind: SourceKind,
    health: SourceHealth,
    location: String,
    message: Option<String>,
    updated_secs: Option<i64>,
    data: &SourceData,
) -> SourceStatus {
    SourceStatus {
        name: name.to_owned(),
        kind,
        health,
        location,
        message,
        sessions: data.sessions.len(),
        live: data
            .sessions
            .iter()
            .filter(|session| session.state != SessionState::Ended)
            .count(),
        load_per_min: data.sessions.iter().map(|s| s.load_per_min).sum(),
        cost_per_hour: data.sessions.iter().map(|s| s.cost_per_hour).sum(),
        cost_today: data.totals.today.cost,
        updated_secs,
    }
}

/// Merges every source's figures into one, tagging sessions with their source.
pub(crate) fn merge(parts: Vec<(SourceStatus, SourceData)>, days: usize) -> Data {
    let mut sessions = Vec::new();
    let mut totals = Totals::default();
    let mut daily: BTreeMap<Date, PeriodTotals> = BTreeMap::new();
    let mut models: BTreeMap<String, ModelTotal> = BTreeMap::new();
    let mut statuses = Vec::new();
    for (status, data) in parts {
        for mut session in data.sessions {
            session.source.clone_from(&status.name);
            sessions.push(session);
        }
        totals.merge(data.totals);
        for day in data.daily {
            daily.entry(day.date).or_default().merge(day.totals);
        }
        for model in data.models {
            let entry = models
                .entry(model.model.clone())
                .or_insert_with(|| ModelTotal {
                    model: model.model.clone(),
                    sessions: 0,
                    totals: Totals::default(),
                });
            entry.sessions += model.sessions;
            entry.totals.merge(model.totals);
        }
        statuses.push(status);
    }
    sessions.sort_by(|a, b| b.load_per_min.total_cmp(&a.load_per_min));
    let skip = daily.len().saturating_sub(days.max(1));
    let daily = daily
        .into_iter()
        .skip(skip)
        .map(|(date, totals)| DailyTotal { date, totals })
        .collect();
    let mut models: Vec<ModelTotal> = models.into_values().collect();
    models.sort_by(|a, b| {
        b.totals
            .month
            .cost
            .total_cmp(&a.totals.month.cost)
            .then(b.totals.all_time.load.total_cmp(&a.totals.all_time.load))
    });
    Data {
        sessions,
        totals,
        daily,
        models,
        sources: statuses,
    }
}

#[cfg(test)]
mod tests {
    use super::{SourceData, WslFilter, merge, status_for};
    use crate::app::tests::session;
    use crate::snapshot::{
        DailyTotal, ModelTotal, PeriodTotals, SourceHealth, SourceKind, Tokens, Totals,
    };

    fn period(requests: u64, cost: f64) -> PeriodTotals {
        PeriodTotals {
            tokens: Tokens {
                output: requests,
                ..Tokens::default()
            },
            load: requests as f64 * 5.0,
            requests,
            cost,
        }
    }

    fn part(
        name: &str,
        kind: SourceKind,
        load: f64,
        day: i8,
    ) -> anyhow::Result<(crate::snapshot::SourceStatus, SourceData)> {
        let totals = Totals {
            today: period(10, 1.0),
            all_time: period(100, 10.0),
            ..Totals::default()
        };
        let data = SourceData {
            sessions: vec![session(&name.replace(':', ""), name, load)],
            totals,
            daily: vec![DailyTotal {
                date: jiff::civil::Date::new(2026, 11, day)?,
                totals: period(10, 1.0),
            }],
            models: vec![ModelTotal {
                model: "claude-opus-5-5".to_owned(),
                sessions: 1,
                totals,
            }],
            machine_id: None,
        };
        let status = status_for(
            name,
            kind,
            SourceHealth::Ok,
            String::new(),
            None,
            None,
            &data,
        );
        Ok((status, data))
    }

    #[test]
    fn sources_merge_into_one_picture() -> anyhow::Result<()> {
        let data = merge(
            vec![
                part("local", SourceKind::Local, 100.0, 27)?,
                part("ssh:devbox", SourceKind::Ssh, 900.0, 27)?,
                part("wsl:Debian", SourceKind::Wsl, 50.0, 26)?,
            ],
            30,
        );
        assert_eq!(data.sessions.len(), 3, "every source's sessions");
        assert_eq!(
            data.sessions.first().map(|s| s.source.as_str()),
            Some("ssh:devbox"),
            "sessions are tagged with their source and sorted by load"
        );
        assert_eq!(data.totals.today.requests, 30, "totals add up");
        assert!(
            (data.totals.all_time.cost - 30.0).abs() < 1e-9,
            "costs add up"
        );
        assert_eq!(data.daily.len(), 2, "days merge by date");
        assert_eq!(
            data.daily.last().map(|d| d.totals.requests),
            Some(20),
            "same day sums"
        );
        assert_eq!(data.models.len(), 1, "models merge by name");
        assert_eq!(
            data.models.first().map(|m| m.sessions),
            Some(3),
            "session counts add"
        );
        assert_eq!(data.sources.len(), 3, "a status per source");
        Ok(())
    }

    #[test]
    fn the_day_span_is_kept() -> anyhow::Result<()> {
        let data = merge(
            vec![
                part("local", SourceKind::Local, 1.0, 25)?,
                part("ssh:devbox", SourceKind::Ssh, 1.0, 27)?,
            ],
            1,
        );
        assert_eq!(data.daily.len(), 1, "only the most recent day");
        assert_eq!(
            data.daily.first().map(|d| d.date.day()),
            Some(27),
            "the newest is kept"
        );
        Ok(())
    }

    #[test]
    fn the_wsl_filter_matches_names_case_insensitively() -> anyhow::Result<()> {
        assert!(WslFilter::All.admits("Debian"), "all");
        let only = WslFilter::Only(vec!["debian".to_owned()]);
        assert!(only.admits("Debian"), "case-insensitive");
        assert!(!only.admits("Ubuntu"), "others excluded");
        Ok(())
    }
}
