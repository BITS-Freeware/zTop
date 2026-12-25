# 0098 — A signed pacman repository

Date: 2026-12-24
Status: accepted

## Context

Arch users build `ztop-monitor` with makepkg, and nothing tells them
about a new release. The AUR was to do that (decision 0076), but it is
not accepting new accounts. The Packaging workflow already built, linted,
installed, and paired with the package on every push, then deleted it.

## Decision

- zTop gets its own pacman repository, `ztop`, at
  `https://downloads.bristleconeit.com/ztop/arch/$arch`, signed with the
  key that signs the apt repository. Packages and the database are both
  signed, and the instructions require both signatures.
- As with apt (decision 0074), this repository builds and tests the
  package and holds no signing key and no credentials. Publishing happens
  outside it, from a Packaging run's artifact.
- `packaging/arch/check-arch.sh` keeps the package in `dist/arch/`, with a
  `.sha256` beside it, only after every check has passed. The Arch job
  uploads the two files as `ztop-arch-x86_64`.
- Only the Packaging run of a release's tagged commit is published. The
  Arch version has no build number, unlike the `.deb`, so a build of
  `main` between releases carries the last release's version with later
  code in it, and a published package is never replaced.
- The AUR stays planned, as a second way in with the same PKGBUILD.

## Consequences

- `pacman -Syu` updates `ztop-monitor` once a release is published. 0.3.0
  was tagged before the artifact existed, so the first is a later release.
- x86_64 only, because Docker Hub's `archlinux` image is. On aarch64, and
  for `ztop-desktop`, people build from a checkout.
- pacman's database has no expiry date, unlike apt's `Valid-Until`, so a
  signature alone does not reveal an old database served again. HTTPS to
  the downloads site guards against that.
