# Task 00 — Ground floor

Step 0 of [CORE-PLAN.md](../CORE-PLAN.md). Read [AGENTS.md](../../AGENTS.md) first; its rules apply to everything below.

## Goal

An empty but real Rust workspace that passes CI, plus a fixture builder so every later step can test against fake folder trees instead of the real home folder.

## Build

1. **Cargo workspace** at the repo root (Rust stable, edition 2024, `resolver = "3"`, license `GPL-3.0-or-later` in `[workspace.package]`):
   - `crates/purgd-core` — library. Empty except a crate doc comment stating its job (engine: platform, walker, store, catalog, assessment, cleanup).
   - `crates/purgd` — binary named `purgd`. Only `purgd --version` and `purgd --help` for now (use `clap` with derive).
   - `crates/purgd-fixtures` — test-only library (`publish = false`), used as a dev-dependency by the others.
   - Do **not** create `purgd-helper` or `purgd-app` yet.
2. **Fixture builder** in `purgd-fixtures`: a small declarative API that builds a tree inside a temp dir (`tempfile`) and cleans it up on drop. It must support:
   - folders; files with a given size and modified time (sparse files allowed for big sizes);
   - symlinks (to files, to folders, dangling, and one pointing outside the tree);
   - hardlinks;
   - an unreadable folder (mode 000) — note in the docs that this cannot be tested as root;
   - project markers (`.git/`, `Cargo.toml`, `package.json`).
   Nested mounts need root, so leave them out and say so in a comment.
3. **Tests for the fixture builder** proving each kind is created correctly: sizes, mtimes, hardlink count (`nlink`), symlink targets read with `symlink_metadata` (never followed), the unreadable folder really refuses to list.
4. **CI** — `.github/workflows/ci.yml` on push and pull request, Ubuntu latest:
   `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo deny check` (with a `deny.toml` that only allows licenses compatible with GPL-3.0-or-later and denies known-vulnerable crates).
5. **README** — add a short "Development" section: the four commands above.

## Rules

- No engine code: no walking, no catalog, no database, no cleanup. Only the skeleton and the fixture builder.
- Minimal dependencies: `clap`, `tempfile`, and what the fixture builder truly needs (e.g. `filetime`). Ask before adding anything else.
- Tests never touch anything outside their temp dir.
- Do **not** commit, push, or open a PR. Leave all changes uncommitted for review.

## Done when

- fmt, clippy and test pass locally. `cargo-deny` is not installed on this machine: write `deny.toml` and the CI step, but do **not** install it; report that `cargo deny check` was not run locally.
- `cargo run -p purgd -- --version` prints `purgd 0.0.0`.
- The fixture tests cover every kind listed in step 2.

## Report back

A short summary: files created, dependencies added (with why), the four command results, and anything you were unsure about or left out.
