# Changelog

All notable changes to Claudemon, newest first.

Entries follow the conventional-commit subjects in the git history
(`feat:` under Added, `fix:` under Fixed, and so on). See `CONTRIBUTING.md`.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and the project follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- `claudemon --memory`: the memory held by the Claude desktop app's
  processes and by each Claude Code session's process, matched to its
  session by name, status and idle time (`--json` for JSON).
- `claudemon --memory-watch DURATION`: samples that memory on an interval
  and reports which processes grew steadily and what was given back;
  `--memory-log FILE` keeps every sample as CSV.
- `claudemon --kill-idle DURATION`: ends the processes of Claude Code
  sessions idle for that long (never busy or waiting ones), freeing what
  they hold. It only lists them unless `--yes` is given.
- Durations accept a `d` suffix (`--kill-idle 1d`).

## [0.3.0] - 2026-11-28

### Added

- Sessions from other machines: running WSL distributions (`--wsl`, or
  `[[source]] wsl = "auto"`) and SSH hosts (`--ssh HOST`, or
  `[[source]] ssh = "HOST"`), merged into every view and total and tagged
  with where they run.
- A Sources view (`5`) with each source's state, figures and last error.
- `claudemon --stream`: one JSON frame per refresh, which SSH sources read.
- Linux release builds for x86_64 and aarch64, for SSH hosts.

### Fixed

- Sessions working in a Claude Code worktree are named after the repository,
  not the worktree directory.

## [0.2.0] - 2026-11-27

### Added

- Models and History views alongside Sessions and Projects, with tabs you can
  click or reach with 1–4.
- KPI tiles: live sessions, total load, spend per hour, today, this month,
  and sessions over budget.
- Per-request cost estimates from each model's list price, including 1-hour
  cache writes and fast mode; $/hour, today and lifetime spend per session.
- Context window fill per session, against the model's real window (1M or
  200K).
- Detail pane: the session's last prompt, its most-used tools, how long it
  has been in its current state, Claude Code version, and its resume command.
- Filter (`/`), reversible sort with more keys (`s`, `S`), page and mouse
  navigation, a help overlay (`?`).
- Copy `claude --resume <id>` (`c`) and open the session's folder (`o`).
- A budget alert: a message, and optionally the terminal bell (`b`, `--bell`),
  when a session crosses the budget.
- Optional config file (`--init-config`, `--config`), and `--days`.
- `--json` now includes per-model and per-day totals with estimated cost.

### Fixed

- Subagent usage is counted. Claude Code writes each subagent's transcript
  separately, and those tokens (about 40% of the total in practice) were
  missing from every rate, period and dollar figure.
- Projects are named after the working directory's last component on every
  platform, including Windows paths read on Linux.

### Changed

- The project now follows the create-rust-app house style: edition 2024, a
  library crate with a thin binary, strict lints, header banners checked by a
  test, a pinned toolchain, cargo-deny, and CI.
- Dates and times use `jiff` instead of the unmaintained `chrono`
  (RUSTSEC-2026-0543); ratatui 0.30 drops the unmaintained `paste`.
- The selection follows its session across refreshes instead of its row
  number.
- The parse cache format is version 3; older caches are reindexed once.

[Unreleased]: https://github.com/freeknet/claudemon/compare/v0.3.0...HEAD
[0.3.0]: https://github.com/freeknet/claudemon/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/freeknet/claudemon/releases/tag/v0.2.0
