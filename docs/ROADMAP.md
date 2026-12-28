# Roadmap

What purgd does today, what comes next, and the decisions that shape it. Plans change: open an issue to discuss any of it.

## Principles

- **The engine is the product.** The CLI and the desktop app are thin faces over one engine, so anything the app can do, `purgd … --json` can do too.
- **System first, UI last.** The engine, CLI and privileged helper are built and proven before the desktop app.
- **Free and open source, all of it.** No paid tier. GPL-3.0-or-later.
- **Linux only,** Ubuntu and Debian first, then Fedora and Arch as they're tested.

## Done

- A read-only scanner: each filesystem walked in parallel, symlinks never followed, hardlinks counted once, private folders sized without listing.
- A catalog of known locations with plain explanations, grouped by distro family, plus user rules in `~/.config/purgd/rules.toml`.
- One exact size per item, including space shared through btrfs or XFS copies.
- purgd's own freedesktop Trash in the home folder, with restore, delete for good, and a log of every action.
- Cleaning plans, with every item checked again at the moment it moves.
- What other programs leave behind: old Snap revisions, unused Flatpak runtimes and old kernels, each with the command that removes it.
- The first releases, 0.1, for testers, to learn from machines other than the maintainer's.
- Old installers, disk images and unused AppImages in Downloads, which always need a look. A `.deb` that is installed or has a newer one next to it is found at once.
- Downloads that you also have in Documents, Pictures or Videos, or twice in Downloads. Every byte is compared before one moves.
- The `purgd` command: `scan`, `explain`, `clean`, `trash`, `history` and `rules`, with `--json`.

## Next

1. **More locations.** One small change each, in this order:
   - installers that are no longer needed, without waiting 30 days, as for `.deb` now. First Fedora: read the header of the `.rpm` and `rpmdb.sqlite`, proven in a Fedora container in CI. Then Flatpak: whether this app is installed;
   - clutter: exact duplicates elsewhere, and similar photos last;
   - **`purgd remove <app>`:** an app and everything tied to it (cache, settings, data, menu entries, login items), each item explained. The app itself goes through its package tool with the exact command shown, and leftovers go to the Trash. Settings and data need a look first. The same work finds what already-removed apps left behind.
2. **Schedules.** `purgd schedule weekly` installs a systemd user timer that cleans only Safe items chosen by rules, logs it and sends a notification.
3. **Privileged helper.** A read-only scanner reached over D-Bus and authorized by polkit, for system folders and other users' homes (sizes only). System cleanups such as `apt clean` become fixed polkit actions, each with its own prompt.
4. **Hardening.** Fuzzed path checks, race tests, resource budgets enforced in CI, and Fedora and Arch test containers.

## Later

- **The desktop app.** A new UI design first, then a Tauri app calling the same engine: typed commands only, no shell access, a tray icon and notifications.
- **Packages:** `.deb`, `.rpm` and AppImage. Flatpak if its sandbox allows scanning the whole disk.
- **Trash on other drives,** following the freedesktop spec's per-drive Trash folders. Until then, purgd refuses to clean items on other drives, with a plain reason.

## Decided

- Scanning never changes anything. Cleaning moves to the Trash. Root access only through fixed polkit actions. The full rules are in [AGENTS.md](../AGENTS.md).
- purgd implements the freedesktop Trash itself, without `gio`, so it works on any desktop.
- Tools that aren't installed (dpkg, docker, journalctl) are skipped with a note, never an error.
- User rules are TOML, reach only inside the home folder, and never outrank the safety rules.
- Empty folders and broken links stay. They take almost no space, and programs can need them.
- Each scan is fresh: findings are never read from an old scan.
