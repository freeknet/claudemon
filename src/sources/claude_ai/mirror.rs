// ============================================================================
// Module:       sources::claude_ai::mirror
// Description:  The on-disk mirror of claude.ai sessions, laid out like a
//               Claude Code directory so the ordinary store reads it.
//
// Dependencies: serde, serde_json; sources::claude_ai::api for the shapes
// ============================================================================

//! The claude.ai mirror.
//!
//! Each mirrored session gets `projects/claude-ai/<session-id>.jsonl`,
//! appended to as new events arrive, and a `sessions/<session-id>.json`
//! sidecar while it is live, so [`crate::store::Store`] reads it exactly as
//! it reads Claude Code's own directory: rates, totals, history and caching
//! all come for free.
//!
//! Only what claudemon shows is kept. An assistant event becomes its
//! response id, model, usage and tool names; a user event becomes the typed
//! prompt, if it is one; everything else (tool output, file contents,
//! thinking) is dropped. Lines are written in the key order the store's
//! byte-level prefilters look for.
//!
//! `state.json` records, per session, the last event read (the paging
//! cursor), the listing's update time when it was read, and whether the
//! session is mirrored at all or already counted from a local directory.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use super::api::{Block, Content, Event, RemoteSession};

/// The project directory every mirrored transcript sits in.
const PROJECT: &str = "claude-ai";
/// Longest prompt kept, in characters; the detail pane shows less.
const PROMPT_LIMIT: usize = 2_000;
/// The state file's format.
const STATE_VERSION: u32 = 1;

/// Whether a session is mirrored, and why not.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Verdict {
    /// Not known yet: a Remote Control session with no machine tag and no
    /// response yet to look for locally.
    #[default]
    Undecided,
    /// Mirrored: it runs somewhere no other source reads.
    Mirror,
    /// Not mirrored: a local directory already has it.
    Here,
}

/// What is known about one session.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Entry {
    /// The listing's `updated_at` when its events were last read.
    pub(super) updated_at: Option<String>,
    /// The last event read; the next read starts after it.
    pub(super) cursor: Option<String>,
    /// Whether it is mirrored.
    #[serde(default)]
    pub(super) verdict: Verdict,
}

/// `state.json`.
#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    version: u32,
    /// When every session was last listed, Unix milliseconds.
    #[serde(default)]
    listed_at: Option<i64>,
    #[serde(default)]
    sessions: BTreeMap<String, Entry>,
}

/// The mirror directory and its state.
#[derive(Debug)]
pub(super) struct Mirror {
    dir: PathBuf,
    state: State,
}

impl Mirror {
    /// The mirror at `dir`, with its state as last saved (or empty).
    pub(super) fn open(dir: PathBuf) -> Self {
        let state = fs::read(dir.join("state.json"))
            .ok()
            .and_then(|text| serde_json::from_slice::<State>(&text).ok())
            .filter(|state| state.version == STATE_VERSION)
            .unwrap_or_default();
        Self { dir, state }
    }

    /// What is known about `id`.
    pub(super) fn entry(&self, id: &str) -> Entry {
        self.state.sessions.get(id).cloned().unwrap_or_default()
    }

    /// When every session was last listed, Unix milliseconds.
    pub(super) fn listed_at(&self) -> Option<i64> {
        self.state.listed_at
    }

    /// Records that every session was just listed.
    pub(super) fn set_listed_at(&mut self, ms: i64) {
        self.state.listed_at = Some(ms);
    }

    /// Records what is known about `id`.
    pub(super) fn set_entry(&mut self, id: &str, entry: Entry) {
        self.state.sessions.insert(id.to_owned(), entry);
    }

    /// The transcript path for `id`.
    fn transcript(&self, id: &str) -> PathBuf {
        self.dir
            .join("projects")
            .join(PROJECT)
            .join(format!("{id}.jsonl"))
    }

    /// The sidecar path for `id`.
    fn sidecar(&self, id: &str) -> PathBuf {
        self.dir.join("sessions").join(format!("{id}.json"))
    }

    /// Whether `id` has a transcript in the mirror.
    pub(super) fn has(&self, id: &str) -> bool {
        self.transcript(id).exists()
    }

    /// Appends `events` to `session`'s transcript, then dates the file to
    /// the session's last update so "last seen" reflects claude.ai, not when
    /// claudemon happened to fetch it.
    ///
    /// # Errors
    ///
    /// Returns an error when the transcript cannot be written.
    pub(super) fn append(&self, session: &RemoteSession, events: &[Event]) -> std::io::Result<()> {
        let path = self.transcript(&session.id);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let cwd = working_dir(session);
        let mut text = String::new();
        for event in events {
            if let Some(line) = line(event, cwd.as_deref()) {
                text.push_str(&line);
                text.push('\n');
            }
        }
        let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
        file.write_all(text.as_bytes())?;
        if let Some(updated) = session.updated_ms().and_then(system_time) {
            // Best effort: an undated file only makes a session look recent.
            let _ = file.set_modified(updated);
        }
        Ok(())
    }

    /// Drops `id` from the mirror: transcript, sidecar, and cursor (its
    /// verdict is kept, so it is not looked for again).
    pub(super) fn remove(&mut self, id: &str) {
        for path in [self.transcript(id), self.sidecar(id)] {
            if let Err(error) = fs::remove_file(&path)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                log::warn!("could not remove {}: {error}", path.display());
            }
        }
        if let Some(entry) = self.state.sessions.get_mut(id) {
            entry.cursor = None;
            entry.updated_at = None;
        }
    }

    /// Writes a sidecar for each live session in `live`, and removes every
    /// other sidecar whose session `current` says was just listed (one not
    /// listed this time keeps what it last said).
    pub(super) fn write_sidecars(&self, live: &[&RemoteSession], current: impl Fn(&str) -> bool) {
        let dir = self.dir.join("sessions");
        if let Err(error) = fs::create_dir_all(&dir) {
            log::warn!("could not create {}: {error}", dir.display());
            return;
        }
        let mut keep: Vec<PathBuf> = Vec::new();
        for session in live {
            let Some(sidecar) = sidecar(session) else {
                continue;
            };
            let path = self.sidecar(&session.id);
            match serde_json::to_vec(&sidecar) {
                Ok(text) => {
                    if let Err(error) = write_atomically(&path, &text) {
                        log::warn!("could not write {}: {error}", path.display());
                    }
                }
                Err(error) => log::warn!("could not encode a sidecar: {error}"),
            }
            keep.push(path);
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let listed = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_none_or(&current);
            if listed && !keep.contains(&path) {
                // Already gone is fine; it is rewritten or removed next pass.
                let _ = fs::remove_file(&path);
            }
        }
    }

    /// Saves the state.
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be written.
    pub(super) fn save(&mut self) -> std::io::Result<()> {
        self.state.version = STATE_VERSION;
        fs::create_dir_all(&self.dir)?;
        let text = serde_json::to_vec(&self.state).map_err(std::io::Error::other)?;
        write_atomically(&self.dir.join("state.json"), &text)
    }
}

/// Writes `path` through a temporary file, so a reader never sees half of it.
fn write_atomically(path: &Path, text: &[u8]) -> std::io::Result<()> {
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, text)?;
    fs::rename(&temporary, path)
}

/// A Unix-milliseconds instant as a [`SystemTime`].
fn system_time(ms: i64) -> Option<SystemTime> {
    let ms = u64::try_from(ms).ok()?;
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(ms))
}

/// What a session is working on: its directory if claude.ai knows it, else
/// its repository as `owner/name` (the project column shows `name`).
pub(super) fn working_dir(session: &RemoteSession) -> Option<String> {
    if let Some(cwd) = session
        .session_context
        .cwd
        .as_deref()
        .filter(|cwd| !cwd.is_empty())
    {
        return Some(cwd.to_owned());
    }
    if let Some(repo) = session.external_metadata.current_branches.keys().next() {
        return Some(repo.clone());
    }
    session
        .session_context
        .sources
        .iter()
        .find_map(|source| source.url.as_deref())
        .map(|url| {
            let url = url.trim_end_matches('/').trim_end_matches(".git");
            url.split_once("://")
                .map_or(url, |(_, rest)| rest)
                .split_once('/')
                .map_or(url, |(_, path)| path)
                .to_owned()
        })
}

/// A live session's sidecar, in the shape Claude Code writes its own.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Sidecar {
    session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<String>,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    status_updated_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    entrypoint: String,
}

/// The status a live session shows, or `None` when it is not live: a cloud
/// session nobody is attached to, or a Remote Control session whose machine
/// has let go of it.
pub(super) fn live_status(session: &RemoteSession) -> Option<&'static str> {
    let connected = session.connection_status.as_deref() == Some("connected");
    match session.session_status.as_deref() {
        Some("running") => Some("busy"),
        Some("requires_action") => Some("waiting"),
        Some("idle") if connected => Some("idle"),
        Some(_) | None => None,
    }
}

/// The sidecar for `session`, when it is live.
fn sidecar(session: &RemoteSession) -> Option<Sidecar> {
    let status = live_status(session)?;
    let entrypoint = match (session.is_bridge(), session.machine_id()) {
        (true, Some(machine)) => {
            let short: String = machine.chars().take(8).collect();
            format!("remote-control ({short})")
        }
        (true, None) => "remote-control".to_owned(),
        (false, _) => "cloud".to_owned(),
    };
    Some(Sidecar {
        session_id: session.id.clone(),
        name: session.title.clone().filter(|title| !title.is_empty()),
        cwd: working_dir(session),
        status,
        status_updated_at: session.updated_ms(),
        version: session.external_metadata.container_cc_version.clone(),
        entrypoint,
    })
}

/// One transcript line, in the store's format.
#[derive(Serialize)]
struct Line<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    uuid: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timestamp: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<&'a str>,
    #[serde(rename = "isSidechain", skip_serializing_if = "is_false")]
    is_sidechain: bool,
    message: LineMessage<'a>,
}

/// A line's message. `role` comes first and `content` straight after, which
/// is what the store's prompt prefilter matches.
#[derive(Serialize)]
struct LineMessage<'a> {
    role: &'a str,
    content: LineContent<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    usage: Option<&'a serde_json::Value>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum LineContent<'a> {
    Text(String),
    Tools(Vec<ToolUse<'a>>),
}

#[derive(Serialize)]
struct ToolUse<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    id: &'a str,
    name: &'a str,
}

/// For `skip_serializing_if`.
#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde passes the field by reference"
)]
fn is_false(value: &bool) -> bool {
    !*value
}

/// The transcript line for one event, or `None` for an event that carries
/// nothing claudemon shows.
pub(super) fn line(event: &Event, cwd: Option<&str>) -> Option<String> {
    let message = event.message.as_ref()?;
    let timestamp = event.timestamp.as_deref().or(event.created_at.as_deref());
    let content = match (event.kind.as_deref()?, message.content.as_ref()) {
        ("user", Some(content)) => {
            let human = event
                .origin
                .as_ref()
                .is_none_or(|origin| origin.kind.as_deref() == Some("human"));
            let text = match content {
                Content::Text(text) => Some(text.as_str()),
                Content::Blocks(blocks) => blocks
                    .first()
                    .filter(|block| block.kind.as_deref() == Some("text"))
                    .and_then(|block| block.text.as_deref()),
            };
            let text = text.filter(|text| human && !text.trim().is_empty())?;
            (
                "user",
                LineContent::Text(text.chars().take(PROMPT_LIMIT).collect()),
            )
        }
        ("assistant", content) => {
            let tools: Vec<ToolUse<'_>> = match content {
                Some(Content::Blocks(blocks)) => blocks.iter().filter_map(tool_use).collect(),
                Some(Content::Text(_)) | None => Vec::new(),
            };
            if message.usage.is_none() && tools.is_empty() {
                return None;
            }
            ("assistant", LineContent::Tools(tools))
        }
        _ => return None,
    };
    let (role, content) = content;
    let assistant = role == "assistant";
    let line = Line {
        kind: role,
        uuid: event.uuid.as_deref(),
        timestamp,
        cwd,
        is_sidechain: event.parent_tool_use_id.is_some(),
        message: LineMessage {
            role,
            content,
            id: message.id.as_deref().filter(|_| assistant),
            model: message.model.as_deref().filter(|_| assistant),
            usage: message.usage.as_ref().filter(|_| assistant),
        },
    };
    serde_json::to_string(&line).ok()
}

/// A tool call block as the store counts it.
fn tool_use(block: &Block) -> Option<ToolUse<'_>> {
    if block.kind.as_deref() != Some("tool_use") {
        return None;
    }
    Some(ToolUse {
        kind: "tool_use",
        id: block.id.as_deref()?,
        name: block.name.as_deref()?,
    })
}

/// The first API response id among `events`: the same id the local
/// transcript of the same session records.
pub(super) fn first_response_id(events: &[Event]) -> Option<&str> {
    events
        .iter()
        .filter(|event| event.kind.as_deref() == Some("assistant"))
        .find_map(|event| event.message.as_ref()?.id.as_deref())
        .filter(|id| !id.is_empty())
}

/// Whether a transcript in one of `dirs` (Claude Code directories) written
/// since `since_ms` records the response `id`.
pub(super) fn found_locally(dirs: &[PathBuf], id: &str, since_ms: i64) -> bool {
    // A minute's slack for clock skew; a start beyond what SystemTime can
    // hold has no transcript written since.
    let Some(since) = system_time(since_ms.saturating_sub(60_000).max(0)) else {
        return false;
    };
    let needle = format!("\"{id}\"");
    for dir in dirs {
        let Ok(projects) = fs::read_dir(dir.join("projects")) else {
            continue;
        };
        for project in projects.flatten() {
            let Ok(files) = fs::read_dir(project.path()) else {
                continue;
            };
            for file in files.flatten() {
                let path = file.path();
                if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
                    continue;
                }
                let recent = file
                    .metadata()
                    .and_then(|meta| meta.modified())
                    .is_ok_and(|modified| modified >= since);
                if recent && file_contains(&path, needle.as_bytes()) {
                    return true;
                }
            }
        }
    }
    false
}

/// Whether the file at `path` contains `needle`, read in chunks so a large
/// transcript is never held whole.
fn file_contains(path: &Path, needle: &[u8]) -> bool {
    use std::io::Read as _;
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut buffer = vec![0u8; 1 << 20];
    let mut carried = 0usize;
    loop {
        let Some(space) = buffer.get_mut(carried..) else {
            return false;
        };
        let read = match file.read(space) {
            Ok(0) | Err(_) => return false,
            Ok(read) => read,
        };
        let filled = carried + read;
        let Some(window) = buffer.get(..filled) else {
            return false;
        };
        if window.windows(needle.len()).any(|part| part == needle) {
            return true;
        }
        // Keep the tail, in case the needle straddles two reads.
        carried = needle.len().saturating_sub(1).min(filled);
        buffer.copy_within(filled - carried..filled, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::{Entry, Mirror, Verdict, found_locally, line, live_status, working_dir};
    use crate::sources::claude_ai::api::{Event, RemoteSession};

    fn event(text: &str) -> anyhow::Result<Event> {
        Ok(serde_json::from_str(text)?)
    }

    fn session(text: &str) -> anyhow::Result<RemoteSession> {
        Ok(serde_json::from_str(text)?)
    }

    #[test]
    fn assistant_events_keep_usage_and_tools_only() -> anyhow::Result<()> {
        let event = event(
            r#"{"type":"assistant","uuid":"u1","timestamp":"2026-11-28T04:32:15.641Z",
            "parent_tool_use_id":"toolu_parent",
            "message":{"id":"msg_1","model":"claude-opus-5-5","role":"assistant",
            "content":[{"type":"thinking","thinking":"secret plans"},
                       {"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"rm"}}],
            "usage":{"input_tokens":2,"output_tokens":8,"speed":"standard"}}}"#,
        )?;
        let line = line(&event, Some("me/strobe")).ok_or_else(|| anyhow::anyhow!("no line"))?;
        assert!(line.contains(r#""usage":{"#), "usage kept: {line}");
        assert!(
            line.contains(r#""type":"tool_use","id":"toolu_1","name":"Bash""#),
            "tool call kept: {line}"
        );
        assert!(!line.contains("secret plans"), "thinking dropped: {line}");
        assert!(!line.contains("rm"), "tool input dropped: {line}");
        assert!(line.contains(r#""isSidechain":true"#), "subagent: {line}");
        assert!(line.contains(r#""cwd":"me/strobe""#), "cwd: {line}");
        Ok(())
    }

    #[test]
    fn only_typed_prompts_are_kept_from_user_events() -> anyhow::Result<()> {
        let typed = event(
            r#"{"type":"user","uuid":"u2","origin":{"kind":"human"},
            "message":{"role":"user","content":"add a profile page"}}"#,
        )?;
        let line = line(&typed, None).ok_or_else(|| anyhow::anyhow!("no line"))?;
        assert!(
            line.contains(r#""role":"user","content":"add a profile page""#),
            "in the order the store's prefilter expects: {line}"
        );
        let result = event(
            r#"{"type":"user","uuid":"u3","message":{"role":"user",
            "content":[{"type":"tool_result","tool_use_id":"t","content":"file contents"}]}}"#,
        )?;
        assert!(super::line(&result, None).is_none(), "tool output dropped");
        let system = event(
            r#"{"type":"user","origin":{"kind":"system"},
            "message":{"role":"user","content":"injected"}}"#,
        )?;
        assert!(super::line(&system, None).is_none(), "non-human dropped");
        Ok(())
    }

    #[test]
    fn mirrored_lines_are_read_by_the_store() -> anyhow::Result<()> {
        let dir = std::env::temp_dir().join(format!("claudemon-mirror-{}", std::process::id()));
        let mirror = Mirror::open(dir.clone());
        let remote = session(
            r#"{"id":"session_01Abc","title":"Cloud work","session_status":"running",
            "environment_kind":"anthropic_cloud","updated_at":"2026-11-29T10:00:00Z",
            "external_metadata":{"current_branches":{"me/strobe":"main"}}}"#,
        )?;
        let events = vec![
            event(
                r#"{"type":"user","uuid":"a","timestamp":"2026-11-29T09:59:00Z",
                "origin":{"kind":"human"},"message":{"role":"user","content":"go"}}"#,
            )?,
            event(
                r#"{"type":"assistant","uuid":"b","timestamp":"2026-11-29T09:59:30Z",
                "message":{"id":"msg_9","model":"claude-opus-5-5","content":[],
                "usage":{"input_tokens":10,"output_tokens":20}}}"#,
            )?,
        ];
        mirror.append(&remote, &events)?;
        mirror.write_sidecars(&[&remote], |_| true);
        let mut store = crate::store::Store::new(dir.clone(), true, None);
        store.refresh();
        let snapshots = store.snapshots(std::time::Duration::from_secs(300));
        let first = snapshots
            .first()
            .ok_or_else(|| anyhow::anyhow!("the store saw no session"))?;
        assert_eq!(first.id, "session_01Abc", "the session id");
        assert_eq!(first.name.as_deref(), Some("Cloud work"), "named");
        assert_eq!(first.project, "strobe", "the repository is the project");
        assert_eq!(first.requests, 1, "one response");
        assert_eq!(first.totals.output, 20, "its usage");
        assert_eq!(first.last_prompt.as_deref(), Some("go"), "the prompt");
        assert!(first.state.is_live(), "running is live");
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[test]
    fn state_round_trips() -> anyhow::Result<()> {
        let dir = std::env::temp_dir().join(format!("claudemon-state-{}", std::process::id()));
        let mut mirror = Mirror::open(dir.clone());
        mirror.set_entry(
            "session_1",
            Entry {
                updated_at: Some("t".to_owned()),
                cursor: Some("c".to_owned()),
                verdict: Verdict::Here,
            },
        );
        mirror.save()?;
        let again = Mirror::open(dir.clone());
        let entry = again.entry("session_1");
        assert_eq!(entry.cursor.as_deref(), Some("c"), "the cursor");
        assert_eq!(entry.verdict, Verdict::Here, "the verdict");
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }

    #[test]
    fn liveness_follows_status_and_connection() -> anyhow::Result<()> {
        let running = session(r#"{"id":"s","session_status":"running"}"#)?;
        assert_eq!(live_status(&running), Some("busy"), "running");
        let attached =
            session(r#"{"id":"s","session_status":"idle","connection_status":"connected"}"#)?;
        assert_eq!(live_status(&attached), Some("idle"), "idle but held");
        let gone =
            session(r#"{"id":"s","session_status":"idle","connection_status":"disconnected"}"#)?;
        assert_eq!(live_status(&gone), None, "idle and let go");
        let archived = session(r#"{"id":"s","session_status":"archived"}"#)?;
        assert_eq!(live_status(&archived), None, "archived");
        Ok(())
    }

    #[test]
    fn the_working_directory_falls_back_to_the_repository() -> anyhow::Result<()> {
        let from_url = session(
            r#"{"id":"s","session_context":{"cwd":"",
            "sources":[{"url":"https://github.com/me/egui-material3.git"}]}}"#,
        )?;
        assert_eq!(
            working_dir(&from_url).as_deref(),
            Some("me/egui-material3"),
            "from the clone URL"
        );
        let none = session(r#"{"id":"s"}"#)?;
        assert_eq!(working_dir(&none), None, "nothing known");
        Ok(())
    }

    #[test]
    fn a_local_transcript_is_found_by_response_id() -> anyhow::Result<()> {
        let dir = std::env::temp_dir().join(format!("claudemon-found-{}", std::process::id()));
        let project = dir.join("projects").join("C--work");
        std::fs::create_dir_all(&project)?;
        std::fs::write(
            project.join("43f6f42e-20c0-4582-9429-ffe434c0067e.jsonl"),
            "{\"message\":{\"id\":\"msg_local\"}}\n",
        )?;
        let dirs = vec![dir.clone()];
        assert!(found_locally(&dirs, "msg_local", 0), "found");
        assert!(!found_locally(&dirs, "msg_other", 0), "not found");
        assert!(
            !found_locally(&dirs, "msg_local", i64::MAX / 2),
            "files older than the session are not searched"
        );
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
