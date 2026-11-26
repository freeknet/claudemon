<div align="center">

# Claudemon

**Terminal monitor for which Claude Code sessions are burning tokens**

[![CI](https://github.com/lnorton89/claudemon/actions/workflows/ci.yml/badge.svg)](https://github.com/lnorton89/claudemon/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![MSRV](https://img.shields.io/badge/rust-1.98%2B-orange.svg)](Cargo.toml)

</div>

Claudemon tails Claude Code's session transcripts and shows, live, which
sessions are using the most tokens, what that is costing, how full each
context window is, and what each session is doing. It is for anyone running
several Claude Code sessions at once who wants to know which one to throttle
back before a rate limit or a bill says so.

It reads only local files (`~/.claude/projects/**.jsonl` and the
`~/.claude/sessions/*.json` sidecars); nothing leaves your machine.

## Quick start

```bash
cargo install --path .           # puts `claudemon` on your PATH
claudemon                        # the dashboard
claudemon --once                 # one plain-text snapshot
claudemon --json                 # one JSON snapshot, for scripts and status bars
```

The first run indexes every transcript (seconds to a minute, depending on
history) and caches the result; later runs read only what was appended.

## What it shows

Four views, switched with <kbd>Tab</kbd> or <kbd>1</kbd>–<kbd>4</kbd>:

| View | Rows | Detail pane |
|---|---|---|
| **Sessions** | every live or recently active session: load/min with a budget gauge, $/hour, 5-hour and today's load, context fill, model, 20-minute trend | rates, periods, lifetime tokens and cost, context and budget gauges, last prompt, most-used tools, working directory, resume command |
| **Projects** | sessions grouped by working directory | the project's sessions, busiest first |
| **Models** | usage per model across all sessions, with each model's share of this month's spend | list prices, context window, usage per period |
| **History** | one row per day with a bar chart | the selected day, calendar totals, a 30-day chart |

Above the table, KPI tiles show live sessions, total load, spend per hour,
today, this month, and how many sessions are over budget.

### Keys

| Key | Does |
|---|---|
| <kbd>Tab</kbd> / <kbd>Shift</kbd>+<kbd>Tab</kbd>, <kbd>1</kbd>–<kbd>4</kbd> | switch view |
| <kbd>↑</kbd><kbd>↓</kbd> / <kbd>j</kbd><kbd>k</kbd>, <kbd>PgUp</kbd><kbd>PgDn</kbd>, <kbd>g</kbd>/<kbd>G</kbd> | move |
| <kbd>/</kbd> | filter by name, project, model, id or state |
| <kbd>s</kbd> / <kbd>S</kbd> | cycle sort key / reverse it |
| <kbd>c</kbd> | copy `claude --resume <id>` for the selected session |
| <kbd>o</kbd> | open the session's working directory |
| <kbd>a</kbd> | include sessions that ended long ago |
| <kbd>+</kbd> / <kbd>-</kbd> | raise / lower the budget |
| <kbd>b</kbd> | ring the bell when a session crosses the budget |
| <kbd>[</kbd> / <kbd>]</kbd> | resize the detail pane |
| <kbd>p</kbd> / <kbd>r</kbd> | pause / refresh now |
| <kbd>?</kbd> | help |
| <kbd>q</kbd>, <kbd>Esc</kbd> | quit (<kbd>Esc</kbd> first closes help or clears the filter) |

The mouse works too: click a tab or a row, scroll with the wheel.

## What the numbers mean

**Load** is cost-weighted tokens: input 1x, cache-write 1.25x, cache-read
0.1x, output 5x. A cache-heavy agent session and an output-heavy one land on
the same scale, and the **budget** (default 200k/min) is compared against
load per minute over the rolling window (default 5 minutes). Load does not
change when prices do, so a budget keeps its meaning.

**Dollars** are estimates at API list prices for each request's model, with
1-hour cache writes at 2x input and fast mode at 2x. On a subscription plan
they show what the same work would cost on the API. Unknown models count as
$0.

Daily, weekly and monthly figures use local calendar days (weeks start on
Monday).

## Configuration

Every setting has a flag, and can also live in a config file
(`%APPDATA%\claudemon\config.toml` on Windows, `~/.config/claudemon/config.toml`
elsewhere). Flags win over the file. Write a commented starting point with:

```bash
claudemon --init-config
```

| Flag | Config key | Default |
|---|---|---|
| `--window <DURATION>` | `window` | `5m` |
| `--budget <LOAD>` | `budget` | `200000` |
| `--interval <SECS>` | `interval` | `1` |
| `--claude-dir <DIR>` | `claude_dir` | `$CLAUDE_CONFIG_DIR` or `~/.claude` |
| `--all` | `all` | off |
| `--bell` | `bell` | off |
| | `detail_rows` | `12` |
| `--days <N>` | | `30` |
| `--no-cache` | | reindex every run |
| `--config <FILE>` | | the path above |

## Development

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
cargo deny check                                         # licences, advisories, sources
```

All of these are clean on `main` and enforced by CI
(`.github/workflows/ci.yml`). A warning is a build failure there.
See [`CONTRIBUTING.md`](CONTRIBUTING.md) for the rest.

## Documentation

- [`CONTRIBUTING.md`](CONTRIBUTING.md): how to build, test, and what the build enforces
- [`CLAUDE.md`](CLAUDE.md): the rules this codebase enforces, for people and agents
- [`CHANGELOG.md`](CHANGELOG.md): what changed, release by release
- [`SECURITY.md`](SECURITY.md): how to report a vulnerability privately

## Licence

MIT. See [`LICENSE`](LICENSE).

---

<sub>Scaffolded with [create-rust-app](https://github.com/freeknet/create-rust-app).</sub>
