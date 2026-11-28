// ============================================================================
// Module:       store::cache
// Description:  The on-disk parse cache: each transcript's offset and sums,
//               so a restart reads only what was appended since.
//
// Dependencies: serde, serde_json, jiff
// ============================================================================

//! The parse cache.
//!
//! Transcripts total gigabytes, and the first run reads every one. The
//! cache stores, per transcript, the byte offset reached and everything
//! summed so far, plus the last few hours of samples so rates are right
//! immediately after a restart.
//!
//! A cache from another version, or one that fails to parse, is ignored and
//! everything is reindexed. A cached offset beyond the file's current length
//! means the file was rewritten, and that one file is reindexed. Writes go to
//! a temporary file that is renamed into place, so a crash mid-write leaves
//! the previous cache intact.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::transcript::{Bucket, Sample, SessionData, Tracked};
use crate::snapshot::Tokens;

/// Bumped whenever the shape below changes; older caches are discarded.
const VERSION: u32 = 3;

/// Only samples this recent are written; older ones matter only to the
/// five-hour and trend figures, which they no longer fall in.
const SAMPLE_HOURS: i64 = 5;

/// At most this many samples per transcript are written.
const SAMPLE_LIMIT: usize = 4_000;

#[derive(Serialize, Deserialize)]
struct CacheFile {
    version: u32,
    files: Vec<CachedFile>,
}

/// One transcript's entry in the cache.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CachedFile {
    path: String,
    offset: u64,
    last_ms: i64,
    started_ms: i64,
    model: Option<String>,
    cwd: Option<String>,
    context: u64,
    totals: Tokens,
    cost_total: f64,
    requests: u64,
    sidechain_requests: u64,
    usage: Vec<(String, String, Bucket)>,
    tools: BTreeMap<String, u64>,
    last_prompt: Option<String>,
    recent_ids: Vec<String>,
    samples: Vec<(i64, u32, u32, u32, u32, f32)>,
}

impl CachedFile {
    /// The byte offset reached when this entry was written.
    pub(super) fn offset(&self) -> u64 {
        self.offset
    }

    /// Captures `tracked` for the cache, keeping samples newer than `cutoff_ms`.
    pub(super) fn capture(path: &Path, tracked: &Tracked, cutoff_ms: i64) -> Self {
        let data = &tracked.data;
        let recent: Vec<&Sample> = data
            .samples
            .iter()
            .filter(|sample| sample.ts_ms >= cutoff_ms)
            .collect();
        let start = recent.len().saturating_sub(SAMPLE_LIMIT);
        let narrow = |count: u64| u32::try_from(count).unwrap_or(u32::MAX);
        let samples = recent
            .get(start..)
            .unwrap_or_default()
            .iter()
            .map(|sample| {
                (
                    sample.ts_ms,
                    narrow(sample.tokens.input),
                    narrow(sample.tokens.cache_write),
                    narrow(sample.tokens.cache_read),
                    narrow(sample.tokens.output),
                    sample.cost as f32,
                )
            })
            .collect();
        Self {
            path: path.to_string_lossy().into_owned(),
            offset: tracked.offset,
            last_ms: data.last_ms,
            started_ms: data.started_ms,
            model: data.model.clone(),
            cwd: data.cwd.clone(),
            context: data.context,
            totals: data.totals,
            cost_total: data.cost_total,
            requests: data.requests,
            sidechain_requests: data.sidechain_requests,
            usage: data
                .usage
                .iter()
                .map(|((date, model), bucket)| (date.to_string(), model.clone(), *bucket))
                .collect(),
            tools: data.tools.clone(),
            last_prompt: data.last_prompt.clone(),
            recent_ids: tracked.recent.iter().cloned().collect(),
            samples,
        }
    }

    /// Rebuilds the parse state this entry captured.
    pub(super) fn restore(self, id: &str, project_slug: &str) -> Tracked {
        let usage = self
            .usage
            .into_iter()
            .filter_map(|(date, model, bucket)| {
                date.parse::<jiff::civil::Date>()
                    .ok()
                    .map(|date| ((date, model), bucket))
            })
            .collect();
        let samples = self
            .samples
            .into_iter()
            .map(
                |(ts_ms, input, cache_write, cache_read, output, cost)| Sample {
                    ts_ms,
                    tokens: Tokens {
                        input: input.into(),
                        cache_write: cache_write.into(),
                        cache_read: cache_read.into(),
                        output: output.into(),
                    },
                    cost: cost.into(),
                },
            )
            .collect();
        Tracked {
            offset: self.offset,
            seen: self.recent_ids.iter().cloned().collect(),
            recent: self.recent_ids.into_iter().collect(),
            data: SessionData {
                id: id.to_owned(),
                project_slug: project_slug.to_owned(),
                cwd: self.cwd,
                model: self.model,
                requests: self.requests,
                sidechain_requests: self.sidechain_requests,
                totals: self.totals,
                cost_total: self.cost_total,
                context: self.context,
                started_ms: self.started_ms,
                last_ms: self.last_ms,
                samples,
                usage,
                tools: self.tools,
                last_prompt: self.last_prompt,
            },
        }
    }
}

/// Where the cache lives when no path is given: the platform cache directory.
pub(super) fn default_path() -> Option<PathBuf> {
    named_path("history")
}

/// A cache file named `<stem>.json` beside the default one, for sources
/// other than the local directory.
pub(super) fn named_path(stem: &str) -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("XDG_CACHE_HOME"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))?;
    Some(base.join("claudemon").join(format!("{stem}.json")))
}

/// Every usable entry in the cache at `path`, keyed by transcript path.
/// A missing, unreadable, or outdated cache yields an empty map.
pub(super) fn read(path: &Path) -> HashMap<PathBuf, CachedFile> {
    let Ok(text) = fs::read(path) else {
        return HashMap::new();
    };
    let cache = match serde_json::from_slice::<CacheFile>(&text) {
        Ok(cache) if cache.version == VERSION => cache,
        Ok(_) | Err(_) => {
            log::info!("parse cache at {} is outdated; reindexing", path.display());
            return HashMap::new();
        }
    };
    cache
        .files
        .into_iter()
        .map(|file| (PathBuf::from(&file.path), file))
        .collect()
}

/// Writes `files` as the cache at `path`, atomically.
///
/// # Errors
///
/// Returns an error when the directory cannot be created or the file
/// cannot be written or renamed.
pub(super) fn write<'a>(
    path: &Path,
    files: impl Iterator<Item = (&'a PathBuf, &'a Tracked)>,
    now_ms: i64,
) -> anyhow::Result<()> {
    let cutoff = now_ms - SAMPLE_HOURS * 3600 * 1000;
    let cache = CacheFile {
        version: VERSION,
        files: files
            .map(|(file, tracked)| CachedFile::capture(file, tracked, cutoff))
            .collect(),
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, serde_json::to_vec(&cache)?)?;
    fs::rename(&temporary, path)?;
    Ok(())
}
