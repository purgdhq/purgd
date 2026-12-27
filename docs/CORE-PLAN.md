# purgd core engine: implementation plan

**Principle:** the engine is the product. CLI and app are two thin faces over one engine API, so anything the app can do, `purgd … --json` can do too. No UI work until step 11.
**Decided:** rules files are TOML; user rules can only reach inside the user's home folder.

## 0. Ground floor
- Cargo workspace: `purgd-core`, `purgd` (CLI), `purgd-helper` (later). CI runs fmt, clippy, tests and cargo-deny.
- Fixture builder: generates fake homes in temp dirs (caches, projects, symlinks, hardlinks, unreadable folders, nested mounts).
- **Done when:** an empty workspace passes CI and tests can build any fixture tree.

## 1. Platform layer: "where am I?"
- Distro family from `/etc/os-release` (apt, dnf, pacman, unknown).
- Filesystem roots from `/proc/self/mountinfo`: `/`, a separate `/home`, btrfs subvolumes; USB, network, container and virtual mounts skipped.
- Running programs' open files and working folders from `/proc`.
- **Done when:** it correctly describes a real machine and a fixture with a separate `/home`.

## 2. Walker: "what is on the disk?"
- Parallel walk per root, never follows symlinks, counts hardlinks once, sizes sensitive folders without listing them.
- Streams results out as it goes (folder sizes, large files, project markers) and reports progress events.
- Testing "stay on one filesystem": a no-root test walks `/dev` (which has `/dev/pts` and `/dev/shm` mounted inside it); a CI-only test with sudo builds real nested mounts in a temp folder.
- Don't compare mountinfo device numbers with `stat` ones: on btrfs they differ.
- **Done when:** totals match the prototype on fixtures and on your disk, in under 10 s and 150 MB.

## 3. Store: "remember it"
- SQLite: scans, folders, large files, findings, actions log. Streaming inserts, schema migrations.
- Pruning keeps 10 scans: full detail for the newest 2 (enough for "what changed"), totals only for the older 8 (enough for the usage trend). It can never fail a saved scan.
- **Done when:** a full scan of your disk stores in under 50 MB and survives a killed process.

## 4. Catalog and rules: "what is each thing?"
- TOML format for built-in entries (ported from the prototype, grouped by distro family) and for user rules in `~/.config/purgd/rules.toml`.
- Order of precedence: safety rules, then Protect (from any source), then user rules, then built-in rules. User rules are limited to the home folder.
- Validation with clear errors; `rules test` shows what a rule would match.
- **Done when:** every built-in entry has a test, and a bad or unsafe user rule is rejected with a reason.

## 5. Assessment: "is it safe?"
- Turns matches into findings: verdict, risk, reasons, "comes back?", exclusive size.
- 5a: catalog findings and build output in projects, with exact (non-overlapping) sizes.
- 5b, one small task each, in this order (from ASSESSMENT.md §5 and RESEARCH.md):
  - old Snap revisions; unused Flatpak runtimes; old kernels;
  - hidden space explained: reserved blocks, swap, deleted-but-open files, btrfs/Timeshift snapshots;
  - clutter: forgotten Downloads (installers, AppImages, ISOs), empty folders, broken links, exact duplicates; similar photos last;
  - unused apps (deb, snap, flatpak) with their leftovers.
- Catalog data still to add: AI models (Ollama, Hugging Face, LM Studio), conda envs, Podman user storage, rotated logs (`/var/log/*.gz`).
- A folder the walker marked sensitive counts as Protected whatever the catalog says (the catalog compares path text; the walker knows identity).
- **Done when:** findings on fixture trees match the prototype's, item by item.

## 6. Cleanup: "remove it safely"
- A **plan** object listing exact items, sizes and conditions. `apply` re-checks each item, then moves it.
- Own Trash implementation: directory handles, no-follow, atomic rename, per-drive Trash folders. Trash list, restore, delete, empty.
- Every action written to the log; space counted as freed only after the Trash is emptied.
- "In use" must also check each program's executable and mapped files (`/proc/PID/exe`, `maps`), not only open files. Programs of other users can't be read without the helper, so say "not checked" rather than "not in use".
- Cache folders can sit outside the home (`XDG_CACHE_HOME=/data/cache`): allow that folder as a cleanup root, or refuse with a clear reason.
- Refuse to clean while the user's rules file is broken.
- A finding with nested findings of another verdict: exclude the inner ones from the move, or ask (`outer` shows the nesting).
- Exact bytes on btrfs and XFS: files can share blocks (reflinks, snapshots), which the walker can't see. The cleanup preview checks the selected items for shared extents (FIEMAP) so the number stays exact there.
- Findings outside the home without a tool command: a normal user can't move them; refuse with a plain reason (the privileged helper comes in step 10).
- **Done when:** symlink-swap, `..`, other-filesystem, open-file and protected-path tests all refuse.

## 7. Engine API: "one door in"
- A single public interface (scan, findings, explain, plan, apply, trash, rules, history) with typed results, progress events and errors that say what to do next.
- **Done when:** every operation is reachable as a function and as JSON.

- Decide: findings from a fresh scan (2 s) or from a stored one; the latter needs the store to keep shared bytes and incomplete folders.

## 8. CLI
- `scan`, `explain`, `clean` (always a preview plan first, then confirm; `--yes` is the one-step "tidy up" and covers Safe items only), `trash`, `rules`, `history`; `--json` everywhere.
- **Done when:** you can do a full clean from the terminal with no prototype.

## 9. Schedules
- `purgd schedule weekly` installs a systemd user timer that runs the same plan-and-apply flow, then sends a notification.
- **Done when:** a scheduled run cleans only rule-selected Safe items and logs it.

## 10. Privileged helper
- Read-only scanner reached over D-Bus and authorized by polkit. Other users' homes get sizes only. Root cleanups are fixed polkit actions.
- **Done when:** a full-disk scan works with no root UI and no free-form commands.

## 11. Hardening, then UI
- Fuzz path checks, race tests, resource budgets enforced in CI, Fedora and Arch containers.
- Only then: UI design, then the Tauri shell calling the same engine API.
