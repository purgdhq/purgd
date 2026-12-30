# Architecture

purgd is one engine with thin faces: today the CLI, later a desktop app. All logic and every safety check is in the engine, once.

```
 purgd (CLI) ─┐
              ├──▶ purgd-core
 desktop app ─┘    (engine)
```

## Crates

| Crate | Role |
|---|---|
| `crates/purgd-core` | The engine. No terminal or UI code. |
| `crates/purgd` | The `purgd` command: arguments, drawing in the terminal, prompts. |
| `crates/purgd-fixtures` | Builds fake folder trees in temp dirs for tests. Never used outside tests. |

## The engine

In the order that data flows. The details are in each module.

| Module | What it does |
|---|---|
| `platform` | Finds the drives, the home folder, the Linux distribution, and the files that programs have open. |
| `walker` | Reads the disk without changing it. Never follows symlinks, counts hardlinks once, and never lists private folders. |
| `catalog` | Knows places: the built-in `catalog.toml` and the user's `rules.toml`. Protected always wins. |
| `assess` | Gives each place a verdict and one exact size. |
| `unknown` | Finds the large folders and files that no entry is about, by size and never by name. |
| `leftovers` | Finds old Snap versions, unused Flatpak runtimes and old kernels, and names the command that removes them. |
| `apps` | Finds installed apps and the folders that are theirs, and has their package tool remove them. |
| `dpkg` | Reads which packages are installed, and compares versions. |
| `downloads` | Finds old installers and copies. These always need a look. |
| `clean` | Makes the plan, then checks each item again as it moves. `clean/fiemap.rs` has the only `unsafe`. |
| `trash` | purgd's own freedesktop Trash: moves, restores and deletes. |
| `store` | The history and the last scan, in SQLite. Migrations are `store/N.sql`. |
| `engine` | The one door in, for the CLI and later the app. |

**Copies** are compared byte by byte before they are called copies, and again right before one moves.

**The programs that purgd runs** are the system's own package tools, by their full path and never through a shell. `dpkg-deb` and `apt-get -s` only answer questions, with an empty environment and limits on time and output. `dpkg` and `flatpak` remove exactly the packages that the question showed, and `pkexec` asks for the password, with `pkttyagent` where there is no desktop. `curl` asks GitHub for the newest version, at most once a day, and gets nothing about the user. `purgd update` runs purgd's own `install.sh`, which is built in.

## Where each safety rule is enforced

| Rule ([AGENTS.md](../AGENTS.md)) | Enforced in |
|---|---|
| 1. Scanning never changes anything | `walker` (read-only), `store` is the only writer |
| 2. Cleaning moves to the Trash | `trash`; permanent delete only for Trash items |
| 3. Keep and Protected are never cleaned; Review and Unknown need confirming | `clean::plan`; `unknown` decides what never goes whole |
| 4. Re-check at the moment of cleaning | `clean::apply`, then `trash` checks identity again at the final step |
| 5. No symlinks, hardlinks once, one filesystem at a time | `walker`, `trash` (`openat2` with `RESOLVE_NO_SYMLINKS`) |
| 6. Never list private folders | `walker/sensitive.rs`, `assess` |
| 7. Never run anything found on disk | Nothing found is ever run. Only `run.rs` starts programs, from a fixed list |
| 8. Root only through polkit | `apps`: `pkexec` with fixed words, or Flatpak, which asks by itself. purgd never sees the password |
| 9. Local first | `engine/update.rs` only asks for the newest version, through `run.rs` |
| 10. Every change is logged | `trash` and `clean` write to `store`'s action log before and after |
| 11. User rules never outrank the safety rules | `catalog` (home only, can't reach protected or private places) |

Each rule has tests that try to break it: see `crates/purgd-core/tests/`.

## Tests

- `crates/purgd-core/tests/`: the engine, on made-up folders.
- `crates/purgd/src/tests.rs` and `pty_tests.rs`: what people see, as text and in a real terminal.
- Tests that mount drives need root. They run in CI, and skip themselves elsewhere.

## Adding things

- **A place:** an entry in `catalog.toml`. See [CONTRIBUTING.md](../CONTRIBUTING.md#catalog-entries).
- **A command:** the work goes in `engine`, then a file in `crates/purgd/src/` that shows the result.
- **A dependency:** open an issue first.
