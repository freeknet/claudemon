// ============================================================================
// Module:       sources::stream
// Description:  The line protocol between `claudemon --stream` on a remote
//               host and the SSH source reading it: one JSON frame per line.
//
// Dependencies: serde, serde_json; crate::snapshot
// ============================================================================

//! The stream protocol.
//!
//! `claudemon --stream` writes one compact JSON object per line, one per
//! refresh, for as long as its stdout stays open. Each frame is a complete
//! snapshot of that machine (sessions, calendar totals, daily and per-model
//! figures), so a reader that misses a frame loses nothing but latency, and
//! a reconnect needs no handshake.
//!
//! Frames carry [`VERSION`]. A reader refuses frames of another version
//! rather than misreading them, and says which side to update.

use serde::{Deserialize, Serialize};

use super::SourceData;
use crate::snapshot::{DailyTotal, ModelTotal, Snapshot, Totals};

/// The protocol version this build writes and reads. Bump it when a frame
/// field changes meaning or is removed; adding a field does not need it.
pub(crate) const VERSION: u32 = 1;

/// One frame, as it travels.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Frame {
    stream_version: u32,
    sessions: Vec<Snapshot>,
    totals: Totals,
    daily: Vec<DailyTotal>,
    models: Vec<ModelTotal>,
    /// The host's Remote Control machine id, so a reader also following
    /// claude.ai can tell which of those sessions this host already reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    machine_id: Option<String>,
}

/// One line of the stream for `data`, without the newline.
///
/// # Errors
///
/// Returns an error if serialisation fails (it does not for these types).
pub(crate) fn encode(data: &SourceData) -> anyhow::Result<String> {
    let frame = Frame {
        stream_version: VERSION,
        sessions: data.sessions.clone(),
        totals: data.totals,
        daily: data.daily.clone(),
        models: data.models.clone(),
        machine_id: data.machine_id.clone(),
    };
    Ok(serde_json::to_string(&frame)?)
}

/// What a received line turned out to be.
#[derive(Debug)]
pub(super) enum Decoded {
    /// A frame.
    Frame(Box<SourceData>),
    /// Not a frame at all (a login script's chatter, say): ignore it.
    Noise,
}

/// Parses one received line.
///
/// # Errors
///
/// Returns a message for the Sources view when the line is a frame this
/// build cannot read: another protocol version, or malformed JSON.
pub(super) fn decode(line: &str) -> Result<Decoded, String> {
    let line = line.trim();
    if !line.starts_with('{') {
        return Ok(Decoded::Noise);
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Header {
        stream_version: u32,
    }
    let header: Header =
        serde_json::from_str(line).map_err(|error| format!("unreadable frame: {error}"))?;
    match header.stream_version.cmp(&VERSION) {
        std::cmp::Ordering::Equal => {}
        std::cmp::Ordering::Greater => {
            return Err(format!(
                "the remote claudemon speaks stream v{}, this one v{VERSION}: update this one",
                header.stream_version
            ));
        }
        std::cmp::Ordering::Less => {
            return Err(format!(
                "the remote claudemon speaks stream v{}, this one v{VERSION}: update the remote",
                header.stream_version
            ));
        }
    }
    let frame: Frame =
        serde_json::from_str(line).map_err(|error| format!("unreadable frame: {error}"))?;
    Ok(Decoded::Frame(Box::new(SourceData {
        sessions: frame.sessions,
        totals: frame.totals,
        daily: frame.daily,
        models: frame.models,
        machine_id: frame.machine_id,
    })))
}

#[cfg(test)]
mod tests {
    use super::{Decoded, VERSION, decode, encode};
    use crate::app::tests::session;
    use crate::sources::SourceData;

    #[test]
    fn a_frame_round_trips() -> anyhow::Result<()> {
        let data = SourceData {
            sessions: vec![session("aaaa", "Remote work", 1_234.0)],
            ..SourceData::default()
        };
        let line = encode(&data)?;
        assert!(!line.contains('\n'), "a frame is one line");
        let Decoded::Frame(back) = decode(&line).map_err(anyhow::Error::msg)? else {
            anyhow::bail!("a frame decoded as noise");
        };
        let first = back
            .sessions
            .first()
            .ok_or_else(|| anyhow::anyhow!("no session"))?;
        assert_eq!(first.label(), "Remote work", "the session survives");
        assert_eq!(first.trend, [0, 100, 400, 900, 1600], "the trend survives");
        Ok(())
    }

    #[test]
    fn noise_is_ignored_and_other_versions_are_refused() -> anyhow::Result<()> {
        assert!(
            matches!(decode("Welcome to devbox!"), Ok(Decoded::Noise)),
            "a login banner is noise"
        );
        let newer = format!("{{\"streamVersion\":{}}}", VERSION + 1);
        let error = decode(&newer).err().unwrap_or_default();
        assert!(error.contains("update this one"), "newer remote: {error}");
        assert!(decode("{not json").is_err(), "a broken frame is an error");
        Ok(())
    }
}
