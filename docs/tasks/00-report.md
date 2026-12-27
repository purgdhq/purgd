# Task 00 — Report

Done, uncommitted. `cargo deny check` and the CI workflow have not been run.

## Results

| Command | Result |
|---|---|
| `cargo fmt --all --check` | pass |
| `cargo clippy --workspace --all-targets -- -D warnings` | pass |
| `cargo test --workspace` | pass: 11 fixture tests, 1 doc test; one Cargo warning (below) |
| `cargo deny check` | **not run**: cargo-deny is not installed here |
| `cargo run -p purgd -- --version` | `purgd 0.0.0` |

## Files

- Created: `Cargo.toml`, `Cargo.lock`, `deny.toml`, `.github/workflows/ci.yml`
- Created: `crates/purgd-core/` (doc comment only), `crates/purgd/` (`--version`, `--help`)
- Created: `crates/purgd-fixtures/` (`src/lib.rs` builder, `tests/fixture.rs`)
- Changed: `README.md` ("Development" section)

## Dependencies

- `clap` (derive): the CLI, named by the task.
- `tempfile`: temp dirs for fixtures, named by the task.
- `filetime` was not needed: the standard library sets modified times.

## Worth knowing

- **Cargo warning:** `purgd-fixtures` is an unused dev-dependency of `purgd`, because the task asks for it before any test uses it. It does not fail the commands. It should go away with the first CLI test that uses a fixture.
- `file` writes real bytes; `sparse_file` only reports its size. Use `file` when a test measures disk use.
- The "outside" symlink points to a second folder in the same temp dir, so escape tests never touch real files. The builder also rejects `..`, absolute paths and paths through a symlink.
- The unreadable-folder test fails if run as root. The README says to run tests as a normal user.
- `purgd` with no arguments prints help and exits with an error code (clap's behaviour).
- `deny.toml` allows GPL-3.0-or-later, MIT, Apache-2.0 and Unicode-3.0. I compared this by eye with the licenses `cargo metadata` lists, and they are covered. It also denies crates from unknown registries or git sources, which the task did not ask for.
- CI runs cargo-deny through the third-party `EmbarkStudios/cargo-deny-action@v2`, pinned by tag, not by commit.

## Left out

- Nested mounts, as the task says (they need root); noted in the crate docs.
