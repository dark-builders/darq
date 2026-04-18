# Changelog

All notable changes to darq are documented here.
The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Public-ready repo scaffolding: MIT license, workspace.package metadata, CI, issue/PR templates, CONTRIBUTING, SECURITY.
- `darq tui --replay <jsonl>` mode — replay captured event streams through the live TUI.
- Agent oscilloscope panel — three-state visualization (idle / thinking / producing) of agent activity as a live decay-trace.

### Changed
- Workspace crates inherit version, license, repository, and rust-version from `[workspace.package]`.
- README rewritten for public consumption — install → run → what-it-does flow.

## [0.1.0] — 2026-04-18

### Added
- 7-step workflow chain: PlanIssue → ImplementIssue → ReviewPr → FixReview → MergePr → SatVerify → LearnUpdate.
- Daemon architecture with Unix-socket IPC and event broadcaster.
- ACP-compatible agent runner (default backend: opencode).
- SAT engine with junior / senior / maintainer personas and blended-score gating.
- Learning store: `ruvector` + `sona_engine` for pattern extraction and retrieval.
- Alien-living TUI with chain topology, agent oscilloscope, persona dials, event waterfall, and shift-complete card.

[Unreleased]: https://github.com/dark-builders/darq/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/dark-builders/darq/releases/tag/v0.1.0
