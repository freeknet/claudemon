<div align="center">

# Claudemon

**Terminal monitor for which Claude Code sessions are burning tokens**

[![CI](https://github.com/freeknet/claudemon/actions/workflows/ci.yml/badge.svg)](https://github.com/freeknet/claudemon/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![MSRV](https://img.shields.io/badge/rust-1.98%2B-orange.svg)](Cargo.toml)

</div>

Claudemon tails Claude Code's session transcripts and shows, live, which
sessions are using the most tokens, what that is costing, how full each
context window is, and what each session is doing. It is for anyone running
several Claude Code sessions at once who wants to know which one to throttle
back before a rate limit or a bill says so.

It reads Claude Code's local files (`~/.claude/projects/**.jsonl`, each
session's subagent transcripts, and the `~/.claude/sessions/*.json`
sidecars) and, signed in as Claude Code is, the sessions on your
[claude.ai account](#remote-control-and-cloud-sessions): Remote Control
sessions on other machines, and cloud sessions. `--no-claude-ai` keeps it to
local files, with nothing sent anywhere. It can also read
[WSL distributions and other machines over SSH](#more-machines-wsl-and-ssh).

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

Five views, switched with <kbd>Tab</kbd> or <kbd>1</kbd>–<kbd>5</kbd>:

| View | Rows | Detail pane |
|---|---|---|
| **Sessions** | every live or recently active session: load/min with a budget gauge, $/hour, 5-hour and today's load, context fill, model, 20-minute trend | rates, periods, lifetime tokens and cost, context and budget gauges, last prompt, most-used tools, working directory, resume command |
| **Projects** | sessions grouped by working directory | the project's sessions, busiest first |
| **Models** | usage per model across all sessions, with each model's share of this month's spend | list prices, context window, usage per period |
| **History** | one row per day with a bar chart | the selected day, calendar totals, a 30-day chart |
| **Sources** | this machine, each WSL distribution and SSH host, and claude.ai, with its state | where it reads from, its last error, its figures |

Above the table, KPI tiles show live sessions, total load, spend per hour,
today, this month, and how many sessions are over budget.

### Keys

| Key | Does |
|---|---|
| <kbd>Tab</kbd> / <kbd>Shift</kbd>+<kbd>Tab</kbd>, <kbd>1</kbd>–<kbd>5</kbd> | switch view |
| <kbd>↑</kbd><kbd>↓</kbd> / <kbd>j</kbd><kbd>k</kbd>, <kbd>PgUp</kbd><kbd>PgDn</kbd>, <kbd>g</kbd>/<kbd>G</kbd> | move |
| <kbd>/</kbd> | filter by name, project, model, id or state |
| <kbd>s</kbd> / <kbd>S</kbd> | cycle sort key / reverse it |
| <kbd>c</kbd> | copy `claude --resume <id>` for the selected session (its claude.ai link, for a claude.ai session) |
| <kbd>o</kbd> | open the session's working directory |
| <kbd>a</kbd> | include sessions that ended long ago |
| <kbd>+</kbd> / <kbd>-</kbd> | raise / lower the budget |
| <kbd>b</kbd> | ring the bell when a session crosses the budget |
| <kbd>[</kbd> / <kbd>]</kbd> | resize the detail pane |
| <kbd>p</kbd> / <kbd>r</kbd> | pause / refresh now |
| <kbd>?</kbd> | help |
| <kbd>q</kbd>, <kbd>Esc</kbd> | quit (<kbd>Esc</kbd> first closes help or clears the filter) |

The mouse works too: click a tab or a row, scroll with the wheel.

## More machines: WSL and SSH

Sessions running elsewhere can be shown alongside this machine's, each
tagged with where it runs (a SOURCE column appears once there is more than
one source), and summed into every total.

**WSL.** `claudemon --wsl`, or `[[source]] wsl = "auto"` in the config,
reads the Claude Code directory of every *running* WSL distribution through
`\\wsl.localhost`, with nothing installed inside WSL. Stopped distributions
are left alone rather than booted. `wsl = "Debian"` reads just that one.

**SSH.** `claudemon --ssh devbox`, or a `[[source]] ssh = "devbox"` table,
runs `claudemon --stream` on that host over your normal `ssh` (so
`~/.ssh/config` aliases, keys and the agent apply) and merges what it
reports. The host does its own reading and caching; only a small JSON frame
per refresh crosses the network.

- Install claudemon on the host: Linux builds for x86_64 and aarch64 are on
  the [releases page](https://github.com/freeknet/claudemon/releases), or
  `cargo install --git https://github.com/freeknet/claudemon`.
- Key or agent authentication must already work: claudemon runs ssh with
  `BatchMode=yes` and never answers a password prompt.
- If claudemon is not on the host's `PATH`, set `command` in the source.
- A dropped connection retries on its own (2 s, doubling to a minute). The
  Sources view shows each host's state and its last error in plain words.
- `CLAUDEMON_SSH` names a different ssh client to run.

```toml
[[source]]
wsl = "auto"

[[source]]
ssh = "devbox"                       # any ssh destination
command = "~/.cargo/bin/claudemon"   # optional
```

## Remote Control and cloud sessions

Every session on your claude.ai account is shown too, as the `claude.ai`
source: Remote Control sessions running on other machines, and cloud
sessions started from claude.ai/code, the desktop app or a phone. They get
the same live status, rates, spend, context and history as local ones; the
detail pane's entrypoint says `cloud` or `remote-control (<machine>)`, and
<kbd>c</kbd> copies the session's claude.ai link.

- It uses the claude.ai sign-in Claude Code already has
  (`~/.claude/.credentials.json`, or the login keychain on macOS). claudemon
  only reads it: it never refreshes or stores the token, so if the sign-in
  expires, opening Claude Code renews it.
- Requests go to `api.anthropic.com` through the system `curl`
  (`CLAUDEMON_CURL` names another). The token is passed on curl's standard
  input, never on its command line.
- This is the interface Claude Code itself uses. Anthropic does not document
  it for other programs, so it may change; the Sources view says so in plain
  words if it stops working.
- Sessions are mirrored to the claudemon cache directory, keeping only what
  is shown (response usage, model, tool names, typed prompts), so later runs
  fetch only what is new. The first run downloads every session updated in
  the last `--days` (30 by default) and can take several minutes; the
  dashboard is usable meanwhile, and the Sources view shows progress.
- Sessions another source already reads are not counted twice. A Remote
  Control session is tagged with the machine running it, and is left to this
  machine's, a WSL distribution's or an SSH host's source when it matches
  one (an SSH host needs this claudemon version to report its tag). An
  untagged one is matched to a local transcript by its first response.
- `--no-claude-ai`, or `claude_ai = false` in the config, turns it off.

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
| `--wsl` | `[[source]] wsl = "auto"` | off |
| `--ssh <HOST>` (repeatable) | `[[source]] ssh = "HOST"` | none |
| `--no-claude-ai` | `claude_ai` | on |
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
