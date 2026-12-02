// ============================================================================
// Module:       memory::probe
// Description:  Lists the processes that might belong to Claude, with their
//               memory figures, using the platform's own tools.
//
// Dependencies: std::process (powershell on Windows, ps elsewhere),
//               serde_json
// ============================================================================

//! One listing of candidate processes.
//!
//! On Windows this asks CIM (`Win32_Process`) through PowerShell, which
//! reports private bytes (commit charge) as well as the working set. Private
//! bytes are what a leak grows: the working set shrinks whenever Windows
//! trims a process, so it can look healthy while the commit charge climbs.
//! Elsewhere `ps` reports the resident set only.
//!
//! Shelling out costs a fraction of a second per listing, which is nothing
//! at the sampling rates this is used at, and keeps the crate free of
//! platform bindings and `unsafe`.

use std::process::{Command, Stdio};

use serde::Deserialize;

/// One process, as the platform reported it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Proc {
    /// Process id.
    pub(crate) pid: u32,
    /// Parent process id.
    pub(crate) ppid: u32,
    /// Executable file name, e.g. `claude.exe`.
    pub(crate) name: String,
    /// Full path of the executable, when readable.
    pub(crate) exe: Option<String>,
    /// Full command line, when readable.
    pub(crate) command: String,
    /// Resident memory (working set), bytes.
    pub(crate) working_set: u64,
    /// Private bytes (commit charge); Windows only.
    pub(crate) private: Option<u64>,
    /// Open handles; Windows only.
    pub(crate) handles: Option<u32>,
}

/// Lists the processes that could be Claude's.
///
/// # Errors
///
/// Returns an error when the platform tool cannot be run or its output
/// cannot be read.
pub(crate) fn list() -> anyhow::Result<Vec<Proc>> {
    if cfg!(windows) {
        list_windows()
    } else {
        list_unix()
    }
}

/// Ends process `pid` and, on Windows, every process it started (a
/// session's MCP servers and shells would otherwise be orphaned).
///
/// # Errors
///
/// Returns an error when the platform tool cannot be run or refuses.
pub(crate) fn terminate(pid: u32) -> anyhow::Result<()> {
    let pid_text = pid.to_string();
    let (program, args): (&str, Vec<&str>) = if cfg!(windows) {
        // A console process has no window to close, so /F is the only way.
        ("taskkill", vec!["/PID", &pid_text, "/T", "/F"])
    } else {
        ("kill", vec!["-TERM", &pid_text])
    };
    let status = Command::new(program)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|error| anyhow::anyhow!("could not run {program}: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        anyhow::bail!("{program} exited with {status}")
    }
}

/// Windows: CIM through PowerShell, as JSON.
fn list_windows() -> anyhow::Result<Vec<Proc>> {
    // `-InputObject @(...)` keeps a single match an array.
    const SCRIPT: &str = "$p = Get-CimInstance Win32_Process \
        -Filter \"Name='claude.exe' OR Name='node.exe'\" | Select-Object \
        ProcessId,ParentProcessId,Name,ExecutablePath,CommandLine,\
        WorkingSetSize,PrivatePageCount,HandleCount; \
        ConvertTo-Json -Compress -InputObject @($p)";
    let output = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|error| anyhow::anyhow!("could not run powershell: {error}"))?;
    if !output.status.success() {
        anyhow::bail!("powershell exited with {}", output.status);
    }
    parse_windows(&String::from_utf8_lossy(&output.stdout))
}

/// One `Win32_Process` row.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct CimProcess {
    process_id: u32,
    parent_process_id: Option<u32>,
    name: Option<String>,
    executable_path: Option<String>,
    command_line: Option<String>,
    working_set_size: Option<u64>,
    private_page_count: Option<u64>,
    handle_count: Option<u32>,
}

/// Parses PowerShell's JSON listing.
fn parse_windows(text: &str) -> anyhow::Result<Vec<Proc>> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<CimProcess> = serde_json::from_str(text)
        .map_err(|error| anyhow::anyhow!("unreadable process listing: {error}"))?;
    Ok(rows
        .into_iter()
        .map(|row| Proc {
            pid: row.process_id,
            ppid: row.parent_process_id.unwrap_or(0),
            name: row.name.unwrap_or_default(),
            exe: row.executable_path,
            command: row.command_line.unwrap_or_default(),
            working_set: row.working_set_size.unwrap_or(0),
            // Despite its name, CIM reports this in bytes.
            private: row.private_page_count,
            handles: row.handle_count,
        })
        .collect())
}

/// Linux and macOS: `ps`, which reports the resident set in KiB.
fn list_unix() -> anyhow::Result<Vec<Proc>> {
    let output = Command::new("ps")
        .args(["-A", "-ww", "-o", "pid=,ppid=,rss=,args="])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|error| anyhow::anyhow!("could not run ps: {error}"))?;
    if !output.status.success() {
        anyhow::bail!("ps exited with {}", output.status);
    }
    Ok(parse_ps(&String::from_utf8_lossy(&output.stdout)))
}

/// Parses `ps -o pid=,ppid=,rss=,args=`, keeping lines that mention Claude.
fn parse_ps(text: &str) -> Vec<Proc> {
    let own = std::process::id();
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse::<u32>().ok()?;
            let ppid = fields.next()?.parse::<u32>().ok()?;
            let rss_kib = fields.next()?.parse::<u64>().ok()?;
            let command = fields.collect::<Vec<_>>().join(" ");
            if pid == own || !command.to_ascii_lowercase().contains("claude") {
                return None;
            }
            let exe = command.split(" --").next().unwrap_or(&command).to_owned();
            let name = exe.rsplit('/').next().unwrap_or(&exe).to_owned();
            Some(Proc {
                pid,
                ppid,
                name,
                exe: Some(exe),
                command,
                working_set: rss_kib.saturating_mul(1024),
                private: None,
                handles: None,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{parse_ps, parse_windows};

    #[test]
    fn cim_json_parses_with_missing_fields() -> anyhow::Result<()> {
        let text = r#"[{"ProcessId":10,"ParentProcessId":4,"Name":"claude.exe",
            "ExecutablePath":null,"CommandLine":null,"WorkingSetSize":2048,
            "PrivatePageCount":4096,"HandleCount":7},{"ProcessId":11}]"#;
        let procs = parse_windows(text)?;
        assert_eq!(procs.len(), 2, "two rows");
        let first = procs.first().ok_or_else(|| anyhow::anyhow!("no rows"))?;
        assert_eq!(first.private, Some(4096), "private bytes");
        assert_eq!(first.working_set, 2048, "working set");
        assert_eq!(first.handles, Some(7), "handles");
        assert!(parse_windows("  ")?.is_empty(), "no output is no processes");
        Ok(())
    }

    #[test]
    fn ps_lines_keep_only_claude() -> anyhow::Result<()> {
        let text = "  1 0 100 /sbin/init\n\
                    42 1 2048 /Applications/Claude.app/Contents/MacOS/Claude\n\
                    43 42 10 /Applications/Claude.app/Contents/Frameworks/Claude Helper \
                    (Renderer).app/Contents/MacOS/Claude Helper (Renderer) --type=renderer\n";
        let procs = parse_ps(text);
        assert_eq!(procs.len(), 2, "init is dropped");
        let first = procs.first().ok_or_else(|| anyhow::anyhow!("no rows"))?;
        assert_eq!(first.working_set, 2048 * 1024, "KiB to bytes");
        assert_eq!(first.name, "Claude", "file name");
        Ok(())
    }
}
