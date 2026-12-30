# Architecture

purgd is one engine with thin faces: today the CLI, later a desktop app.

| Folder | What it is |
|---|---|
| `crates/purgd-core` | The engine: all logic and every safety check |
| `crates/purgd` | The `purgd` command: what people see and type |
| `crates/purgd-fixtures` | Made-up folders and programs for the tests |

## From a scan to a clean

1. `walker` reads the disk.
2. `catalog` says which places are known, from `catalog.toml` and the user's rules.
3. `assess` gives each place a verdict and a size.
4. `clean` plans, and checks each item again as it moves.
5. `trash` moves it, and `store` logs it.

`engine` is the one way in. `apps` removes apps, and only `run.rs` starts other programs.

## Adding something

- **A place:** an entry in `catalog.toml`. See [CONTRIBUTING.md](../CONTRIBUTING.md#catalog-entries).
- **A command:** the work in `engine`, and a file in `crates/purgd/src/` that shows it.
- **A dependency:** open an issue first.
