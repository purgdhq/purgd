# Assessment of the prototype

Review of a private prototype before the purgd rewrite. Numbers measured on the maintainer's laptop (Ubuntu 26.04, GNOME, ext4, ~1.2M files) on 2026-12-27.

## 1. Doing, but not right

### Correctness
- **May miss `/home` entirely.** The walker never leaves its starting filesystem. If `/home` is a separate partition, or a btrfs subvolume (Fedora's default; subvolumes report their own device), the home folder is skipped. Works on the maintainer's laptop only because `/home` is on the same ext4 disk.
- **"Freed" is counted too early.** Moving to Trash counts as freed; the disk only gets the space back when the Trash is emptied.
- **Hidden space unexplained.** The gap between "used" and "found" (reserved blocks, swap, deleted-but-open files, snapshots) is one number.
- **Duplicates only ≥ 100 MB.**
- **App leftovers are a name-matching guess** (labelled low confidence, still a guess).

### Ubuntu + GNOME only
- Depends on `dpkg`, apt paths, `gio trash`, GNOME's FileManager1 for "Open in Files".

### Resources
| | Measured | Target |
|---|---|---|
| Scan memory peak | ~1 GB (whole tree held in Python objects) | < 150 MB |
| Database | 254 MB (30 scans + every folder of the newest) | < 50 MB |
| Idle | dashboard resident, 106 MB, polls every 10 min | 0 (nothing resident) |
| Scan time | 27–75 s, mostly one core | < 10 s |
| Install | 31 MB Python deps + browser tab | ~10 MB CLI, ~15 MB app |

## 2. Not doing at all

- No CLI; no scheduled cleaning (only scheduled scanning).
- No other distro families; no Podman.
- No other disks or partitions; per-drive Trash folders (`.Trash-1000`) ignored.
- Root cleanups (apt, journal, docker) are copy-the-command only.
- No packaging, updates or signed releases.
- No frontend tests; no scanner tests on fixture filesystems.
- No translations; no accessibility testing.
- No user-defined rules (see section 6).

## 3. Security concerns

| Concern | Prototype | purgd |
|---|---|---|
| Other local users | Any user on the machine can reach `127.0.0.1:8765` and trash *your* files (the dashboard runs as you). | App: Tauri IPC, no port. Background: Unix socket with 0600 permissions. |
| Websites calling the local API | Host-name check blocks DNS rebinding; a plain cross-site POST can still start a scan. Whether one could reach Move to Trash depends on content-type handling — unverified. | Origin check + per-session token; mostly removed by Tauri IPC. |
| Check-then-act race | Path checked, then `gio trash`; the folder could be swapped for a symlink in between. | Own Trash implementation with directory handles (`openat`/`renameat`, no-follow); same-filesystem move is one atomic rename. |
| Admin scan exposes other users | Full scan records names in other users' homes and `/root` into a database the user can read. | Admin scan records sizes only for other users' homes and root-only areas. |
| A wrong catalog rule | One bad rule could tell many people to delete something important. | Every rule tested and reviewed; only listed paths are cleanable; Safe still goes to Trash. |
| Privileged helper | systemd unit with read-any-file capability. | polkit-authorized, read-only, takes no paths, fixed actions, ships SELinux/AppArmor policy. |
| Supply chain | 188 MB npm + Python deps. | `cargo-deny`/`cargo-audit` in CI, few deps, signed reproducible releases. |
| Sensitive folders | Sized, never listed. | Keep; add browser profiles, password stores, wallets. |
| Executing found content | Never; fixed argv. | Keep; test that fails if a shell is ever used. |

## 4. Resource budget for purgd

- Scan: < 10 s for 1.2M files, all cores at low priority (`nice`, `ionice`).
- Memory: < 150 MB during a scan (streamed), 0 when idle.
- Scheduling via systemd user timers; tray only while the app is open.
- Database < 50 MB (10 scans; full detail only for the newest).
- Scheduled scans skip on battery unless allowed.

## 5. Features to add

### Linux wins rivals miss
1. Old Snap revisions (Ubuntu keeps 2–3 per snap).
2. Unused Flatpak runtimes (`flatpak uninstall --unused` equivalent).
3. AI models: Ollama, Hugging Face cache, LM Studio.
4. Developer caches: pip, Go, Gradle/Maven, conda envs, old rustup toolchains, Podman, Docker build cache.
5. System leftovers: core dumps, rotated logs (`/var/log/*.gz`), thumbnail cache.

### From CleanMyMac, DaisyDisk, Mole, Czkawka, DevCleanup
6. Hidden space explained (reserved, swap, deleted-but-open, btrfs/Timeshift snapshots).
7. Plan before cleaning: `purgd clean` previews every item and size, then asks.
8. Tidy up: all Safe items to Trash in one action, with a summary.
9. Clutter: forgotten Downloads (old installers, AppImages, ISOs), similar photos, empty folders, broken links.
10. Unused apps removed with their leftovers.
11. Schedules (e.g. npm and uv caches weekly), to Trash, logged, notified.
12. Tray: free space, scan state, low-space alert.

### Fixes from section 1
- Separate partitions and btrfs subvolumes; per-drive Trash folders; count freed space only once it is really freed.

## 6. User rules

Users can add their own rules on top of the built-in catalog, e.g. "my `~/scratch` folder is Safe", "never touch `~/clients`", "clean `~/Downloads/*.iso` older than 90 days weekly".

### What a user rule can do
- **Name a location** (path or glob; user rules can only reach inside the user's own home folder) and give it a verdict, a label and a note.
- **Protect** a location: never offered for cleaning, never shown as clutter. Applies to built-in rules too.
- **Add conditions:** older than N days, larger than N, only when not in use.
- **Attach a schedule** (`purgd schedule`), always to Trash.

### Limits (safety rules still win)
- User rules cannot make sensitive or Protected locations cleanable, and cannot reach outside the allowed roots or across filesystems.
- Protect always beats clean: if any rule protects a path, nothing cleans it.
- Marking something Safe that the built-in catalog calls Review or Keep asks for confirmation once, and the item shows a "your rule" label.
- What neither the catalog nor a user rule matches is unknown, and never offered for cleaning.
- If the rules file has a mistake, purgd still scans but refuses to clean until it is fixed: one of the rules may protect something.
- A user rule never runs a command; it only selects files for the same Trash-based cleaning.

### Where they live
- `~/.config/purgd/rules.toml`, or in `$XDG_CONFIG_HOME` if that is set (TOML, decided), edited by hand; `purgd rules` shows them and `purgd rules check` finds mistakes. purgd never opens an editor itself (rule 7).
- Same format as the built-in catalog, so a good user rule can be contributed upstream.
- `purgd rules test <rule>` shows what a rule would match before it is saved.
