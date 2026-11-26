# Changelog

All notable changes to Claudemon, newest first.

Entries follow the conventional-commit subjects in the git history
(`feat:` under Added, `fix:` under Fixed, and so on). See `CONTRIBUTING.md`.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and the project follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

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

### Changed

- The project now follows the create-rust-app house style: edition 2024, a
  library crate with a thin binary, strict lints, header banners checked by a
  test, a pinned toolchain, cargo-deny, and CI.
- Dates and times use `jiff` instead of the unmaintained `chrono`
  (RUSTSEC-2026-0543); ratatui 0.30 drops the unmaintained `paste`.
- The selection follows its session across refreshes instead of its row
  number.
- The parse cache format is version 3; older caches are reindexed once.
