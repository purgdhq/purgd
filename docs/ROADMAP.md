# Roadmap

What purgd does today, what comes next, and the decisions that shape it. Plans change: open an issue to discuss any of it.

## Principles

- **The engine is the product.** The CLI and the desktop app are thin faces over one engine, so anything the app can do, `purgd … --json` can do too.
- **System first, UI last.** The engine, CLI and privileged helper are built and proven before the desktop app.
- **Free and open source, all of it.** No paid tier. GPL-3.0-or-later.
- **Linux only,** Ubuntu and Debian first, then Fedora and Arch as they're tested.

## Done

What each release brought is in the [changelog](../CHANGELOG.md).

- **The engine:** a read-only scanner, a catalog of known locations, one exact size for each item, and your own rules.
- **Cleaning you can undo:** a plan first, each item checked again as it moves, and purgd's own freedesktop Trash.
- **The `purgd` command,** with `--json` for scripts.
- **What other programs leave behind:** old Snap versions, unused Flatpak runtimes and old kernels.
- **Downloads:** old installers, unused AppImages and copies of files you have elsewhere.
- **One list** of all that takes space, known or not, to look, sort, choose and clean, for the whole disk or one folder.

## Next

1. **`purgd remove <app>`.** An app and all that belongs to it: cache, settings, data and menu entries, each explained. The app itself is removed by its package tool, with the command shown. The rest goes to the Trash, and settings and data need a look first. This also finds what apps left behind that are already gone.
2. **More installers.** `.rpm` and Flatpak downloads found as soon as they're installed, as `.deb` files are now.
3. **More copies.** Exact duplicates anywhere in your home folder, where one always stays. After that, similar photos.
4. **Old versions of tools,** such as compilers and runtimes that a newer one replaced.
5. **`purgd schedule weekly`.** A systemd user timer that cleans only Safe items, logs it and tells you.
6. **System folders.** A read-only scanner with its own polkit prompt, for system folders and the sizes of other users' homes. Cleanups such as `apt clean` become fixed actions, each with its own prompt.
7. **Hardening.** Fuzzed path checks, race tests, and limits on time and memory checked in CI.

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
- A saved scan only says where to look, for a day. Everything there is checked again before it is shown, and once more when it moves.
