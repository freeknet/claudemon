// ============================================================================
// Module:       sources::wsl
// Description:  Finds the Claude Code directories inside running WSL
//               distributions, so they can be read like a local one.
//
// Dependencies: std::process (wsl.exe), std::fs (\\wsl.localhost shares)
// ============================================================================

//! WSL discovery.
//!
//! Windows exposes every running distribution's filesystem at
//! `\\wsl.localhost\<distro>\`, so a Claude Code directory inside WSL can be
//! read with the same incremental reader as the Windows one: no install and
//! no process inside the distribution.
//!
//! Only distributions that are already running are listed
//! (`wsl.exe --list --running`): touching a stopped one's share would boot
//! its VM, and a monitor should not start machines to look at them.

use std::path::PathBuf;
use std::process::{Command, Stdio};

/// A Claude Code directory found inside a distribution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Found {
    /// The distribution.
    pub(super) distro: String,
    /// The Linux user whose home it is in.
    pub(super) user: String,
    /// The directory, as a Windows path.
    pub(super) dir: PathBuf,
}

/// Every running distribution, or none off Windows or without WSL.
pub(super) fn running_distros() -> Vec<String> {
    if !cfg!(windows) {
        return Vec::new();
    }
    let output = Command::new("wsl.exe")
        .args(["--list", "--running", "--quiet"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    match output {
        Ok(output) if output.status.success() => parse_list(&output.stdout),
        Ok(_) | Err(_) => Vec::new(),
    }
}

/// The distribution names in `wsl.exe --list --quiet` output.
///
/// `wsl.exe` writes UTF-16LE (with or without a byte-order mark) to a pipe,
/// one name per line; older builds and some settings write UTF-8 instead.
pub(super) fn parse_list(bytes: &[u8]) -> Vec<String> {
    let utf16 = bytes.len() >= 2
        && bytes.iter().skip(1).step_by(2).filter(|b| **b == 0).count() * 2 >= bytes.len() / 2;
    let text = if utf16 {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };
    text.lines()
        .map(|line| line.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}'))
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The Claude Code directories in `distro`: each user's `~/.claude` under
/// `/home`, and root's, that hold a `projects` directory.
pub(super) fn claude_dirs(distro: &str) -> Vec<Found> {
    let share = PathBuf::from(format!(r"\\wsl.localhost\{distro}"));
    let mut homes: Vec<(String, PathBuf)> = std::fs::read_dir(share.join("home"))
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| {
                    (
                        entry.file_name().to_string_lossy().into_owned(),
                        entry.path(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    homes.push(("root".to_owned(), share.join("root")));
    let mut found: Vec<Found> = homes
        .into_iter()
        .map(|(user, home)| (user, home.join(".claude")))
        .filter(|(_, dir)| dir.join("projects").is_dir())
        .map(|(user, dir)| Found {
            distro: distro.to_owned(),
            user,
            dir,
        })
        .collect();
    found.sort_by(|a, b| a.user.cmp(&b.user));
    found
}

/// The source name for a found directory: `wsl:<distro>`, with the user
/// appended when the distribution has more than one.
pub(super) fn source_name(found: &Found, users_in_distro: usize) -> String {
    if users_in_distro > 1 {
        format!("wsl:{}/{}", found.distro, found.user)
    } else {
        format!("wsl:{}", found.distro)
    }
}

#[cfg(test)]
mod tests {
    use super::{Found, parse_list, source_name};
    use std::path::PathBuf;

    #[test]
    fn utf16_and_utf8_listings_both_parse() -> anyhow::Result<()> {
        let utf16: Vec<u8> = "\u{feff}Debian\r\nUbuntu-24.04\r\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(
            parse_list(&utf16),
            ["Debian", "Ubuntu-24.04"],
            "UTF-16LE with BOM"
        );
        assert_eq!(parse_list(b"Debian\nArch\n"), ["Debian", "Arch"], "UTF-8");
        assert!(parse_list(b"").is_empty(), "nothing running");
        Ok(())
    }

    #[test]
    fn names_include_the_user_only_when_needed() -> anyhow::Result<()> {
        let found = Found {
            distro: "Debian".to_owned(),
            user: "me".to_owned(),
            dir: PathBuf::from(r"\\wsl.localhost\Debian\home\me\.claude"),
        };
        assert_eq!(source_name(&found, 1), "wsl:Debian", "one user");
        assert_eq!(source_name(&found, 2), "wsl:Debian/me", "several users");
        Ok(())
    }
}
