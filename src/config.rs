// ============================================================================
// Module:       config
// Description:  The optional config file: defaults for the window, budget,
//               refresh interval and alerts, each overridable by a flag.
//
// Dependencies: serde, toml; crate::format for durations
// ============================================================================

//! The config file.
//!
//! Every field is optional and parsed on its own, so a typo in one setting
//! is reported by name instead of discarding the whole file. Command-line
//! flags win over the file, and the file wins over the built-in defaults.
//!
//! The file lives at `%APPDATA%\claudemon\config.toml` on Windows and
//! `$XDG_CONFIG_HOME/claudemon/config.toml` (else `~/.config/…`) elsewhere.
//! `claudemon --init-config` writes a commented starting point there.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context as _;
use serde::Deserialize;

use crate::format;

/// The file's starting point, written by `--init-config`.
pub(crate) const TEMPLATE: &str = r#"# claudemon configuration. Every setting is optional; flags override these.

# Rolling window for the load rate: seconds, or 90s / 5m / 1h.
# window = "5m"

# Load per minute above which a session is flagged for throttling.
# budget = 200000

# Seconds between screen refreshes.
# interval = 1.0

# Claude Code's config directory (default: $CLAUDE_CONFIG_DIR or ~/.claude).
# claude_dir = "C:/Users/me/.claude"

# List sessions that ended long ago, not just live and recent ones.
# all = false

# Ring the terminal bell when a session crosses the budget.
# bell = false

# Height of the detail pane, in rows.
# detail_rows = 12

# Also show the sessions on your claude.ai account: Remote Control sessions
# on other machines, and cloud sessions. Uses Claude Code's own claude.ai
# sign-in; set to false to read local files only.
# claude_ai = true

# More places to read sessions from, one [[source]] table each.
#
# Running WSL distributions, read through \wsl.localhost (Windows only).
# "auto" reads every running distribution; a name reads just that one.
# [[source]]
# wsl = "auto"
#
# A remote machine over ssh. It needs claudemon installed; it runs
# `claudemon --stream` there. `ssh` is anything ssh accepts: an alias from
# ~/.ssh/config, host, or user@host. Keys or an agent must already work:
# claudemon never answers a password prompt.
# [[source]]
# ssh = "devbox"
# command = "~/.cargo/bin/claudemon"   # if claudemon is not on its PATH
"#;

/// Settings read from the file. `None` means "not set here".
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    /// Rolling window, as text (`5m`).
    pub(crate) window: Option<String>,
    /// Load-per-minute budget.
    pub(crate) budget: Option<f64>,
    /// Refresh interval in seconds.
    pub(crate) interval: Option<f64>,
    /// Claude Code's config directory.
    pub(crate) claude_dir: Option<PathBuf>,
    /// Whether long-ended sessions are listed.
    pub(crate) all: Option<bool>,
    /// Whether crossing the budget rings the bell.
    pub(crate) bell: Option<bool>,
    /// Detail pane height.
    pub(crate) detail_rows: Option<u16>,
    /// Whether the claude.ai account's sessions are read.
    pub(crate) claude_ai: Option<bool>,
    /// Extra sources, from `[[source]]` tables.
    #[serde(default, rename = "source")]
    pub(crate) sources: Vec<SourceConfig>,
}

/// One `[[source]]` table: exactly one of `wsl` or `ssh`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SourceConfig {
    /// `"auto"` for every running distribution, or one distribution's name.
    pub(crate) wsl: Option<String>,
    /// An ssh destination.
    pub(crate) ssh: Option<String>,
    /// The claudemon command on an ssh host.
    pub(crate) command: Option<String>,
}

impl Config {
    /// The window, parsed.
    ///
    /// # Errors
    ///
    /// Returns an error naming the setting when the text is not a duration.
    pub(crate) fn window(&self) -> anyhow::Result<Option<Duration>> {
        self.window
            .as_deref()
            .map(format::parse_duration)
            .transpose()
            .map_err(|error| anyhow::anyhow!("config `window`: {error}"))
    }
}

/// Where the config file lives by default.
pub(crate) fn default_path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(base.join("claudemon").join("config.toml"))
}

/// Reads the config at `path`. A missing file is an empty config.
///
/// # Errors
///
/// Returns an error when the file exists but cannot be read or parsed.
pub(crate) fn load(path: &Path) -> anyhow::Result<Config> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Config::default());
        }
        Err(error) => {
            return Err(error).with_context(|| format!("reading {}", path.display()));
        }
    };
    parse(&text).with_context(|| format!("in {}", path.display()))
}

/// Parses config text.
///
/// # Errors
///
/// Returns an error for malformed TOML or an unknown setting.
pub(crate) fn parse(text: &str) -> anyhow::Result<Config> {
    Ok(toml::from_str(text)?)
}

/// Writes [`TEMPLATE`] to `path` unless a file is already there.
///
/// # Errors
///
/// Returns an error when the file exists or cannot be written.
pub(crate) fn init(path: &Path) -> anyhow::Result<()> {
    if path.exists() {
        anyhow::bail!("{} already exists; not overwriting it", path.display());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, TEMPLATE).with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::{TEMPLATE, parse};
    use std::time::Duration;

    #[test]
    fn the_template_parses_to_an_empty_config() -> anyhow::Result<()> {
        let config = parse(TEMPLATE)?;
        assert!(config.budget.is_none(), "every setting is commented out");
        Ok(())
    }

    #[test]
    fn settings_parse_and_typos_are_reported() -> anyhow::Result<()> {
        let config = parse("window = \"10m\"\nbudget = 50000\nbell = true\n")?;
        assert_eq!(config.window()?, Some(Duration::from_secs(600)), "window");
        assert_eq!(config.budget, Some(50_000.0), "budget");
        assert_eq!(config.bell, Some(true), "bell");
        assert!(parse("budgte = 1").is_err(), "an unknown key is an error");
        let sources = parse(
            "[[source]]
wsl = \"auto\"
[[source]]
ssh = \"devbox\"
command = \"cm\"
",
        )?;
        assert_eq!(sources.sources.len(), 2, "two sources");
        assert_eq!(
            sources.sources.get(1).and_then(|s| s.ssh.as_deref()),
            Some("devbox"),
            "ssh"
        );
        assert!(
            parse(
                "[[source]]
sssh = \"x\"
"
            )
            .is_err(),
            "a typo in a source is an error"
        );
        assert!(
            parse("window = \"soon\"")?.window().is_err(),
            "a bad window is an error"
        );
        Ok(())
    }
}
