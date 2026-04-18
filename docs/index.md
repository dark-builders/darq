# darq Documentation

## Start here

- **[Project Overview](./project-overview.md)** — what darq is, architecture, tech stack
- **[Architecture](./architecture.md)** — daemon, IPC, workflow chain, SAT, learning store
- **[Development Guide](./development-guide.md)** — build, test, debug, contribute

## Install

```bash
cargo install darq
```

Requires an [ACP-compatible](https://agentclientprotocol.com) coding agent on your `PATH` (default: [opencode](https://opencode.ai)).

## Quick start

```bash
# Initialize darq for a project (writes darq.yaml)
darq init

# Validate the setup (binary, daemon socket, agent reachability)
darq check

# Start the daemon
darq daemon start

# Run a full pipeline on a GitHub issue
darq run issue 42 --full

# Watch live in the TUI
darq tui

# Replay a captured event stream through the TUI
darq tui --replay path/to/capture.jsonl --speed 4
```

## Commands at a glance

| Command | What it does |
|---|---|
| `darq init` | Scaffold `darq.yaml` config in the current project |
| `darq check` | Pre-flight: daemon up, agent on PATH, GitHub auth |
| `darq daemon start` | Launch background daemon (Unix socket at `~/.darq/daemon.sock`) |
| `darq daemon stop` | Stop the daemon |
| `darq status` | Daemon status + run counts |
| `darq stats` | Learning analytics, pattern effectiveness, SAT averages |
| `darq tui` | Live TUI dashboard (subscribes to daemon events) |
| `darq tui --replay <path>` | Replay a captured JSONL event stream |
| `darq run issue <N> --full` | Run the full 7-step chain on issue `N` |
| `darq run list` | List recent runs |
| `darq run show <id>` | Show full state of a run |
| `darq run approve <id>` | Approve a run that's awaiting an approval gate |
| `darq run cancel <id>` | Cancel a running run |
| `darq sat run --target <path>` | Run SAT against a project workspace |
| `darq milestone sweep` | Process all open issues in a milestone |

For full flag reference: `darq <command> --help`.

## Configuration

`darq.yaml` at the project root. Key sections: `project`, `pipeline`, `database`, `ruvector`, `sona`, `agent`, `learning`. See [`development-guide.md`](./development-guide.md) for details.

## Repository

[github.com/dark-builders/darq](https://github.com/dark-builders/darq) · [crates.io/crates/darq](https://crates.io/crates/darq) · [darq.sh](https://darq.sh)
