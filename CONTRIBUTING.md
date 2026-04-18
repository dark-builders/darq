# Contributing to darq

Thanks for considering a contribution. darq is research-grade software at v0.1 — gaps are real, and PRs that close them are welcome.

## Quick start

```bash
git clone https://github.com/dark-builders/darq.git
cd darq
cargo build
cargo test
```

The full developer guide lives in [`CLAUDE.md`](./CLAUDE.md) — it covers the daemon model, workflow chain, SAT engine, and architecture conventions.

## Before you open a PR

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

CI runs the same. PRs that don't pass these locally won't land.

## What we welcome

- **Bug fixes** — file an issue first if behavior is unclear; otherwise just send the PR.
- **New ACP backends** — currently opencode is the only built-in. Wiring `claude`, `codex`, `gemini` is straightforward via [acpx](https://github.com/openclaw/acpx) — PRs welcome.
- **Persona templates** — SAT personas are configurable per project type. New presets (web app, REST API, library) are valuable.
- **Workflow extensions** — `WORKFLOW.md` discovery exists; surface a new station.

## What we'd push back on

- **Cosmetic refactors** without a behavioral motivation.
- **Adding configuration knobs** for hypothetical edge cases. Defaults that work for the common case beat options nobody touches.
- **Large unsolicited changes** — open an issue first to align on direction.

## License

By contributing, you agree your contributions are licensed under MIT matching the project license.
