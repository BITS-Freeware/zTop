# 0094 — A full, read-only disk image is not a full disk

Date: 2026-12-23
Status: accepted

## Context

Some mounts are images that are built full and never written to. Ubuntu
mounts a squashfs for every installed snap, at 100 percent. A Mac with
Xcode mounts one volume for each simulator runtime, at about 97 percent,
and macOS has several of its own. zTop listed all of them as disks, in red.
A disk alert looks at the fullest disk, so on such a machine it fired at
once and never cleared.

## Decision

- **Linux:** a mount of type `squashfs`, `erofs`, `iso9660`, or `cramfs` is
  not used. The device stays in the list with its IO counters, like any
  device that is not mounted, and has no share used.
- **macOS:** a volume that is both read-only and kept out of the Finder
  (`MNT_RDONLY` and `MNT_DONTBROWSE`) is left out. The system volume is
  read-only too, but it is shown, and so is a disk image that a person
  opens.
- The rule is in the collectors, so every client, alert, and metric follows
  it, and an older app is right about a newer agent.

A disk that is only mounted read-only still counts: it has free space that
someone may care about, and nothing says that it was built full.
