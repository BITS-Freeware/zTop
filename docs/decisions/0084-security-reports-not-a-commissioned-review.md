# 0084 — Security reports, not a commissioned review

Date: 2026-12-08
Status: accepted

## Context

The roadmap and `STATUS.md` listed "the outside security review" as the
next step after the third review. zTop has had three whole-tree reviews,
with every finding fixed (decisions 0060 to 0064, 0068 to 0073, 0078 and
0079), and CodeQL on every change (decision 0082). Agents listen on the
network, so an outside look is still worth having. The question was who provides it.

`SECURITY.md` still listed 0.1.x as the supported version after 0.2.0.

## Decision

- The maintainer chose not to commission a paid outside review now.
  Outside review comes through the disclosure policy: GitHub's private
  vulnerability reporting on this repository, which is turned on.
- `SECURITY.md` supports 0.2.x and no longer 0.1.x, says the apps take
  reports here too (their repository is private), and states plainly
  that no commissioned review has been done.
- Reports are fixed with a regression test first, as every finding was,
  and credited in the changelog when the reporter wants that.

## Consequences

- "The outside security review" leaves the next step in `STATUS.md`.
- No dedicated human review is planned unless a report or a later
  decision brings one. A later decision can
  still commission a review, for example before 1.0.
