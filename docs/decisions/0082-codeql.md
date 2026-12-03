# 0082 — CodeQL for the engine

## Context

The engine had no static analysis beyond Clippy and `cargo deny`.
CodeQL's default setup was off, and no workflow ran CodeQL, so its Rust
queries (and those for the workflows, the Python helpers and the
Homebrew formula) never saw this code. The Apple app's repository scans
its own Swift, but it builds the engine from this repository and does
not scan it.

## Decision

- `.github/workflows/codeql.yml` runs CodeQL for `actions`, `python`,
  `ruby` and `rust`, each with build mode `none`, on GitHub-hosted
  Ubuntu: on every pull request and push to `main`, weekly, and by hand.
- The workflow is in the repository rather than default setup, so the
  languages, triggers and pinned action versions are reviewed like any
  other change. Actions are pinned to full commit SHAs, and only the
  analysis job may write security events.

## Consequences

- Rust findings show up on pull requests and in code scanning.
- A new language in the repository needs adding to the matrix.
- Default setup must stay off: GitHub refuses advanced-setup uploads
  while it is on.
