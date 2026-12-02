// ============================================================================
// Module:       claudemon (library crate root)
// Description:  The command line, settings resolution, and the event loop
//               that ties the store, the app state and the screen together.
//
// Dependencies: clap (derive) for the command line, anyhow for errors,
//               ratatui + crossterm for the terminal
// ============================================================================

//! Claudemon: a terminal monitor for which Claude Code sessions are burning
//! tokens.
//!
//! The crate is split so that each part can be tested without the others:
//!
//! - `store` follows Claude Code's transcripts incrementally and answers
//!   questions about them as plain values (`snapshot`).
//! - `app` is the UI state and every way it can change. A key press arrives
//!   as an `Action`; side effects leave as a `Command`.
//! - `ui` draws one frame from the state and never mutates it.
//! - `event` and `terminal` own the terminal: input, raw mode, teardown.
//! - `report` prints the same data without a UI, as text or JSON.
//! - `memory` measures the memory Claude's own processes hold.
//!
//! [`run`] wires them into the loop: draw, wait for an event, update, and
//! re-read the transcripts once per refresh interval.

mod app;
mod config;
mod desktop;
mod event;
mod format;
mod logging;
mod memory;
mod pricing;
mod report;
mod snapshot;
mod sources;
mod store;
mod terminal;
mod ui;

use std::io::IsTerminal as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use ratatui::layout::Rect;

use app::{Action, App, Command, Mode, Settings};
use sources::{Query, Sources, Target, WslFilter};
use store::Store;

/// How often the loop wakes when nothing happens: often enough for the
/// clock and a responsive refresh, rarely enough to cost nothing.
const TICK: Duration = Duration::from_millis(250);

/// Shown after `--help`: what the numbers mean.
const EXPLANATION: &str = "Load is cost-weighted tokens: input 1x, cache-write 1.25x, \
cache-read 0.1x, output 5x, so a cache-heavy agent session and an output-heavy one are \
measured on the same scale. The budget is compared against load per minute over the \
rolling window. Dollar figures are estimates at API list prices for each model. Daily, \
weekly and monthly totals use local calendar days. The first run indexes every transcript \
and caches the parse state; later runs read only new bytes.

Settings can also live in a config file (see --init-config); flags win over it.";

/// The command line.
///
/// `about` comes from the `description` in `Cargo.toml`, so `--help` and
/// the crate metadata cannot drift apart.
#[derive(clap::Parser, Debug)]
#[command(
    name = "claudemon",
    version,
    about,
    long_about = "Tails Claude Code's session transcripts and shows each session's \
                  cost-weighted token load, rolling rate, estimated spend, context size and \
                  live status, so you can tell when a session needs to be throttled back.",
    after_long_help = EXPLANATION
)]
struct Cli {
    /// Rolling window for the load rate (e.g. 300, 5m, 1h) [default: 5m]
    #[arg(long, value_name = "DURATION", value_parser = format::parse_duration)]
    window: Option<Duration>,

    /// Load per minute above which a session is flagged [default: 200000]
    #[arg(long, alias = "threshold", value_name = "LOAD")]
    budget: Option<f64>,

    /// Seconds between data refreshes [default: 1]
    #[arg(long, value_name = "SECS")]
    interval: Option<f64>,

    /// Claude Code config directory [default: $CLAUDE_CONFIG_DIR or ~/.claude]
    #[arg(long, value_name = "DIR")]
    claude_dir: Option<PathBuf>,

    /// Include sessions that ended long ago
    #[arg(long)]
    all: bool,

    /// Ring the terminal bell when a session crosses the budget
    #[arg(long)]
    bell: bool,

    /// Days of history to show and report
    #[arg(
        long,
        value_name = "N",
        default_value_t = 30,
        value_parser = clap::value_parser!(u16).range(1..=366),
    )]
    days: u16,

    /// Print one snapshot as plain text instead of opening the TUI
    #[arg(long)]
    once: bool,

    /// Print one snapshot as JSON
    #[arg(long, conflicts_with = "once")]
    json: bool,

    /// Ignore the parse cache and reindex every transcript
    #[arg(long)]
    no_cache: bool,

    /// Disable colour in plain output (also: NO_COLOR)
    #[arg(long)]
    no_color: bool,

    /// Config file to read [default: the platform config directory]
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,

    /// Write a commented config file to the config path and exit
    #[arg(long)]
    init_config: bool,

    /// Also read a remote machine's sessions over ssh (repeatable; the host
    /// needs claudemon installed)
    #[arg(long, value_name = "HOST")]
    ssh: Vec<String>,

    /// Also read the sessions in running WSL distributions (Windows)
    #[arg(long)]
    wsl: bool,

    /// Print one JSON snapshot per line, every interval, until stdout
    /// closes. This is what an SSH source runs on the remote host.
    #[arg(long, conflicts_with_all = ["once", "json"])]
    stream: bool,

    /// Show how much memory the Claude desktop app and each Claude Code
    /// session hold, and exit (with --json, as JSON)
    #[arg(long, conflicts_with_all = ["once", "stream"])]
    memory: bool,

    /// Sample Claude's memory for DURATION (e.g. 30m, 2h), every --interval
    /// seconds (10 here unless given), then report what grew and what was
    /// given back
    #[arg(
        long,
        value_name = "DURATION",
        value_parser = format::parse_duration,
        conflicts_with_all = ["once", "json", "stream", "memory"],
    )]
    memory_watch: Option<Duration>,

    /// With --memory-watch: append every sample to this CSV file
    #[arg(long, value_name = "FILE", requires = "memory_watch")]
    memory_log: Option<PathBuf>,

    /// End the processes of Claude Code sessions idle for DURATION or more
    /// (e.g. 1d, 12h). Busy and waiting sessions are never touched. Lists
    /// them only, unless --yes is given
    #[arg(
        long,
        value_name = "DURATION",
        value_parser = format::parse_duration,
        conflicts_with_all = ["once", "json", "stream", "memory", "memory_watch"],
    )]
    kill_idle: Option<Duration>,

    /// With --kill-idle: really end the processes
    #[arg(long, requires = "kill_idle")]
    yes: bool,
}

/// Everything resolved from flags, the config file and defaults.
#[derive(Clone, Debug)]
struct Resolved {
    settings: Settings,
    interval: Duration,
    claude_dir: PathBuf,
    days: usize,
    wsl: Option<WslFilter>,
    targets: Vec<Target>,
}

impl Resolved {
    /// What every source is asked for.
    fn query(&self) -> Query {
        Query {
            window: self.settings.window,
            interval: self.interval,
            days: self.days,
            all: self.settings.all,
        }
    }
}

/// The WSL filter and SSH targets from `--wsl`, `--ssh` and `[[source]]`.
fn resolve_sources(
    cli: &Cli,
    file: &config::Config,
) -> anyhow::Result<(Option<WslFilter>, Vec<Target>)> {
    let mut all_distros = cli.wsl;
    let mut distros: Vec<String> = Vec::new();
    let mut targets: Vec<Target> = Vec::new();
    for host in &cli.ssh {
        targets.push(Target::new(host, None)?);
    }
    for (index, source) in file.sources.iter().enumerate() {
        let number = index + 1;
        match (&source.wsl, &source.ssh) {
            (Some(wsl), None) => {
                if source.command.is_some() {
                    anyhow::bail!("config [[source]] #{number}: `command` applies only to ssh");
                }
                let wsl = wsl.trim();
                if wsl.eq_ignore_ascii_case("auto") || wsl.eq_ignore_ascii_case("all") {
                    all_distros = true;
                } else if !wsl.is_empty() {
                    distros.push(wsl.to_owned());
                }
            }
            (None, Some(host)) => {
                let target = Target::new(host, source.command.as_deref())
                    .map_err(|error| anyhow::anyhow!("config [[source]] #{number}: {error}"))?;
                targets.push(target);
            }
            (Some(_), Some(_)) | (None, None) => {
                anyhow::bail!("config [[source]] #{number} needs exactly one of `wsl` or `ssh`");
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    targets.retain(|target| seen.insert(target.host.clone()));
    let wsl = if all_distros {
        Some(WslFilter::All)
    } else if distros.is_empty() {
        None
    } else {
        Some(WslFilter::Only(distros))
    };
    Ok((wsl, targets))
}

/// Merges flags over the config file over the defaults.
fn resolve(cli: &Cli, file: &config::Config) -> anyhow::Result<Resolved> {
    let window = match cli.window {
        Some(window) => window,
        None => file.window()?.unwrap_or(Duration::from_secs(300)),
    };
    let budget = cli.budget.or(file.budget).unwrap_or(200_000.0);
    if !budget.is_finite() || budget <= 0.0 {
        anyhow::bail!("the budget must be a positive number, not {budget}");
    }
    let interval = cli.interval.or(file.interval).unwrap_or(1.0);
    if !interval.is_finite() {
        anyhow::bail!("the interval must be a number of seconds, not {interval}");
    }
    let (wsl, targets) = resolve_sources(cli, file)?;
    Ok(Resolved {
        wsl,
        targets,
        settings: Settings {
            window,
            budget,
            all: cli.all || file.all.unwrap_or(false),
            bell: cli.bell || file.bell.unwrap_or(false),
            detail_rows: file.detail_rows.unwrap_or(12),
        },
        interval: Duration::from_secs_f64(interval.clamp(0.2, 3600.0)),
        claude_dir: cli
            .claude_dir
            .clone()
            .or_else(|| file.claude_dir.clone())
            .unwrap_or_else(store::default_config_dir),
        days: usize::from(cli.days),
    })
}

/// Runs claudemon with `args` (program name first, as
/// [`std::env::args_os`] yields them) and returns the exit code.
///
/// # Errors
///
/// Returns an error when the config file is malformed, a report cannot be
/// written, or the terminal cannot be driven. The terminal is restored
/// before any error is returned.
pub fn run<I, T>(args: I) -> anyhow::Result<ExitCode>
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    use clap::Parser as _;
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(error) => {
            // Help and `--version` are "errors" to clap but successes to
            // the user; anything clap refused is a usage error, code 2.
            let _ = error.print();
            return Ok(if error.use_stderr() {
                ExitCode::from(2)
            } else {
                ExitCode::SUCCESS
            });
        }
    };

    let config_path = cli.config.clone().or_else(config::default_path);
    if cli.init_config {
        let path = config_path
            .ok_or_else(|| anyhow::anyhow!("no config directory; pass --config <FILE>"))?;
        config::init(&path)?;
        println!("wrote {}", path.display());
        return Ok(ExitCode::SUCCESS);
    }
    let file = match &config_path {
        Some(path) => config::load(path)?,
        None => config::Config::default(),
    };
    let resolved = resolve(&cli, &file)?;
    if let Some(duration) = cli.memory_watch {
        let interval = cli
            .interval
            .filter(|secs| secs.is_finite())
            .map_or(Duration::from_secs(10), |secs| {
                Duration::from_secs_f64(secs.clamp(1.0, 3600.0))
            });
        let watch = memory::Watch {
            duration,
            interval,
            log: cli.memory_log.clone(),
        };
        memory::watch(&resolved.claude_dir, &watch)?;
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(min_idle) = cli.kill_idle {
        print!(
            "{}",
            memory::kill_idle(&resolved.claude_dir, min_idle, cli.yes)?
        );
        return Ok(ExitCode::SUCCESS);
    }
    if cli.memory {
        let sample = memory::sample(&resolved.claude_dir)?;
        if cli.json {
            println!("{}", memory::json(&sample)?);
        } else {
            print!("{}", memory::plain(&sample));
        }
        return Ok(ExitCode::SUCCESS);
    }
    let cache_path = if cli.no_cache {
        None
    } else {
        store::default_cache_path()
    };
    let local = Store::new(
        resolved.claude_dir.clone(),
        resolved.settings.all,
        cache_path,
    );

    if cli.stream {
        // A remote host's half of an SSH source: this machine only, never
        // its own configured sources, so two hosts cannot loop.
        return stream(local, &resolved);
    }

    let mut sources = Sources::new(
        resolved.query(),
        Some(local),
        resolved.wsl.clone(),
        resolved.targets.clone(),
    );
    let stdout_is_terminal = std::io::stdout().is_terminal();
    if cli.json || cli.once || !stdout_is_terminal {
        sources.refresh();
        sources.save_caches(true);
        if sources.has_remote() {
            sources.wait_for_remotes(Duration::from_secs(20));
        }
        let data = sources.collect();
        let context = report::Context {
            window: resolved.settings.window,
            budget: resolved.settings.budget,
            color: !cli.no_color && std::env::var_os("NO_COLOR").is_none() && stdout_is_terminal,
        };
        if cli.json {
            println!("{}", report::json(&data, context)?);
        } else {
            print!("{}", report::plain(&data, context));
        }
        return Ok(ExitCode::SUCCESS);
    }

    logging::init();
    log::info!("reading {}", resolved.claude_dir.display());
    let outcome = interactive(&mut sources, &resolved);
    sources.save_caches(true);
    outcome.map(|()| ExitCode::SUCCESS)
}

/// `--stream`: one JSON frame per interval on stdout until it closes.
fn stream(mut store: Store, resolved: &Resolved) -> anyhow::Result<ExitCode> {
    use std::io::Write as _;
    let query = resolved.query();
    let mut stdout = std::io::stdout().lock();
    loop {
        store.refresh();
        if let Err(error) = store.save_cache(false) {
            eprintln!("claudemon: could not save the parse cache: {error:#}");
        }
        let frame = sources::encode(&sources::SourceData::from_store(&store, &query))?;
        // The reader going away (ssh closed) is the normal way out.
        if writeln!(stdout, "{frame}")
            .and_then(|()| stdout.flush())
            .is_err()
        {
            break;
        }
        std::thread::sleep(resolved.interval);
    }
    if let Err(error) = store.save_cache(true) {
        eprintln!("claudemon: could not save the parse cache: {error:#}");
    }
    Ok(ExitCode::SUCCESS)
}

/// Re-reads every source and hands the result to the app, announcing any
/// session that has just crossed the budget.
fn refresh(sources: &mut Sources, app: &mut App) {
    sources.refresh();
    sources.save_caches(false);
    let crossed = app.set_data(sources.collect());
    if let Some(first) = crossed.first() {
        let more = match crossed.len() {
            1 => String::new(),
            n => format!(" and {} more", n - 1),
        };
        app.notify(format!("▲ {first}{more} crossed the budget"));
        if app.bell() {
            use std::io::Write as _;
            let mut stdout = std::io::stdout();
            let _ = stdout.write_all(b"\x07").and_then(|()| stdout.flush());
        }
    }
}

/// The TUI: runs until the user quits.
fn interactive(sources: &mut Sources, resolved: &Resolved) -> anyhow::Result<()> {
    // The guard restores the terminal when it drops, so every `?` below
    // leaves the user with a working shell.
    let (_guard, mut terminal) = terminal::enter()?;
    let mut app = App::new(resolved.settings);
    refresh(sources, &mut app);
    let mut last_refresh = Instant::now();
    let mut events = event::Events::new(TICK);

    while app.is_running() {
        let size = terminal.size()?;
        let area = Rect::new(0, 0, size.width, size.height);
        app.set_page(ui::page_rows(area, &app));
        terminal.draw(|frame| ui::draw(frame, &app))?;

        let command = match events.wait()? {
            event::Event::Tick => {
                app.update(Action::Tick);
                if !app.paused() && last_refresh.elapsed() >= resolved.interval {
                    refresh(sources, &mut app);
                    last_refresh = Instant::now();
                }
                None
            }
            event::Event::Key(key) => {
                if app.mode() == Mode::Filter {
                    app.filter_key(key);
                    None
                } else {
                    app::action_for(key).and_then(|action| app.update(action))
                }
            }
            event::Event::Click(x, y) => match ui::hit_test(area, &app, x, y) {
                Some(ui::Hit::Tab(view)) => app.update(Action::Show(view)),
                Some(ui::Hit::Row(index)) => app.update(Action::Select(index)),
                None => None,
            },
            event::Event::Scroll(direction) => app.update(if direction < 0 {
                Action::Up
            } else {
                Action::Down
            }),
            // The next pass through the loop redraws at the new size.
            event::Event::Resize => None,
        };

        match command {
            None => {}
            Some(Command::Refresh) => {
                refresh(sources, &mut app);
                last_refresh = Instant::now();
                app.notify("refreshed");
            }
            Some(Command::IncludeAll(all)) => {
                sources.set_include_all(all);
                refresh(sources, &mut app);
                last_refresh = Instant::now();
            }
            Some(Command::Copy(text)) => {
                if let Err(error) = desktop::copy(&text) {
                    app.notify(format!("could not copy: {error}"));
                }
            }
            Some(Command::Open(path)) => {
                if let Err(error) = desktop::open(&path) {
                    app.notify(format!("could not open {path}: {error}"));
                }
            }
        }
    }
    Ok(())
}

// Test-only guard modules go last: rustfmt sorts adjacent `mod` lines, and
// these must not interleave with the ones above.
#[cfg(test)]
mod header_check;

#[cfg(test)]
mod tests {
    use super::{Cli, resolve};
    use crate::config;
    use clap::Parser as _;
    use std::time::Duration;

    #[test]
    fn flags_win_over_the_config_file() -> anyhow::Result<()> {
        let file = config::parse("window = \"10m\"\nbudget = 50000\nbell = true\n")?;
        let defaults = resolve(&Cli::try_parse_from(["claudemon"])?, &file)?;
        assert_eq!(
            defaults.settings.window,
            Duration::from_secs(600),
            "file window"
        );
        assert!(
            (defaults.settings.budget - 50_000.0).abs() < 1e-9,
            "file budget"
        );
        assert!(defaults.settings.bell, "file bell");

        let cli = Cli::try_parse_from(["claudemon", "--window", "1h", "--budget", "9000"])?;
        let flagged = resolve(&cli, &file)?;
        assert_eq!(
            flagged.settings.window,
            Duration::from_secs(3600),
            "flag window"
        );
        assert!(
            (flagged.settings.budget - 9_000.0).abs() < 1e-9,
            "flag budget"
        );
        Ok(())
    }

    #[test]
    fn sources_come_from_flags_and_config() -> anyhow::Result<()> {
        let file = config::parse(
            "[[source]]\nwsl = \"Debian\"\n[[source]]\nssh = \"devbox\"\ncommand = \"cm\"\n",
        )?;
        let cli = Cli::try_parse_from(["claudemon", "--ssh", "pi", "--ssh", "devbox"])?;
        let resolved = resolve(&cli, &file)?;
        assert_eq!(
            resolved.wsl,
            Some(super::WslFilter::Only(vec!["Debian".to_owned()])),
            "a named distribution"
        );
        let hosts: Vec<&str> = resolved.targets.iter().map(|t| t.host.as_str()).collect();
        assert_eq!(hosts, ["pi", "devbox"], "flags first, duplicates dropped");

        let with_flag = resolve(&Cli::try_parse_from(["claudemon", "--wsl"])?, &file)?;
        assert_eq!(
            with_flag.wsl,
            Some(super::WslFilter::All),
            "--wsl reads every distribution"
        );

        let both = config::parse("[[source]]\nwsl = \"auto\"\nssh = \"x\"\n")?;
        assert!(
            resolve(&Cli::try_parse_from(["claudemon"])?, &both).is_err(),
            "a source must be one kind"
        );
        assert!(
            Cli::try_parse_from(["claudemon", "--stream", "--json"]).is_err(),
            "--stream stands alone"
        );
        Ok(())
    }

    #[test]
    fn nonsense_settings_are_refused() -> anyhow::Result<()> {
        let empty = config::Config::default();
        let cli = Cli::try_parse_from(["claudemon", "--budget=-5"])?;
        assert!(
            resolve(&cli, &empty).is_err(),
            "a negative budget is refused"
        );
        assert!(
            Cli::try_parse_from(["claudemon", "--window", "soon"]).is_err(),
            "a bad window is a usage error"
        );
        assert!(
            Cli::try_parse_from(["claudemon", "--once", "--json"]).is_err(),
            "--once and --json conflict"
        );
        Ok(())
    }
}
