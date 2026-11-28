// ============================================================================
// Module:       report
// Description:  Non-interactive output: a plain-text table for `--once` and
//               pipes, and a JSON document for `--json`.
//
// Dependencies: serde, serde_json, jiff; crate::app::Data, crate::format
// ============================================================================

//! One-shot reports.
//!
//! These print the same figures the TUI shows, for scripts, status bars and
//! a quick look without taking over the terminal. The JSON field names are
//! camelCase and stable; new fields may be added, existing ones are not
//! renamed.

use std::fmt::Write as _;
use std::time::Duration;

use serde::Serialize;

use crate::app::Data;
use crate::format;
use crate::pricing;
use crate::snapshot::{
    DailyTotal, ModelTotal, SessionState, Snapshot, SourceHealth, SourceStatus, Totals,
};

/// What a report is about, beyond the data.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Context {
    /// Rolling window for rates.
    pub(crate) window: Duration,
    /// Load-per-minute budget.
    pub(crate) budget: f64,
    /// Whether to colour the plain report.
    pub(crate) color: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Weights {
    input: f64,
    cache_write: f64,
    cache_read: f64,
    output: f64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JsonReport<'a> {
    generated_at: String,
    window_seconds: u64,
    budget_per_min: f64,
    weights: Weights,
    totals: &'a Totals,
    daily: &'a [DailyTotal],
    models: &'a [ModelTotal],
    sessions: &'a [Snapshot],
    sources: &'a [SourceStatus],
}

/// The JSON report.
///
/// # Errors
///
/// Returns an error if serialisation fails (it does not for these types).
pub(crate) fn json(data: &Data, context: Context) -> anyhow::Result<String> {
    let report = JsonReport {
        generated_at: jiff::Timestamp::now().to_string(),
        window_seconds: context.window.as_secs(),
        budget_per_min: context.budget,
        weights: Weights {
            input: pricing::WEIGHT_INPUT,
            cache_write: pricing::WEIGHT_CACHE_WRITE,
            cache_read: pricing::WEIGHT_CACHE_READ,
            output: pricing::WEIGHT_OUTPUT,
        },
        totals: &data.totals,
        daily: &data.daily,
        models: &data.models,
        sessions: &data.sessions,
        sources: &data.sources,
    };
    Ok(serde_json::to_string_pretty(&report)?)
}

/// The plain-text report.
pub(crate) fn plain(data: &Data, context: Context) -> String {
    let paint = |code: &str, text: &str| {
        if context.color {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    };
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}  {}",
        paint("1;36", "claudemon"),
        paint(
            "2",
            &format!(
                "{}  ·  {} window  ·  budget {}/min load",
                jiff::ZonedDateTime::now().strftime("%Y-%m-%d %H:%M:%S"),
                format::window(context.window),
                format::load(context.budget)
            )
        )
    );
    let _ = writeln!(
        out,
        "{:<2}{:<28} {:<18} {:<7} {:>9} {:>8} {:>9} {:>9} {:>7} {:>7}",
        "", "SESSION", "PROJECT", "STATE", "LOAD/MIN", "$/HOUR", "5H LOAD", "TODAY", "CTX", "LAST"
    );
    let sessions = &data.sessions;
    let several = data.sources.len() > 1;
    if sessions.is_empty() {
        let _ = writeln!(
            out,
            "\n  no active Claude Code sessions (use --all to include older ones)"
        );
    }
    for session in sessions {
        let over = session.load_per_min >= context.budget;
        let flag = if over {
            "▲"
        } else {
            match session.state {
                SessionState::Busy => "●",
                SessionState::Waiting => "◐",
                SessionState::Idle | SessionState::Live => "○",
                SessionState::Ended => " ",
            }
        };
        let line = format!(
            "{flag:<2}{label:<28} {project:<18} {state:<7} {load:>9} {spend:>8} {h5:>9} {today:>9} {ctx:>7} {last:>7}",
            label = format::truncate(&session.label(), 27),
            project = format::truncate(&project_label(session, several), 18),
            state = session.state.label(),
            load = format::load(session.load_per_min),
            spend = format::dollars(session.cost_per_hour),
            h5 = format::load(session.load_5h),
            today = format::load(session.load_today),
            ctx = format::tokens(session.context),
            last = format::age(session.last_seen_secs),
        );
        let _ = writeln!(out, "{}", if over { paint("1;31", &line) } else { line });
    }

    let live = sessions.iter().filter(|s| s.state.is_live()).count();
    let flagged = sessions
        .iter()
        .filter(|s| s.load_per_min >= context.budget)
        .count();
    let load: f64 = sessions.iter().map(|s| s.load_per_min).sum();
    let spend: f64 = sessions.iter().map(|s| s.cost_per_hour).sum();
    let totals = &data.totals;
    let _ = writeln!(
        out,
        "\n{}",
        paint(
            "2",
            &format!(
                "{} sessions · {live} live · {flagged} over budget · load {}/min · est. {}/h",
                sessions.len(),
                format::load(load),
                format::dollars(spend),
            )
        )
    );
    let _ = writeln!(
        out,
        "{}",
        paint(
            "2",
            &totals
                .named()
                .iter()
                .map(|(name, period)| format!(
                    "{} {} ({})",
                    name.to_lowercase(),
                    format::load(period.load),
                    format::dollars(period.cost)
                ))
                .collect::<Vec<_>>()
                .join(" · ")
        )
    );
    if several {
        let line = data
            .sources
            .iter()
            .map(|source| match (&source.health, &source.message) {
                (SourceHealth::Ok, _) => format!("{} ok ({})", source.name, source.sessions),
                (SourceHealth::Connecting, _) => format!("{} connecting", source.name),
                (SourceHealth::Error, message) => format!(
                    "{} error: {}",
                    source.name,
                    message.as_deref().unwrap_or("unknown")
                ),
            })
            .collect::<Vec<_>>()
            .join(" · ");
        let _ = writeln!(out, "{}", paint("2", &format!("sources: {line}")));
    }
    out
}

/// The project column: prefixed with the source when there are several.
fn project_label(session: &Snapshot, several: bool) -> String {
    if several && session.source != "local" {
        format!("{}/{}", session.source, session.project)
    } else {
        session.project.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::{Context, json, plain};
    use crate::app::Data;
    use crate::app::tests::session;
    use std::time::Duration;

    fn context() -> Context {
        Context {
            window: Duration::from_secs(300),
            budget: 200_000.0,
            color: false,
        }
    }

    #[test]
    fn the_plain_report_lists_sessions_and_totals() -> anyhow::Result<()> {
        let data = Data {
            sessions: vec![session("aaaa", "Strobe", 408_000.0)],
            ..Data::default()
        };
        let text = plain(&data, context());
        assert!(text.contains("Strobe"), "session row: {text}");
        assert!(text.contains("408.0k"), "load: {text}");
        assert!(text.contains("1 over budget"), "summary: {text}");
        assert!(text.contains("this month"), "periods: {text}");
        assert!(!text.contains('\x1b'), "no colour when disabled: {text:?}");
        Ok(())
    }

    #[test]
    fn the_json_report_has_stable_camel_case_fields() -> anyhow::Result<()> {
        let data = Data {
            sessions: vec![session("aaaa", "Strobe", 1.0)],
            ..Data::default()
        };
        let value: serde_json::Value = serde_json::from_str(&json(&data, context())?)?;
        assert_eq!(value["windowSeconds"], 300, "window");
        assert_eq!(value["weights"]["cacheRead"], 0.1, "weights");
        assert_eq!(value["sessions"][0]["state"], "busy", "state is lowercase");
        assert!(
            value["sessions"][0]["loadPerMin"].is_number(),
            "camelCase rates"
        );
        assert!(value["totals"]["allTime"]["cost"].is_number(), "totals");
        Ok(())
    }
}
