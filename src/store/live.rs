// ============================================================================
// Module:       store::live
// Description:  The session sidecars Claude Code keeps for running sessions:
//               pid, name, status, and when the status last changed.
//
// Dependencies: serde, serde_json
// ============================================================================

//! Live session state.
//!
//! A running Claude Code process keeps `<config>/sessions/<pid>.json` up to
//! date with its session id, the name shown in the UI, and whether it is
//! busy or idle. The file goes away when the process exits, so a session
//! with a sidecar is live and one without has ended.
//!
//! Every field is optional: the format belongs to Claude Code and changes
//! between versions, and a sidecar missing a field is still worth reading.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use serde::Deserialize;

/// One sidecar's contents.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LiveMeta {
    /// The Claude Code process.
    pub(crate) pid: Option<u32>,
    /// The session the process is running.
    pub(crate) session_id: Option<String>,
    /// Its working directory.
    pub(crate) cwd: Option<String>,
    /// The session's name.
    pub(crate) name: Option<String>,
    /// `busy`, `idle`, `waiting`…
    pub(crate) status: Option<String>,
    /// When `status` last changed, Unix milliseconds.
    pub(crate) status_updated_at: Option<i64>,
    /// Claude Code's version.
    pub(crate) version: Option<String>,
    /// How it was started.
    pub(crate) entrypoint: Option<String>,
}

/// Every readable sidecar under `config_dir`, keyed by session id.
pub(crate) fn load(config_dir: &Path) -> HashMap<String, LiveMeta> {
    let mut out = HashMap::new();
    let Ok(entries) = fs::read_dir(config_dir.join("sessions")) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        // A sidecar can be caught mid-rewrite; it is read again next tick.
        let Ok(text) = fs::read(&path) else {
            continue;
        };
        let Ok(meta) = serde_json::from_slice::<LiveMeta>(&text) else {
            continue;
        };
        if let Some(id) = meta.session_id.clone() {
            out.insert(id, meta);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::LiveMeta;

    #[test]
    fn a_sidecar_parses_with_unknown_fields() -> anyhow::Result<()> {
        let text = r#"{"pid":1032,"sessionId":"abc","name":"Spout","status":"busy",
            "statusUpdatedAt":1795722841431,"version":"2.1.330","peerFeatures":["x"]}"#;
        let meta: LiveMeta = serde_json::from_str(text)?;
        assert_eq!(meta.pid, Some(1032), "pid");
        assert_eq!(meta.status.as_deref(), Some("busy"), "status");
        assert_eq!(
            meta.status_updated_at,
            Some(1_795_722_841_431),
            "status time"
        );
        Ok(())
    }
}
