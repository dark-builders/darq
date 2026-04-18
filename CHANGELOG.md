# Changelog

All notable changes to darq are documented here.
The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.0] — 2026-04-18

Initial public release. Published to [crates.io](https://crates.io/crates/darq).

### Added
- 7-step workflow chain: PlanIssue → ImplementIssue → ReviewPr → FixReview → MergePr → SatVerify → LearnUpdate.
- Daemon architecture with Unix-socket IPC and event broadcaster.
- ACP-compatible agent runner (default backend: opencode).
- SAT engine with junior / senior / maintainer personas and blended-score gating.
- Learning store: `ruvector` + `sona_engine` for pattern extraction and retrieval.
- Alien-living TUI with chain topology, agent oscilloscope (three-state: idle / thinking / producing), persona dials, event waterfall, and shift-complete card.
- `darq tui --replay <jsonl>` mode — replay captured event streams through the live TUI.
- Public-ready scaffolding: MIT license, workspace metadata, CI (fmt + clippy + build + test), CONTRIBUTING, SECURITY.

[Unreleased]: https://github.com/dark-builders/darq/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/dark-builders/darq/releases/tag/v0.1.0
