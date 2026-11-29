// ============================================================================
// Module:       sources::ssh
// Description:  A remote machine as a source: `claudemon --stream` run over
//               ssh, read on a background thread, reconnected when it drops.
//
// Dependencies: std::process (the system ssh client), std::thread;
//               sources::stream for the frame format
// ============================================================================

//! SSH sources.
//!
//! The remote machine runs `claudemon --stream`, which does its own
//! incremental reading and caching there and writes one small JSON frame
//! per refresh. Here, one long-lived `ssh` child per host is read on a
//! background thread that keeps the latest frame; the UI never waits on the
//! network.
//!
//! The system `ssh` client is used as is (or `$CLAUDEMON_SSH`, for a
//! different client), so `~/.ssh/config` aliases, keys
//! and the agent all apply. `BatchMode=yes` makes a missing key an error
//! instead of a password prompt the user cannot see, and keep-alives turn a
//! dead link into an error within about 45 seconds. A dropped connection is
//! retried with backoff, from 2 seconds up to a minute.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::stream::{self, Decoded};
use super::{Query, SourceData};
use crate::snapshot::SourceHealth;

/// The command a source runs on its host unless configured otherwise.
pub(crate) const DEFAULT_COMMAND: &str = "claudemon";

/// A remote machine to read, as configured.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    /// What to pass to `ssh`: a `~/.ssh/config` alias, `host`, or `user@host`.
    pub(crate) host: String,
    /// The claudemon command on the host.
    pub(crate) command: String,
}

impl Target {
    /// A target, refusing hosts that `ssh` would read as an option.
    ///
    /// # Errors
    ///
    /// Returns an error for an empty host, or one starting with `-` or
    /// containing whitespace.
    pub(crate) fn new(host: &str, command: Option<&str>) -> anyhow::Result<Self> {
        let host = host.trim();
        if host.is_empty() || host.starts_with('-') || host.chars().any(char::is_whitespace) {
            anyhow::bail!("`{host}` is not an ssh host name");
        }
        Ok(Self {
            host: host.to_owned(),
            command: command
                .map(str::trim)
                .filter(|command| !command.is_empty())
                .unwrap_or(DEFAULT_COMMAND)
                .to_owned(),
        })
    }

    /// The source's display name.
    pub(crate) fn name(&self) -> String {
        format!("ssh:{}", self.host)
    }
}

/// The ssh client to run: `$CLAUDEMON_SSH` if set, else `ssh` from the PATH.
fn program() -> std::ffi::OsString {
    std::env::var_os("CLAUDEMON_SSH")
        .filter(|program| !program.is_empty())
        .unwrap_or_else(|| "ssh".into())
}

/// The arguments for `ssh` that start the remote stream.
pub(super) fn ssh_args(target: &Target, query: &Query) -> Vec<String> {
    let mut args: Vec<String> = [
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=10",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=3",
        "--",
    ]
    .map(str::to_owned)
    .to_vec();
    args.push(target.host.clone());
    args.push(target.command.clone());
    args.push("--stream".to_owned());
    args.push("--interval".to_owned());
    args.push(format!("{}", query.interval.as_secs_f64().max(1.0)));
    args.push("--window".to_owned());
    args.push(format!("{}s", query.window.as_secs().max(1)));
    args.push("--days".to_owned());
    args.push(query.days.to_string());
    if query.all {
        args.push("--all".to_owned());
    }
    args
}

/// What the reader thread last learned.
#[derive(Debug)]
struct Shared {
    data: Option<SourceData>,
    received: Option<Instant>,
    health: SourceHealth,
    message: Option<String>,
}

/// What a source reports to the collector.
#[derive(Clone, Debug)]
pub(super) struct Report {
    /// The latest frame, if any arrived.
    pub(super) data: Option<SourceData>,
    /// When it arrived.
    pub(super) received: Option<Instant>,
    /// Whether the connection is up.
    pub(super) health: SourceHealth,
    /// What went wrong, or what is happening.
    pub(super) message: Option<String>,
}

/// A running SSH source. Dropping it stops the reader and the ssh child.
#[derive(Debug)]
pub(super) struct SshSource {
    target: Target,
    query: Query,
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
}

impl SshSource {
    /// Starts reading `target` in the background.
    pub(super) fn start(target: Target, query: Query) -> Self {
        let source = Self {
            target,
            query,
            shared: Arc::new(Mutex::new(Shared {
                data: None,
                received: None,
                health: SourceHealth::Connecting,
                message: Some("connecting".to_owned()),
            })),
            stop: Arc::new(AtomicBool::new(false)),
            child: Arc::new(Mutex::new(None)),
        };
        let args = ssh_args(&source.target, &source.query);
        let shared = Arc::clone(&source.shared);
        let stop = Arc::clone(&source.stop);
        let child = Arc::clone(&source.child);
        let host = source.target.host.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("ssh {host}"))
            .spawn(move || run(&args, &shared, &stop, &child));
        if let Err(error) = spawned {
            set(
                &source.shared,
                SourceHealth::Error,
                Some(format!("could not start a reader thread: {error}")),
            );
        }
        source
    }

    /// The target being read.
    pub(super) fn target(&self) -> &Target {
        &self.target
    }

    /// The command line, for display.
    pub(super) fn command_line(&self) -> String {
        format!(
            "{} {}",
            program().to_string_lossy(),
            ssh_args(&self.target, &self.query).join(" ")
        )
    }

    /// What the reader has so far.
    pub(super) fn report(&self) -> Report {
        let shared = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        Report {
            data: shared.data.clone(),
            received: shared.received,
            health: shared.health,
            message: shared.message.clone(),
        }
    }

    /// The host's Remote Control machine id, once a frame has carried it.
    pub(super) fn machine_id(&self) -> Option<String> {
        let shared = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        shared
            .data
            .as_ref()
            .and_then(|data| data.machine_id.clone())
    }

    /// Whether a first frame or a failure has been seen.
    pub(super) fn settled(&self) -> bool {
        let shared = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        shared.data.is_some() || shared.health == SourceHealth::Error
    }
}

impl Drop for SshSource {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let mut child = self.child.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(child) = child.as_mut() {
            // Already exited is fine; there is nothing else to do on the way out.
            let _ = child.kill();
        }
    }
}

/// Records a state change.
fn set(shared: &Mutex<Shared>, health: SourceHealth, message: Option<String>) {
    let mut shared = shared.lock().unwrap_or_else(PoisonError::into_inner);
    shared.health = health;
    shared.message = message;
}

/// The reader thread: connect, read frames until the stream ends, wait, retry.
fn run(args: &[String], shared: &Mutex<Shared>, stop: &AtomicBool, slot: &Mutex<Option<Child>>) {
    let mut backoff = Duration::from_secs(2);
    while !stop.load(Ordering::SeqCst) {
        set(
            shared,
            SourceHealth::Connecting,
            Some("connecting".to_owned()),
        );
        let outcome = session(args, shared, stop, slot);
        if stop.load(Ordering::SeqCst) {
            break;
        }
        if outcome.received_any {
            backoff = Duration::from_secs(2);
        }
        set(
            shared,
            SourceHealth::Error,
            Some(format!(
                "{} (retrying in {}s)",
                outcome.reason,
                backoff.as_secs()
            )),
        );
        let until = Instant::now() + backoff;
        while Instant::now() < until && !stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(200));
        }
        backoff = (backoff * 2).min(Duration::from_secs(60));
    }
}

/// How one connection ended.
struct Outcome {
    reason: String,
    received_any: bool,
}

/// One connection: spawn ssh, read frames until it ends, say why it ended.
fn session(
    args: &[String],
    shared: &Mutex<Shared>,
    stop: &AtomicBool,
    slot: &Mutex<Option<Child>>,
) -> Outcome {
    let spawned = Command::new(program())
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(error) => {
            return Outcome {
                reason: format!("could not run ssh: {error}"),
                received_any: false,
            };
        }
    };
    let stdout = child.stdout.take();
    let stderr_tail = child.stderr.take().map(collect_tail);
    *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(child);

    let mut received_any = false;
    let mut problem: Option<String> = None;
    if let Some(stdout) = stdout {
        for line in BufReader::new(stdout).lines() {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            let Ok(line) = line else {
                break;
            };
            match stream::decode(&line) {
                Ok(Decoded::Frame(data)) => {
                    received_any = true;
                    problem = None;
                    let mut shared = shared.lock().unwrap_or_else(PoisonError::into_inner);
                    shared.data = Some(*data);
                    shared.received = Some(Instant::now());
                    shared.health = SourceHealth::Ok;
                    shared.message = None;
                }
                Ok(Decoded::Noise) => {}
                Err(message) => {
                    set(shared, SourceHealth::Error, Some(message.clone()));
                    problem = Some(message);
                }
            }
        }
    }

    let child = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
    let status = child.and_then(|mut child| child.wait().ok());
    let stderr = stderr_tail
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();
    let reason = problem.unwrap_or_else(|| explain(status.and_then(|s| s.code()), &stderr));
    Outcome {
        reason,
        received_any,
    }
}

/// Reads a child's stderr to the end on its own thread, keeping the last lines.
fn collect_tail(stderr: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut tail: VecDeque<String> = VecDeque::new();
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            let line = line.trim().to_owned();
            if line.is_empty() {
                continue;
            }
            tail.push_back(line);
            if tail.len() > 3 {
                tail.pop_front();
            }
        }
        tail.into_iter().collect::<Vec<_>>().join(" · ")
    })
}

/// Why a connection ended, in words someone can act on.
pub(super) fn explain(code: Option<i32>, stderr: &str) -> String {
    let stderr = stderr.trim();
    match code {
        Some(127 | 9009) => format!(
            "claudemon is not installed on the host, or not on its PATH; install it there \
             or set `command` for this source ({stderr})"
        ),
        Some(255) if !stderr.is_empty() => format!("ssh failed: {stderr}"),
        Some(255) => "ssh failed to connect".to_owned(),
        _ if !stderr.is_empty() => format!("the stream ended: {stderr}"),
        Some(code) => format!("the stream ended (exit code {code})"),
        None => "the stream ended".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::{Target, explain, ssh_args};
    use crate::sources::Query;
    use std::time::Duration;

    fn query() -> Query {
        Query {
            window: Duration::from_secs(300),
            interval: Duration::from_secs(2),
            days: 30,
            all: false,
        }
    }

    #[test]
    fn hosts_that_look_like_options_are_refused() -> anyhow::Result<()> {
        assert!(
            Target::new("-oProxyCommand=evil", None).is_err(),
            "leading dash"
        );
        assert!(Target::new("dev box", None).is_err(), "whitespace");
        assert!(Target::new("", None).is_err(), "empty");
        let target = Target::new(" me@devbox ", None)?;
        assert_eq!(target.host, "me@devbox", "trimmed");
        assert_eq!(target.command, "claudemon", "default command");
        assert_eq!(target.name(), "ssh:me@devbox", "display name");
        Ok(())
    }

    #[test]
    fn the_remote_command_carries_the_settings() -> anyhow::Result<()> {
        let target = Target::new("devbox", Some("~/.cargo/bin/claudemon"))?;
        let args = ssh_args(&target, &query()).join(" ");
        assert!(args.contains("BatchMode=yes"), "never prompts: {args}");
        assert!(
            args.ends_with(
                "-- devbox ~/.cargo/bin/claudemon --stream --interval 2 --window 300s --days 30"
            ),
            "host after --, then the command: {args}"
        );
        Ok(())
    }

    #[test]
    fn failures_are_explained() -> anyhow::Result<()> {
        assert!(
            explain(Some(127), "bash: claudemon: command not found").contains("not installed"),
            "127"
        );
        assert!(
            explain(Some(255), "Could not resolve hostname x").contains("Could not resolve"),
            "255"
        );
        assert_eq!(
            explain(Some(1), ""),
            "the stream ended (exit code 1)",
            "plain exit"
        );
        Ok(())
    }
}
