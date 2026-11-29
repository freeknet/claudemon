// ============================================================================
// Module:       sources::claude_ai
// Description:  Every session on the user's claude.ai account (Remote
//               Control sessions on other machines, and cloud sessions) as a
//               source, mirrored in the background and read by a Store.
//
// Dependencies: std::thread; submodules api (requests), mirror (the files);
//               crate::store for reading the mirror
// ============================================================================

//! The claude.ai source.
//!
//! claude.ai knows about every session on the account: the ones this
//! machine runs with Remote Control on, the ones other machines run, and
//! cloud sessions started from claude.ai/code, the desktop app or a phone.
//! A background thread lists them every [`POLL`], fetches the new events of
//! each one that changed, and appends them to a [`mirror::Mirror`] that an
//! ordinary [`Store`] reads on the UI thread. The UI never waits on the
//! network, and later runs only fetch what was added.
//!
//! A session another source already reads must not be counted twice. A
//! Remote Control session carries the `machine-id` of the machine running
//! it; when that is this machine, a WSL distribution or an SSH host, it is
//! left to that source. One without the tag is looked up by its first
//! response id in the local transcripts, which record the same id.
//!
//! History reaches back as far as the days being shown: older sessions are
//! not fetched.

mod api;
mod mirror;

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::snapshot::SourceHealth;
use crate::store::{self, Store};
use api::{ApiError, Credentials, Event, RemoteSession};
use mirror::{Entry, Mirror, Verdict};

/// The name the source is shown under.
pub(crate) const NAME: &str = "claude.ai";
/// How often the session list is read.
const POLL: Duration = Duration::from_secs(20);
/// How often the whole list is read, not just its first page.
const FULL_LIST_EVERY: Duration = Duration::from_secs(600);
/// Sessions per page on a routine poll: the recently active ones.
const RECENT_PAGE: u32 = 25;
/// Sessions per page when reading the whole list.
const FULL_PAGE: u32 = 100;
/// Most pages read when listing everything.
const MAX_LIST_PAGES: usize = 20;
/// Events per page. Large pages cost little more time than small ones.
const EVENT_PAGE: u32 = 1_000;
/// Most event pages read for one session in one pass; the rest follow on
/// the next pass, so one long session cannot hold up the others.
const MAX_EVENT_PAGES: usize = 10;
/// Longest a pass spends on sessions it has never read before; the rest
/// follow straight after, so live sessions keep updating meanwhile.
const INDEX_BUDGET: Duration = Duration::from_secs(15);
/// Longest wait after repeated failures.
const MAX_BACKOFF: Duration = Duration::from_secs(300);
/// Live sessions are no longer trusted once the last good pass is this old.
const STALE_AFTER: Duration = Duration::from_secs(300);

/// What other sources read, so their sessions are not mirrored too.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Known {
    /// Remote Control machine ids of this machine, WSL distributions and
    /// SSH hosts.
    pub(crate) machine_ids: HashSet<String>,
    /// Claude Code directories readable here, to look sessions up in.
    pub(crate) dirs: Vec<PathBuf>,
}

/// What the background thread last reported.
#[derive(Debug)]
struct Shared {
    health: SourceHealth,
    message: Option<String>,
    synced: Option<Instant>,
    settled: bool,
}

/// The claude.ai source. Dropping it stops the background thread.
#[derive(Debug)]
pub(crate) struct ClaudeAiSource {
    store: Store,
    shared: Arc<Mutex<Shared>>,
    known: Arc<Mutex<Known>>,
    stop: Arc<AtomicBool>,
}

/// What the source reports to the collector.
#[derive(Debug)]
pub(crate) struct Report {
    /// Whether the last pass worked.
    pub(crate) health: SourceHealth,
    /// What is happening, or what went wrong.
    pub(crate) message: Option<String>,
    /// How long ago the last good pass finished.
    pub(crate) synced: Option<Duration>,
    /// Whether passes have been failing so long that its live sessions are
    /// too old to trust.
    pub(crate) stale: bool,
}

impl ClaudeAiSource {
    /// Starts mirroring the account `config_dir` is signed in to, keeping
    /// `days` of history, without counting what `known` covers.
    pub(crate) fn start(config_dir: PathBuf, days: usize, all: bool, known: Known) -> Self {
        let dir = store::data_dir("claude-ai")
            .unwrap_or_else(|| std::env::temp_dir().join("claudemon-claude-ai"));
        let source = Self {
            store: Store::new(dir.clone(), all, store::cache_path_for(NAME)),
            shared: Arc::new(Mutex::new(Shared {
                health: SourceHealth::Connecting,
                message: Some("connecting".to_owned()),
                synced: None,
                settled: false,
            })),
            known: Arc::new(Mutex::new(known)),
            stop: Arc::new(AtomicBool::new(false)),
        };
        let worker = Worker {
            config_dir,
            days,
            mirror: Mirror::open(dir),
            listed: BTreeMap::new(),
            shared: Arc::clone(&source.shared),
            known: Arc::clone(&source.known),
            stop: Arc::clone(&source.stop),
        };
        let spawned = std::thread::Builder::new()
            .name("claude.ai".to_owned())
            .spawn(move || worker.run());
        if let Err(error) = spawned {
            let mut shared = source.shared.lock().unwrap_or_else(PoisonError::into_inner);
            shared.health = SourceHealth::Error;
            shared.message = Some(format!("could not start a reader thread: {error}"));
            shared.settled = true;
        }
        source
    }

    /// The store reading the mirror.
    pub(crate) fn store(&self) -> &Store {
        &self.store
    }

    /// The store reading the mirror, to refresh.
    pub(crate) fn store_mut(&mut self) -> &mut Store {
        &mut self.store
    }

    /// Tells the background thread what other sources now cover.
    pub(crate) fn set_known(&self, known: Known) {
        let mut slot = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if *slot != known {
            *slot = known;
        }
    }

    /// Where the data comes from, for display.
    pub(crate) fn location(&self) -> String {
        format!(
            "your claude.ai account, mirrored to {}",
            self.store.config_dir().display()
        )
    }

    /// What the background thread has to say.
    pub(crate) fn report(&self) -> Report {
        let shared = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        let synced = shared.synced.map(|at| at.elapsed());
        Report {
            health: shared.health,
            message: shared.message.clone(),
            synced,
            stale: shared.health == SourceHealth::Error
                && synced.is_none_or(|age| age > STALE_AFTER),
        }
    }

    /// Whether the first pass has finished, well or not.
    pub(crate) fn settled(&self) -> bool {
        self.shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .settled
    }
}

impl Drop for ClaudeAiSource {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// The background thread's state.
struct Worker {
    config_dir: PathBuf,
    days: usize,
    mirror: Mirror,
    /// The latest listing of every session seen, by id.
    listed: BTreeMap<String, RemoteSession>,
    shared: Arc<Mutex<Shared>>,
    known: Arc<Mutex<Known>>,
    stop: Arc<AtomicBool>,
}

/// How a pass ended.
enum Pass {
    /// Up to date: wait a full poll.
    Done,
    /// Sessions are still to be indexed: go again straight away.
    More,
}

impl Worker {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    fn report(&self, health: SourceHealth, message: Option<String>, synced: bool) {
        let mut shared = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        shared.health = health;
        shared.message = message;
        if synced {
            shared.synced = Some(Instant::now());
        }
    }

    /// Passes until stopped, backing off while they fail.
    fn run(mut self) {
        let mut backoff = POLL;
        while !self.stopped() {
            let wait = match self.pass() {
                Ok(Pass::Done) => {
                    backoff = POLL;
                    self.report(SourceHealth::Ok, None, true);
                    POLL
                }
                Ok(Pass::More) => Duration::from_secs(1),
                Err(message) => {
                    log::warn!("claude.ai: {message}");
                    self.report(
                        SourceHealth::Error,
                        Some(format!("{message} (retrying in {}s)", backoff.as_secs())),
                        false,
                    );
                    let wait = backoff;
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                    wait
                }
            };
            if let Err(error) = self.mirror.save() {
                log::warn!("could not save the claude.ai mirror state: {error}");
            }
            self.shared
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .settled = true;
            let until = Instant::now() + wait;
            while Instant::now() < until && !self.stopped() {
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }

    /// One pass: list, bring each changed session up to date, write sidecars.
    fn pass(&mut self) -> Result<Pass, String> {
        let credentials = Credentials::load(&self.config_dir)?;
        let (full, just_listed) = self.list(&credentials).map_err(|error| error.to_string())?;
        let known = self
            .known
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let cutoff = self.cutoff_ms();
        let mut wanted: Vec<RemoteSession> = self
            .listed
            .values()
            .filter(|session| session.updated_ms().is_some_and(|at| at >= cutoff))
            .cloned()
            .collect();
        wanted.sort_by_key(|session| std::cmp::Reverse(session.updated_ms()));

        let new = wanted
            .iter()
            .filter(|session| {
                let entry = self.mirror.entry(&session.id);
                entry.cursor.is_none()
                    && entry.verdict != Verdict::Here
                    && !is_elsewhere(session, &known)
            })
            .count();
        let started = Instant::now();
        let mut indexed = 0usize;
        let mut outcome = Pass::Done;
        let mut live: Vec<RemoteSession> = Vec::new();
        for session in &wanted {
            if self.stopped() {
                break;
            }
            let entry = self.mirror.entry(&session.id);
            if is_elsewhere(session, &known) || entry.verdict == Verdict::Here {
                if self.mirror.has(&session.id) {
                    log::info!("{}: counted by another source", session.id);
                    self.mirror.remove(&session.id);
                }
                continue;
            }
            let first_read = entry.cursor.is_none();
            if first_read && started.elapsed() >= INDEX_BUDGET {
                outcome = Pass::More;
                continue;
            }
            if first_read {
                indexed += 1;
                self.report(
                    SourceHealth::Connecting,
                    Some(format!("indexing {indexed} of {new} sessions")),
                    false,
                );
            }
            let verdict = self
                .sync(&credentials, session, entry, &known)
                .map_err(|error| error.to_string())?;
            if verdict == Verdict::Mirror && mirror::live_status(session).is_some() {
                live.push(session.clone());
            }
        }
        let live: Vec<&RemoteSession> = live.iter().collect();
        self.mirror
            .write_sidecars(&live, |id| full || just_listed.contains(id));
        Ok(outcome)
    }

    /// The oldest update still inside the history being kept, Unix ms.
    fn cutoff_ms(&self) -> i64 {
        let days = i64::try_from(self.days).unwrap_or(366);
        jiff::Timestamp::now().as_millisecond() - days * 86_400_000
    }

    /// Reads the session list: its first page, or, when due, every page
    /// until one holds nothing updated inside the history being kept.
    /// Returns whether it read everything, and the sessions it saw.
    fn list(&mut self, credentials: &Credentials) -> Result<(bool, HashSet<String>), ApiError> {
        // When it was last done is saved, so a one-shot report with a warm
        // mirror reads only the first page, not every session on the account.
        let now = jiff::Timestamp::now().as_millisecond();
        let every = i64::try_from(FULL_LIST_EVERY.as_millis()).unwrap_or(i64::MAX);
        let full = self
            .mirror
            .listed_at()
            .is_none_or(|at| now.saturating_sub(at) >= every);
        let limit = if full { FULL_PAGE } else { RECENT_PAGE };
        let cutoff = self.cutoff_ms();
        let mut seen: BTreeMap<String, RemoteSession> = BTreeMap::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let page = api::sessions(credentials, limit, cursor.as_deref())?;
            let any_recent = page
                .data
                .iter()
                .any(|session| session.updated_ms().is_some_and(|at| at >= cutoff));
            for session in page.data {
                seen.insert(session.id.clone(), session);
            }
            if !full || !page.has_more || !any_recent || self.stopped() {
                break;
            }
            match page.last_id {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        let just_listed: HashSet<String> = seen.keys().cloned().collect();
        if full {
            // A session missing from a full listing was deleted, or is older
            // than the history kept.
            self.listed = seen;
            self.mirror.set_listed_at(now);
        } else {
            self.listed.extend(seen);
        }
        Ok((full, just_listed))
    }

    /// Brings one session's mirror up to date, returning whether it is
    /// mirrored. Each page is written, and its cursor saved, as it arrives,
    /// so a long first read survives claudemon exiting part way.
    fn sync(
        &mut self,
        credentials: &Credentials,
        session: &RemoteSession,
        mut entry: Entry,
        known: &Known,
    ) -> Result<Verdict, ApiError> {
        if entry.cursor.is_some() && entry.updated_at == session.updated_at {
            return Ok(entry.verdict);
        }
        // Events read before the session is decided, written once it is.
        let mut pending: Vec<Event> = Vec::new();
        let mut cursor = entry.cursor.clone();
        let mut limit = EVENT_PAGE;
        let mut pages = 0usize;
        while pages < MAX_EVENT_PAGES && !self.stopped() {
            let page = match api::events(credentials, &session.id, limit, cursor.as_deref()) {
                Ok(page) => {
                    pages += 1;
                    page
                }
                Err(ApiError::TooLarge) if limit > 1 => {
                    // Tool output (images, whole files) makes some events
                    // huge: ask for fewer at a time, for the rest of this
                    // read (a session with one such event tends to have more).
                    limit /= 2;
                    continue;
                }
                Err(ApiError::NotFound) if cursor.is_some() => {
                    // The cursor's event is gone: start over on the next pass.
                    log::info!("{}: event cursor expired, reading it again", session.id);
                    self.mirror.remove(&session.id);
                    self.save();
                    return Ok(entry.verdict);
                }
                Err(ApiError::NotFound) => return Ok(entry.verdict),
                Err(error) => return Err(error),
            };
            pending.extend(page.data);
            if page.last_id.is_some() {
                cursor.clone_from(&page.last_id);
            }
            if entry.verdict == Verdict::Undecided {
                entry.verdict = decide(session, &pending, known);
            }
            match entry.verdict {
                Verdict::Here => {
                    self.mirror.set_entry(&session.id, entry);
                    self.mirror.remove(&session.id);
                    self.save();
                    return Ok(Verdict::Here);
                }
                Verdict::Mirror => {
                    if let Err(error) = self.mirror.append(session, &pending) {
                        return Err(ApiError::Other(format!(
                            "could not write the claude.ai mirror: {error}"
                        )));
                    }
                    pending.clear();
                    entry.cursor.clone_from(&cursor);
                    // The update time is recorded only once the read is
                    // complete, so an unfinished one continues next pass.
                    if !page.has_more {
                        entry.updated_at.clone_from(&session.updated_at);
                    }
                    self.mirror.set_entry(&session.id, entry.clone());
                    // At once: a cursor that lagged the transcript would have
                    // the next run append, and count, the same events again.
                    self.save();
                }
                Verdict::Undecided => {}
            }
            if !page.has_more {
                break;
            }
        }
        if entry.verdict == Verdict::Undecided {
            // Nothing to look for yet; it is read from the start next time.
            self.mirror.set_entry(&session.id, entry);
        }
        Ok(self.mirror.entry(&session.id).verdict)
    }

    /// Saves the mirror's state, logging a failure.
    fn save(&mut self) {
        if let Err(error) = self.mirror.save() {
            log::warn!("could not save the claude.ai mirror state: {error}");
        }
    }
}

/// Whether another source reads `session`, by its machine tag.
fn is_elsewhere(session: &RemoteSession, known: &Known) -> bool {
    session.is_bridge()
        && session
            .machine_id()
            .is_some_and(|id| known.machine_ids.contains(id))
}

/// Whether to mirror a session not yet decided, from its first events.
fn decide(session: &RemoteSession, events: &[Event], known: &Known) -> Verdict {
    if !session.is_bridge() || session.machine_id().is_some() {
        // Cloud sessions run nowhere else; a tagged one on a machine no
        // source reads is only known here.
        return Verdict::Mirror;
    }
    let Some(response) = mirror::first_response_id(events) else {
        return Verdict::Undecided;
    };
    let since = session.created_ms().unwrap_or(0);
    if mirror::found_locally(&known.dirs, response, since) {
        Verdict::Here
    } else {
        Verdict::Mirror
    }
}

#[cfg(test)]
mod tests {
    use super::{Known, decide, is_elsewhere};
    use crate::sources::claude_ai::api::RemoteSession;
    use crate::sources::claude_ai::mirror::Verdict;

    fn session(text: &str) -> anyhow::Result<RemoteSession> {
        Ok(serde_json::from_str(text)?)
    }

    #[test]
    fn sessions_on_known_machines_are_left_to_their_source() -> anyhow::Result<()> {
        let known = Known {
            machine_ids: ["here".to_owned()].into_iter().collect(),
            dirs: Vec::new(),
        };
        let local =
            session(r#"{"id":"s1","environment_kind":"bridge","tags":["machine-id:here"]}"#)?;
        assert!(is_elsewhere(&local, &known), "this machine's");
        let other =
            session(r#"{"id":"s2","environment_kind":"bridge","tags":["machine-id:there"]}"#)?;
        assert!(!is_elsewhere(&other, &known), "another machine's");
        assert_eq!(decide(&other, &[], &known), Verdict::Mirror, "is mirrored");
        let cloud = session(r#"{"id":"s3","environment_kind":"anthropic_cloud"}"#)?;
        assert_eq!(decide(&cloud, &[], &known), Verdict::Mirror, "cloud");
        let untagged = session(r#"{"id":"s4","environment_kind":"bridge"}"#)?;
        assert_eq!(
            decide(&untagged, &[], &known),
            Verdict::Undecided,
            "untagged, nothing to look for yet"
        );
        Ok(())
    }
}
