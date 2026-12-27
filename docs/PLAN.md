# Plan

purgd is the product version of a private prototype: a Rust core, a CLI and a Tauri desktop app. Free and open source, Linux only for now. The prototype's UI will be redesigned; its engine, catalog and safety rules are what carry over.

## Decided

- Name **purgd**, all lowercase. See [BRANDING.md](BRANDING.md).
- Free and open source, all of it — CLI and app, no paid tier. License: GPL-3.0-or-later.
- Linux only for now (Ubuntu/Debian and Fedora first; others as tested).
- One Rust engine shared by the CLI and the app.
- Scanning is read-only. Cleaning moves to the Trash. Root actions go through fixed polkit actions.
- **System first, UI last.** Core, CLI and privileged helper are built and proven before any UI work starts.
- GitHub home: the `purgdhq` organization (github.com/purgdhq/purgd).
- Start on Ubuntu (testable on the maintainer's laptop); catalog grouped by distro family (apt, dnf, pacman via `/etc/os-release` `ID`/`ID_LIKE`); Fedora and Arch verified in CI containers.
- purgd implements the freedesktop Trash itself (no `gio`), so it works on any desktop.
- Missing tools (dpkg, docker, journalctl…) are skipped with a note, never an error.
- Users can write their own rules in TOML (`~/.config/purgd/rules.toml`), limited to their home folder, with the safety rules still winning. See [ASSESSMENT.md](ASSESSMENT.md) §6.
- The engine is the product: CLI and app are thin faces over one engine API. Step-by-step build: [CORE-PLAN.md](CORE-PLAN.md).

## Open

- Domain: later.
- New UI direction.

## Phases

### 1. Foundations
- Create the `purgdhq` org and repo; CI (fmt, clippy, tests).
- Cargo workspace: `purgd-core` (engine), `purgd` (CLI), `purgd-helper` (privileged scanner); `purgd-app` (Tauri) only in phase 5.
- Fixture filesystems for tests (generated trees: caches, projects, symlinks, hardlinks, unreadable dirs).

### 2. Core and CLI — parity with the prototype
- Walker: one filesystem, never follows symlinks, hardlinks counted once, unreadable paths recorded, parallel.
- Catalog as a versioned data file, grouped by distro family; one test per rule.
- User rules: same format as the catalog, in `~/.config/purgd/`; `purgd rules add/list/remove/test`.
- Walker handles separate partitions and btrfs subvolumes; streams to the database (< 150 MB memory).
- Own Trash implementation (directory handles, no-follow, atomic rename), including per-drive Trash folders.
- Assessment: verdict, risk, reasons, "comes back?", projects, app leftovers, duplicates.
- Store: SQLite with scan history and pruning that can never fail a scan.
- CLI: `scan`, `explain <item>`, `clean` (preview → confirm → Trash), `trash` (list/restore/empty), `schedule`.
- Parity check: purgd and the prototype produce the same findings on the same fixture trees.

### 3. Privileged scan and root actions
- `purgd-helper`: read-only, D-Bus, authorized by polkit, holds only the capability to read files.
- Root cleanups (apt clean, journal vacuum, docker prune) as fixed polkit actions, each with its own prompt.

### 4. New features (in core and CLI first)
- See [ASSESSMENT.md](ASSESSMENT.md) §5: Snap revisions, Flatpak runtimes, AI models, more developer caches, system leftovers, hidden space, tidy-up, clutter, unused apps, schedules, tray.

### 5. Desktop app (UI last)
- New UI design first, then the Tauri shell built from it.
- Typed commands only, minimal capability allowlist, no shell plugin.
- Tray icon, notifications, autostart.

### 6. Release
- `.deb`, `.rpm`, AppImage (built on the oldest supported WebKitGTK 4.1 base). Flatpak later, if its sandbox allows whole-disk scanning.
- Updates, website, docs, public beta.

## Review of the prototype

What it gets wrong, what it lacks, security concerns and resource targets: [ASSESSMENT.md](ASSESSMENT.md).

## Carry over from the prototype

- Catalog of known paths and their explanations.
- Safety rules for cleaning and their tests.
- Lessons: VACUUM needs `temp_store=MEMORY` under a locked-down unit; never mark a saved scan failed because of housekeeping; back/forward must restore every view.
