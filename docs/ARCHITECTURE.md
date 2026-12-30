# Architecture

purgd is one engine with thin front ends: today the CLI, later a desktop app. All the logic, and every safety check, lives in the engine, once. Front ends parse input, call the engine and show its results.

```
 purgd (CLI) ─┐
              ├──▶ purgd-core::engine ──▶ platform · walker · catalog · assess · unknown · leftovers · dpkg · downloads · clean · trash · store
 desktop app ─┘       (one door in)
```

## Crates

| Crate | Role |
|---|---|
| `crates/purgd-core` | The engine. No terminal or UI code. |
| `crates/purgd` | The `purgd` command: arguments, drawing in the terminal, prompts. |
| `crates/purgd-fixtures` | Builds fake folder trees in temp dirs for tests. Never used outside tests. |

Planned, not there yet: `purgd-app`, the desktop app, and `purgd-helper`, the read-only scanner for system folders. See the [roadmap](ROADMAP.md).

## The engine, in the order data flows

| Module | Question it answers | Notes |
|---|---|---|
| `platform` | *Where am I?* | Distro family from `/etc/os-release`; mounted filesystems from `/proc/self/mountinfo`, sorted into the system's own drives, external, network, container and virtual; which files programs have open; the user's home and XDG folders. |
| `walker` | *What is on the disk?* | A parallel walk of each system filesystem. Uses `lstat` only, never follows symlinks, and counts hardlinked files once. Checks each folder's identity when it opens it, against symlink swaps. Private folders (`walker/sensitive.rs`) are sized, never listed. |
| `catalog` | *What is this folder?* | The built-in `catalog.toml` (data, one entry per known location) and the user's `rules.toml`. Patterns are in `catalog/pattern.rs`. Protected entries win everywhere. |
| `assess` | *Is it safe?* | Turns a scan and the catalog into findings, each with a verdict and one exact size: the bytes freed if it alone is cleaned. Also gives the exact total for any selection. |
| `unknown` | *What takes the rest of the space?* | Gives a row to each large folder or file that no entry is about, and says why one can't go: the home, main folders, the folders of apps, and whatever holds something Protected. It has no list of names, only the places that the catalog and the system name. |
| `leftovers` | *What do other programs keep?* | What nothing uses any more: old Snap revisions, unused Flatpak runtimes (`leftovers/flatpak.rs`) and old kernels (`leftovers/kernels.rs`). Reads the files of snapd, flatpak and dpkg, runs nothing, and only names the command that removes them. |
| `dpkg` | *Which version is this?* | The packages that Debian and Ubuntu have installed, what a `.deb` says about itself, and which of two versions is newer. |
| `downloads` | *Which downloads aren't needed any more?* | Old installers and disk images (`downloads/packages.rs` for `.deb`), and copies of files that are elsewhere (`downloads/copies.rs`). [More below](#downloads). |
| `clean` | *Remove it safely.* | Builds a plan (ready or refused, with reasons), then checks each item again at the moment it moves (`clean/look.rs`). On btrfs and XFS, space shared with other files isn't counted as freed (`clean/fiemap.rs`, the only `unsafe` in purgd). |
| `trash` | *Remove it, but keep it.* | purgd's own freedesktop Trash: moves with `openat2` and `renameat2`, refuses symlinks anywhere in the path and other drives. Restore and permanent delete act only on items as they were listed. |
| `store` | *What happened before?* | SQLite in `$XDG_DATA_HOME/purgd`: the totals of each scan, where the last one found something, the names and sizes of what stays, the action log (every move, restore and delete), remembered reviews, and how the list was sorted last. Migrations are `store/N.sql`. |
| `engine` | *One door in.* | The single API that front ends call: scan, explain, open a folder, plan, clean, trash, history, rules. Results serialize to JSON for `--json`. |

### Downloads

Everything found here always needs a look.

- **Installers:** the name and the first bytes must agree, and a file stays if anything is unclear. It is offered after 30 days. A `.deb` is offered at once if that version or a newer one is installed, or a newer one is next to it.
- **Copies:** a scan reads three small parts of files with the same size, at most 1,000 files. Every byte is compared before anything is called a copy, and again right before it moves.

### The one program that purgd runs

A `.deb` is compressed, and reading it ourselves would need more crates. So `dpkg/run.rs` runs the system's own `/usr/bin/dpkg-deb --ctrl-tarfile`, which only prints. It gets fixed arguments, no shell, an empty environment, and limits on time and output. Nothing in the package is run or unpacked to the disk.

## Where each safety rule is enforced

| Rule ([AGENTS.md](../AGENTS.md)) | Enforced in |
|---|---|
| 1. Scanning never changes anything | `walker` (read-only), `store` is the only writer |
| 2. Cleaning moves to the Trash | `trash`; permanent delete only for Trash items |
| 3. Keep and Protected are never cleaned; Review and Unknown need confirming | `clean::plan`; `unknown` decides what never goes whole |
| 4. Re-check at the moment of cleaning | `clean::apply`, then `trash` checks identity again at the final step |
| 5. No symlinks, hardlinks once, one filesystem at a time | `walker`, `trash` (`openat2` with `RESOLVE_NO_SYMLINKS`) |
| 6. Never list private folders | `walker/sensitive.rs`, `assess` |
| 7. Never run anything found on disk | Nothing found is ever run. The only program that purgd runs is the system's own `dpkg-deb`, in `dpkg/run.rs`, to read what a `.deb` says about itself |
| 8. Root only through polkit | Nothing asks for root yet: purgd only shows the command. The planned `purgd-helper` will use polkit |
| 9. Local only | No network code or dependency |
| 10. Every change is logged | `trash` and `clean` write to `store`'s action log before and after |
| 11. User rules never outrank the safety rules | `catalog` (home only, can't reach protected or private places) |

Each rule has tests that try to break it: see `crates/purgd-core/tests/`.

## Tests

- `crates/purgd-core/tests/*.rs`: one file per module, on fixture trees.
- `crates/purgd/src/tests.rs`: what people see, as plain text, on a fixture home. `pty_tests.rs`: the same in a real terminal.
- Some tests need root: those that mount something (mount boundaries, a drive mounted inside an item, shared and hidden space on real btrfs and XFS), and purgd as process 1. CI runs them with `sudo`; locally they skip themselves if they can't run.

## Adding things

- **A known location:** add an entry to `crates/purgd-core/catalog.toml`. General tests cover a normal entry; some kinds need their own. See [CONTRIBUTING.md](../CONTRIBUTING.md#tests-for-an-entry).
- **A command:** add the operation to `engine`, then a file in `crates/purgd/src/` that calls it and draws the result.
- **A dependency:** discuss it in an issue first. Licenses are checked by `cargo deny` (`deny.toml`).
