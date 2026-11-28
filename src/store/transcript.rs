// ============================================================================
// Module:       store::transcript
// Description:  One session transcript's parse state, and the line parser
//               that folds each JSONL entry into it.
//
// Dependencies: serde_json, jiff; crate::pricing for per-request cost
// ============================================================================

//! The per-file half of the incremental reader.
//!
//! Claude Code appends one JSONL entry per streamed content block, so a
//! single API response shows up several times with the same `message.id`
//! and the same usage. Usage is counted once per id; tool calls are counted
//! once per tool-use id, which is unique per block.
//!
//! Lines are filtered by cheap byte searches before any JSON is parsed:
//! most of a transcript is tool output that carries none of what is kept
//! here, and the first run reads every transcript on disk.

use std::collections::{BTreeMap, HashSet, VecDeque};

use jiff::civil::Date;
use serde::{Deserialize, Serialize};

use crate::format;
use crate::pricing;
use crate::snapshot::Tokens;

/// How many recent dedup keys survive a restart through the cache. A
/// response's repeated entries are adjacent in the file, so a short tail is
/// enough to recognise a repeat that straddles a read boundary.
pub(super) const RECENT_ID_LIMIT: usize = 128;

/// In-memory samples are trimmed to this age once there are many of them.
const SAMPLE_RETENTION_MS: i64 = 24 * 3600 * 1000;

/// Longest prompt kept for the detail pane, in characters.
const PROMPT_LIMIT: usize = 400;

/// One request's usage at one instant.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Sample {
    /// When the response was logged, Unix milliseconds.
    pub(super) ts_ms: i64,
    /// What it used.
    pub(super) tokens: Tokens,
    /// What it cost, estimated.
    pub(super) cost: f64,
}

/// Usage for one model on one local day.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub(super) struct Bucket {
    /// Token counts.
    pub(super) tokens: Tokens,
    /// Requests.
    pub(super) requests: u64,
    /// Estimated dollars.
    pub(super) cost: f64,
}

/// Everything kept about one session, summed from its transcript.
#[derive(Clone, Debug, Default)]
pub(super) struct SessionData {
    /// The session UUID.
    pub(super) id: String,
    /// The directory name under `projects/`.
    pub(super) project_slug: String,
    /// Working directory of the latest request that recorded one.
    pub(super) cwd: Option<String>,
    /// Model of the latest request.
    pub(super) model: Option<String>,
    /// Requests counted.
    pub(super) requests: u64,
    /// Of those, made by subagents.
    pub(super) sidechain_requests: u64,
    /// Lifetime token counts.
    pub(super) totals: Tokens,
    /// Lifetime estimated cost.
    pub(super) cost_total: f64,
    /// Prompt size of the latest request.
    pub(super) context: u64,
    /// First request, Unix milliseconds (0 when none yet).
    pub(super) started_ms: i64,
    /// Latest request or file modification, Unix milliseconds.
    pub(super) last_ms: i64,
    /// Recent requests, for rates and the trend line.
    pub(super) samples: Vec<Sample>,
    /// Usage by local day and model.
    pub(super) usage: BTreeMap<(Date, String), Bucket>,
    /// Tool calls by tool name.
    pub(super) tools: BTreeMap<String, u64>,
    /// The latest prompt the user typed.
    pub(super) last_prompt: Option<String>,
}

/// A transcript being followed: how far it has been read, and what it said.
#[derive(Clone, Debug, Default)]
pub(super) struct Tracked {
    /// Bytes consumed so far; reading resumes here.
    pub(super) offset: u64,
    /// Dedup keys seen since this struct was built.
    pub(super) seen: HashSet<String>,
    /// The most recent of those, oldest first, for the cache.
    pub(super) recent: VecDeque<String>,
    /// The accumulated session.
    pub(super) data: SessionData,
}

#[derive(Deserialize)]
struct RawEntry {
    #[serde(rename = "type")]
    kind: Option<String>,
    uuid: Option<String>,
    timestamp: Option<String>,
    cwd: Option<String>,
    #[serde(rename = "isSidechain")]
    is_sidechain: Option<bool>,
    #[serde(rename = "isMeta")]
    is_meta: Option<bool>,
    message: Option<RawMessage>,
}

#[derive(Deserialize)]
struct RawMessage {
    id: Option<String>,
    model: Option<String>,
    usage: Option<RawUsage>,
}

#[derive(Deserialize)]
struct RawUsage {
    input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_creation: Option<RawCacheCreation>,
    speed: Option<String>,
}

#[derive(Deserialize)]
struct RawCacheCreation {
    ephemeral_1h_input_tokens: Option<u64>,
}

/// The content-bearing view of an entry, parsed only for lines that may
/// hold a prompt or a tool call.
#[derive(Deserialize)]
struct RawContentEntry {
    message: Option<RawContentMessage>,
}

#[derive(Deserialize)]
struct RawContentMessage {
    content: Option<RawContent>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawContent {
    Text(String),
    Blocks(Vec<RawBlock>),
}

#[derive(Deserialize)]
struct RawBlock {
    #[serde(rename = "type")]
    kind: Option<String>,
    id: Option<String>,
    name: Option<String>,
    text: Option<String>,
}

impl SessionData {
    /// Folds a subagent's transcript into its parent session. The parent
    /// keeps its own context, model, working directory and prompt.
    pub(super) fn absorb(&mut self, agent: &Self) {
        self.requests += agent.requests;
        self.sidechain_requests += agent.sidechain_requests;
        self.totals.add(agent.totals);
        self.cost_total += agent.cost_total;
        self.last_ms = self.last_ms.max(agent.last_ms);
        if agent.started_ms > 0 && (self.started_ms == 0 || agent.started_ms < self.started_ms) {
            self.started_ms = agent.started_ms;
        }
        self.samples.extend_from_slice(&agent.samples);
        for (key, bucket) in &agent.usage {
            let into = self.usage.entry(key.clone()).or_default();
            into.tokens.add(bucket.tokens);
            into.requests += bucket.requests;
            into.cost += bucket.cost;
        }
        for (tool, count) in &agent.tools {
            *self.tools.entry(tool.clone()).or_default() += count;
        }
    }
}

impl Tracked {
    /// A transcript not yet read.
    pub(super) fn new(id: &str, project_slug: &str) -> Self {
        Self {
            data: SessionData {
                id: id.to_owned(),
                project_slug: project_slug.to_owned(),
                ..SessionData::default()
            },
            ..Self::default()
        }
    }

    /// Records `key`, returning false if it was already seen.
    fn first_sighting(&mut self, key: String) -> bool {
        if !self.seen.insert(key.clone()) {
            return false;
        }
        self.recent.push_back(key);
        if self.recent.len() > RECENT_ID_LIMIT {
            self.recent.pop_front();
        }
        true
    }

    /// Folds one transcript line (with or without its newline) into the state.
    pub(super) fn parse_line(&mut self, line: &[u8]) {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let has_usage = contains(line, b"\"usage\":");
        // A typed prompt is a string, or (with an attachment) a block array
        // whose first block is text; tool results also have role "user" but
        // start with a tool_result block, and are by far the bulkiest lines.
        let has_prompt = contains(line, b"\"role\":\"user\",\"content\":\"")
            || contains(line, b"\"role\":\"user\",\"content\":[{\"type\":\"text\"");
        let has_tool = contains(line, b"\"type\":\"tool_use\"");
        if !(has_usage || has_prompt || has_tool) {
            return;
        }
        let Ok(entry) = serde_json::from_slice::<RawEntry>(line) else {
            return;
        };
        if has_prompt || has_tool {
            self.read_content(line, &entry);
        }
        if has_usage {
            self.read_usage(&entry);
        }
    }

    /// Picks up the user's prompt or the tool calls in an entry.
    fn read_content(&mut self, line: &[u8], entry: &RawEntry) {
        let Ok(content) = serde_json::from_slice::<RawContentEntry>(line) else {
            return;
        };
        let Some(content) = content.message.and_then(|message| message.content) else {
            return;
        };
        let typed = entry.kind.as_deref() == Some("user") && entry.is_meta != Some(true);
        match content {
            RawContent::Text(text) => {
                if typed && let Some(prompt) = typed_prompt(&text) {
                    self.data.last_prompt = Some(prompt);
                }
            }
            RawContent::Blocks(blocks) => {
                let first_text = blocks
                    .first()
                    .filter(|block| block.kind.as_deref() == Some("text"))
                    .and_then(|block| block.text.as_deref());
                if typed
                    && let Some(text) = first_text
                    && let Some(prompt) = typed_prompt(text)
                {
                    self.data.last_prompt = Some(prompt);
                }
                for block in blocks {
                    if block.kind.as_deref() != Some("tool_use") {
                        continue;
                    }
                    let (Some(id), Some(name)) = (block.id, block.name) else {
                        continue;
                    };
                    if self.first_sighting(id) {
                        *self.data.tools.entry(name).or_default() += 1;
                    }
                }
            }
        }
    }

    /// Counts the usage in an assistant entry, once per response.
    fn read_usage(&mut self, entry: &RawEntry) {
        let Some(message) = entry.message.as_ref() else {
            return;
        };
        let Some(usage) = message.usage.as_ref() else {
            return;
        };
        let tokens = Tokens {
            input: usage.input_tokens.unwrap_or(0),
            cache_write: usage.cache_creation_input_tokens.unwrap_or(0),
            cache_read: usage.cache_read_input_tokens.unwrap_or(0),
            output: usage.output_tokens.unwrap_or(0),
        };
        // Claude Code logs zero-usage placeholders for synthetic turns. They
        // are not requests and must not overwrite the context size.
        if tokens.total() == 0 {
            return;
        }
        if let Some(key) = message.id.clone().or_else(|| entry.uuid.clone())
            && !self.first_sighting(key)
        {
            return;
        }

        let ts_ms = entry
            .timestamp
            .as_deref()
            .and_then(|text| text.parse::<jiff::Timestamp>().ok())
            .map_or(self.data.last_ms, jiff::Timestamp::as_millisecond);
        let model = message
            .model
            .clone()
            .or_else(|| self.data.model.clone())
            .unwrap_or_default();
        let cost = request_cost(&model, usage, tokens);

        let data = &mut self.data;
        data.requests += 1;
        if entry.is_sidechain == Some(true) {
            data.sidechain_requests += 1;
        }
        data.totals.add(tokens);
        data.cost_total += cost;
        data.context = tokens.input + tokens.cache_write + tokens.cache_read;
        if !model.is_empty() && model != "<synthetic>" {
            data.model = Some(model.clone());
        }
        if let Some(cwd) = entry.cwd.clone() {
            data.cwd = Some(cwd);
        }
        if data.started_ms == 0 || (ts_ms > 0 && ts_ms < data.started_ms) {
            data.started_ms = ts_ms;
        }
        data.last_ms = data.last_ms.max(ts_ms);
        let bucket = data.usage.entry((local_day(ts_ms), model)).or_default();
        bucket.tokens.add(tokens);
        bucket.requests += 1;
        bucket.cost += cost;
        data.samples.push(Sample {
            ts_ms,
            tokens,
            cost,
        });
        if data.samples.len() > 4096 {
            let cutoff = ts_ms - SAMPLE_RETENTION_MS;
            data.samples.retain(|sample| sample.ts_ms >= cutoff);
        }
    }
}

/// Estimated dollars for one request.
fn request_cost(model: &str, usage: &RawUsage, tokens: Tokens) -> f64 {
    let Some(price) = pricing::price_for(model) else {
        return 0.0;
    };
    let write_1h = usage
        .cache_creation
        .as_ref()
        .and_then(|split| split.ephemeral_1h_input_tokens)
        .unwrap_or(0)
        .min(tokens.cache_write);
    let write_5m = tokens.cache_write - write_1h;
    let dollars = tokens.input as f64 * price.input
        + write_5m as f64 * price.cache_write_5m()
        + write_1h as f64 * price.cache_write_1h()
        + tokens.cache_read as f64 * price.cache_read
        + tokens.output as f64 * price.output;
    let speed = if usage.speed.as_deref() == Some("fast") {
        2.0
    } else {
        1.0
    };
    dollars * speed / 1_000_000.0
}

/// The prompt worth showing, or `None` for text Claude Code injected
/// (system reminders, command output, continuation summaries).
fn typed_prompt(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty()
        || text.starts_with('<')
        || text.starts_with("This session is being continued")
        || text.starts_with("Caveat:")
        || text.starts_with("[Request interrupted")
    {
        return None;
    }
    Some(format::truncate(&format::one_line(text), PROMPT_LIMIT))
}

/// Whether `needle` occurs in `haystack`.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// The local calendar day of a Unix-milliseconds timestamp.
pub(super) fn local_day(ts_ms: i64) -> Date {
    jiff::Timestamp::from_millisecond(ts_ms).map_or_else(
        |_| jiff::ZonedDateTime::now().date(),
        |time| time.to_zoned_datetime(jiff::tz::TimeZone::system()).date(),
    )
}

#[cfg(test)]
mod tests {
    use super::Tracked;

    const ID: &str = "43f6f42e-20c0-4582-9429-ffe434c0067e";

    fn usage_line(id: &str, extra: &str) -> String {
        format!(
            r#"{{"type":"assistant","timestamp":"2026-11-26T09:00:00Z","cwd":"C:\\dev\\proj","message":{{"id":"{id}","model":"claude-opus-5-5","usage":{{"input_tokens":10,"cache_creation_input_tokens":100,"cache_read_input_tokens":1000,"output_tokens":20{extra}}}}}}}"#
        )
    }

    #[test]
    fn a_response_is_counted_once() -> anyhow::Result<()> {
        let mut tracked = Tracked::new(ID, "proj");
        let line = usage_line("msg_1", "");
        tracked.parse_line(line.as_bytes());
        tracked.parse_line(line.as_bytes());
        assert_eq!(
            tracked.data.requests, 1,
            "a repeated message id is not recounted"
        );
        assert_eq!(tracked.data.usage.len(), 1, "one day-and-model bucket");
        assert_eq!(tracked.data.context, 1_110, "context is the prompt size");
        assert_eq!(
            tracked.data.cwd.as_deref(),
            Some(r"C:\dev\proj"),
            "cwd is kept"
        );
        Ok(())
    }

    #[test]
    fn cost_uses_the_cache_ttl_split_and_speed() -> anyhow::Result<()> {
        let mut standard = Tracked::new(ID, "proj");
        standard.parse_line(usage_line("msg_1", "").as_bytes());
        // opus 5.5: 10*4 + 100*5 (5m write) + 1000*0.2 + 20*20 = 1140 per million.
        let expected = 1_140.0 / 1e6;
        assert!(
            (standard.data.cost_total - expected).abs() < 1e-12,
            "standard cost {} != {expected}",
            standard.data.cost_total
        );

        let mut hour = Tracked::new(ID, "proj");
        let split = r#","cache_creation":{"ephemeral_1h_input_tokens":100},"speed":"fast""#;
        hour.parse_line(usage_line("msg_1", split).as_bytes());
        // 1h writes at 8 instead of 5 (+300), then doubled for fast mode.
        let expected = (1_140.0 + 300.0) * 2.0 / 1e6;
        assert!(
            (hour.data.cost_total - expected).abs() < 1e-12,
            "1h + fast cost {} != {expected}",
            hour.data.cost_total
        );
        Ok(())
    }

    #[test]
    fn prompts_and_tools_are_picked_up() -> anyhow::Result<()> {
        let mut tracked = Tracked::new(ID, "proj");
        let prompt = r#"{"type":"user","message":{"role":"user","content":"Fix the\nflaky test"}}"#;
        let reminder =
            r#"{"type":"user","message":{"role":"user","content":"<system-reminder>x"}}"#;
        let tool = r#"{"type":"assistant","message":{"id":"m","content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{}}]}}"#;
        tracked.parse_line(prompt.as_bytes());
        tracked.parse_line(reminder.as_bytes());
        tracked.parse_line(tool.as_bytes());
        tracked.parse_line(tool.as_bytes());
        assert_eq!(
            tracked.data.last_prompt.as_deref(),
            Some("Fix the flaky test"),
            "injected text does not replace the typed prompt"
        );
        let with_image = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"Fix this layout"},{"type":"image","source":{}}]}}"#;
        tracked.parse_line(with_image.as_bytes());
        assert_eq!(
            tracked.data.last_prompt.as_deref(),
            Some("Fix this layout"),
            "a prompt with an attachment is picked up"
        );
        assert_eq!(
            tracked.data.tools.get("Bash"),
            Some(&1),
            "a tool call counts once"
        );
        Ok(())
    }

    #[test]
    fn zero_usage_placeholders_are_ignored() -> anyhow::Result<()> {
        let mut tracked = Tracked::new(ID, "proj");
        let line = r#"{"message":{"id":"x","model":"<synthetic>","usage":{"input_tokens":0,"output_tokens":0}}}"#;
        tracked.parse_line(line.as_bytes());
        assert_eq!(tracked.data.requests, 0, "a placeholder is not a request");
        Ok(())
    }
}
