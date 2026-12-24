# 0096 — A release is the merge that adds its version

Date: 2026-12-24
Status: accepted

## Context

Releases were tagged and published by hand, after the version bump had
merged. The tag could land on another commit than the one CI passed on,
the notes were written a second time (three of five releases only said
"See CHANGELOG.md"), and a merged version waited for somebody with the
right to tag.

## Decision

- `.github/workflows/release.yml` runs when CI has passed on a push to
  `main`. If the newest version in `CHANGELOG.md` has no tag, it creates
  the tag and the GitHub release on the commit CI tested, with that
  section as the notes. Any other push changes nothing.
- Only the commit that added the version is published. A later commit
  whose CI finishes first fails the run instead, because the notes do not
  list its changes. If the version's own CI run failed or was dropped, it
  is run again.
- Versions are ordered as SemVer orders them, so 0.4.0 follows
  0.4.0-beta.1. A version that is not newer than every tag, or a heading
  that is not a version, fails the run.
- A version is added in a pull request of its own, so merging it is the
  approval, and no other merge publishes a version by surprise. Until
  then, entries stay under "Unreleased".
- Nobody tags or publishes by hand. A mistake is fixed by the next
  version, because a published tag never moves.
- The workflow has no secret. One job may write to the repository, with
  the token GitHub gives each run, and it acts only for a push to this
  repository's own `main`, never for a fork.
- `scripts/check.sh` fails when the changelog's newest version is not the
  one in the workspace, the desktop app, and the Arch packages, or when a
  heading in the changelog is not a version.

## Consequences

- The Homebrew formula names the tag's commit, which exists only after
  the release, so it moves in a pull request afterwards, as before.
- The Debian packages are still published from a Packaging run of the
  tagged commit (decision 0074).
- A release waits for CI, and not for the Desktop and Packaging
  workflows. They run on the pull request, so it merges only when those
  have passed too.
