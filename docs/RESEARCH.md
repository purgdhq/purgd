# Similar products and ideas worth taking

Researched 2026-12-27. Claims come from the projects' own pages unless noted; not independently verified.

## Landscape

- **MangoDisk** — closest rival and already on our stack: Tauri 2, a Rust core shared by desktop and CLI, GPL-3.0. Read-only scan, delete only after review. Caches, large files, exact duplicates, app leftovers, treemap/sunburst. Linux support thinner than macOS/Windows.
- **Kudu** — Electron, MIT, Windows/macOS/Linux cleaner with malware scan and startup manager.
- **Stacer**, **BleachBit** — the long-standing Linux options. Delete without explaining; Stacer looks unmaintained.
- **Mole** (tw93) — terminal cleaner (`mo clean`, `mo clean --dry-run`, `mo uninstall`), conservative "known-safe" rules; separate paid GUI ($19). Very popular; macOS-first.
- **Developer cleaners** — Roomy, DevCleanup, CacheCleaner, ClearDisk, CleanDevMac, mac-dev-cleanup. Nearly all macOS-only. Linux developers are underserved.
- **Space analyzers** — Baobab, Filelight, QDirStat, ncdu, gdu, dua: show usage, give no advice.
- **Czkawka / Krokiet** — duplicates, similar images and videos, empty folders, broken links.
- **CleanMyMac** (macOS, paid) — Smart Care, Space Lens, Uninstaller, My Clutter (large and old files, duplicates, similar images, forgotten downloads).
- **DaisyDisk** (macOS, paid) — explains "hidden space": what the scan cannot see (snapshots, swap, system files).

## Ideas worth taking

- A dry-run plan before any clean (Mole) → `purgd clean` always previews first.
- Hidden space explained (DaisyDisk), the Linux version: reserved blocks, deleted-but-open files, swap, btrfs/Timeshift snapshots.
- One "tidy up" action (CleanMyMac Smart Care), limited to Safe items, to Trash, with a summary.
- Forgotten Downloads, similar images, empty folders, broken links (CleanMyMac My Clutter, Czkawka).
- Apps unused for months, removed with their leftovers (CleanMyMac Uninstaller) — flatpak, snap, deb.
- Opt-in schedules for regenerable caches (DevCleanup) → `purgd schedule weekly`.
- A tray icon with free space, scan state and low-space alerts.
- One engine for CLI and app, so both apply the same safety checks (MangoDisk).

## Our gap

Linux-first. Explains every item. Knows developer tools. Read-only scan; clean only to Trash. Free, no tiers.

## Sources

- https://osrepos.com/repo/harry0703-mangodisk
- https://www.neowin.net/software/mangodisk/
- https://usekudu.com/compare/cleanmymac-alternatives
- https://alternativeto.net/software/cleanmymac/
- https://github.com/tw93/Mole and https://mole.tw93.fun/docs
- https://macpaw.com/support/cleanmymac/knowledgebase/concepts-and-usage
- https://daisydiskapp.com/guide/hidden-space
- https://getroomy.dev/ · https://devcleanup.com/ · https://cachecleaner.app/ · https://github.com/bysiber/cleardisk
- https://github.com/qarmin/czkawka
- https://freedesktop.org/software/polkit/docs/latest/polkit-apps.html
- https://v2.tauri.app/distribute/appimage/ · https://v2.tauri.app/distribute/flatpak/
