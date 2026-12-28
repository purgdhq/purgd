# Contributing to purgd

Thanks for your interest in purgd. It's a disk cleaner, so every change can affect people's files. This guide explains how to contribute safely and get your work merged.

## Ways to help

- **Report a bug:** open an issue with what you ran, what happened, what you expected, your distribution and version, and the output of `purgd scan --json` if relevant. Remove anything private first.
- **Add or fix a catalog entry:** the most valuable contribution. See [Catalog entries](#catalog-entries).
- **Improve the docs or the wording** of messages.
- **Fix a bug or build a feature:** open an issue first for anything bigger than a small fix, so we can agree on the approach before you spend time on it.
- **Security problems:** never in a public issue. See [SECURITY.md](SECURITY.md).

## The safety rules

purgd has eleven safety rules in [AGENTS.md](AGENTS.md). They are non-negotiable. For example:
- scanning never changes anything;
- cleaning only moves to the Trash;
- Keep and Protected items are never cleaned;
- every item is checked again at the moment of cleaning;
- symlinks are never followed;
- private folders are never listed;
- nothing found on disk is ever run.

A pull request that weakens any rule will not be merged unless the maintainer has agreed to it in an issue first.

## Setting up

You need Linux, Rust stable (edition 2024) and a C compiler that runs as `cc`, such as `gcc`. It builds SQLite, and a small library for one of the tests.

```sh
git clone https://github.com/purgdhq/purgd
cd purgd
cargo build
cargo test --workspace
```

`cargo-deny` checks licenses and advisories: `cargo install cargo-deny`, then `cargo deny check`.

## Project layout

| Crate | What it is |
|---|---|
| `purgd-core` | The engine: walker, catalog, assessment, store, Trash and cleanup. **All safety checks live here, once.** |
| `purgd` | The CLI. Thin: parses arguments, calls the engine, prints. |
| `purgd-fixtures` | Builds fake folder trees for tests. |

The CLI and the future desktop app never implement cleanup logic themselves; they call the engine.

## Code guidelines

- **Format and lint:** `cargo fmt --all` and `cargo clippy --workspace --all-targets -- -D warnings` must pass.
- **No `unsafe`.** The one exception is the isolated FIEMAP module.
- **Small, deep modules.** No abstractions, options or configuration for things that don't vary.
- **Errors are values** with a plain message that says what to do next.
- **Comments explain why,** not what.
- **Fix problems properly.** Never write a comment that excuses a limitation ("known issue", "revisit later"). If a real fix isn't possible yet, raise it in the issue.
- **No new dependencies** without discussing them first. Every crate must have a GPL-compatible license.
- **Local only.** No network calls, telemetry or accounts, ever.

## Tests

- **Every catalog entry is tested.** General tests cover most of them. See [which entries need their own](#tests-for-an-entry).
- **Every safety rule has a test that tries to break it:** symlink escapes, `..`, other filesystems, open files, protected paths, Keep items.
- **Tests build their own fixture folders in temp directories** and never touch a real home folder or Trash.
- **Before sending:** run the full check:

  ```sh
  cargo fmt --all --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  cargo deny check
  ```

## Catalog entries

The catalog (`crates/purgd-core/catalog.toml`) is data: one entry per known location, with a name, a path pattern, a verdict, and plain answers to "what is it?", "what happens if it's removed?" and "does it come back?".

A complete entry looks like this:

```toml
[[entry]]
name = "Cargo packages"
path = "~/.cargo/registry"
verdict = "safe-if"
what = "Rust packages that Cargo downloaded"
if-removed = "Downloaded again on the next build. Until then you can't build without internet"
comes-back = true
condition = "Only when no Rust project is building"
```

The top of `catalog.toml` explains every field. Build output in projects goes in a `[[build]]` entry, with the file that marks a project and the folders next to it. The scan finds new markers by itself.

When adding one:
- **Be sure.** Link the app's documentation or source showing the folder is a cache or otherwise safe to remove.
- **Choose the most careful verdict that's true:**
  - `safe` only for data the app recreates by itself;
  - `safe-if` when purgd can check the condition, such as "only when the app isn't running";
  - `review` when only the user can judge;
  - `keep` or `protected` otherwise.
- **Write for everyone.** Use plain words: "build output", "moved to Trash". Never "junk", "boost" or "optimize".

### Tests for an entry

`cargo test -p purgd-core` checks every entry in the file: that its path is found, that its fields are complete, that its condition is worded like the others, and that it isn't listed twice. It also makes every `[[build]]` folder and checks that it is found. So a normal entry needs no test of its own.

Add one in `crates/purgd-core/tests/` for:
- an entry with `variable`, `known` or `user-dir`: that the moved folder is found, and nothing next to it;
- an entry inside a protected folder: that only this folder is open, and all around it stays protected;
- something only the user can replace, such as models or environments: add its path to `what_the_user_chose_or_made_needs_a_look`;
- a `[leftover]` entry, or anything else that needs new code.

## Commits and pull requests

- **Small commits** using [Conventional Commits](https://www.conventionalcommits.org/): `type(scope): summary`, lowercase, imperative, no trailing period. For example: `fix(walker): count hardlinks once`. Types: `feat`, `fix`, `refactor`, `perf`, `test`, `docs`, `build`, `ci`, `chore`.
- **One topic per pull request,** with a description of what changed, why, and how you tested it.
- **CI must pass.**
- **Add a line to [CHANGELOG.md](CHANGELOG.md)** under Unreleased when users will notice the change.
- **Expect review comments,** especially on anything near cleanup. That's how purgd stays trustworthy, not a judgement of your work.

## Using AI tools

AI coding tools are welcome. You are responsible for every line you submit: read it, understand it, test it, and make sure it follows the rules above. Agents working in this repository read [AGENTS.md](AGENTS.md).

## Conduct

Everyone taking part follows the [Code of Conduct](CODE_OF_CONDUCT.md).

## License

purgd is licensed under GPL-3.0-or-later. By contributing, you agree your contribution is licensed the same way.
