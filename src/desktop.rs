// ============================================================================
// Module:       desktop
// Description:  The two places the app reaches outside the terminal: the
//               clipboard, and the platform's file manager.
//
// Dependencies: std::process (clip / pbcopy / wl-copy / xclip; explorer /
//               open / xdg-open)
// ============================================================================

//! Clipboard and file-manager access, without a crate per platform.
//!
//! Copying tries the platform's own clipboard tool first, then falls back
//! to the OSC 52 escape sequence, which most modern terminals (Windows
//! Terminal, iTerm2, kitty, WezTerm, tmux with `set-clipboard on`) turn into
//! a clipboard write, and which also works over SSH.

use std::io::Write as _;
use std::process::{Command, Stdio};

/// Puts `text` on the clipboard.
///
/// # Errors
///
/// Returns an error only when no clipboard tool worked and the OSC 52
/// sequence could not be written to the terminal.
pub(crate) fn copy(text: &str) -> std::io::Result<()> {
    let tools: &[(&str, &[&str])] = if cfg!(windows) {
        &[("clip", &[])]
    } else if cfg!(target_os = "macos") {
        &[("pbcopy", &[])]
    } else {
        &[("wl-copy", &[]), ("xclip", &["-selection", "clipboard"])]
    };
    for (program, args) in tools {
        if pipe_to(program, args, text).is_ok() {
            return Ok(());
        }
    }
    let mut stdout = std::io::stdout();
    write!(stdout, "\x1b]52;c;{}\x07", base64(text.as_bytes()))?;
    stdout.flush()
}

/// Opens `path` in the platform's file manager, without waiting for it.
///
/// # Errors
///
/// Returns an error when the file manager cannot be started.
pub(crate) fn open(path: &str) -> std::io::Result<()> {
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    Command::new(program)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
}

/// Runs `program` with `text` on its stdin and waits for it to succeed.
fn pipe_to(program: &str, args: &[&str], text: &str) -> std::io::Result<()> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(text.as_bytes())?;
    }
    let status = child.wait()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "{program} exited with {status}"
        )))
    }
}

/// Standard base64 with padding, for OSC 52.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let symbol = |index: u32| char::from(ALPHABET[(index & 63) as usize]);
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let [a, b, c] = [0, 1, 2].map(|i| chunk.get(i).copied().map_or(0, u32::from));
        let group = (a << 16) | (b << 8) | c;
        out.push(symbol(group >> 18));
        out.push(symbol(group >> 12));
        out.push(if chunk.len() > 1 {
            symbol(group >> 6)
        } else {
            '='
        });
        out.push(if chunk.len() > 2 { symbol(group) } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::base64;

    #[test]
    fn base64_matches_the_rfc_vectors() -> anyhow::Result<()> {
        for (input, expected) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(input.as_bytes()), expected, "base64({input:?})");
        }
        Ok(())
    }
}
