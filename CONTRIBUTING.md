# Contributing

Thanks for helping. purgd moves people's files, so careful beats fast.

## Ways to help

- **Report a bug:** [open an issue](https://github.com/purgdhq/purgd/issues/new/choose) with what you ran and what happened. Leave out anything private.
- **Add a place that purgd doesn't know:** a good first contribution. See [below](#catalog-entries).
- **Fix something small,** or improve a text: send a pull request.
- **Build something bigger:** open an issue first, so we agree before you spend time on it.
- **Security problems:** never in public. See [SECURITY.md](SECURITY.md).

## Start

You need Linux, [Rust](https://rustup.rs) stable and a C compiler such as `gcc`.

```sh
git clone https://github.com/purgdhq/purgd
cd purgd
cargo test --workspace
```

Read the [safety rules](AGENTS.md#safety-rules-non-negotiable) before you change anything. A change that weakens one needs the maintainer's yes in an issue first. The code rules are in the same file, and [ARCHITECTURE.md](docs/ARCHITECTURE.md) shows where things are.

## Catalog entries

Every place that purgd knows is an entry in `crates/purgd-core/catalog.toml`. The top of that file explains each field.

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

Pick the most careful verdict that is true:

| Verdict | Use it when |
|---|---|
| `safe` | The app makes it again by itself |
| `safe-if` | The same, but only while a condition holds that purgd can check |
| `review` | Only the user can decide |
| `keep`, `protected` | It has to stay |

- **Show your source:** link the app's docs or code that says what the folder is.
- **Use plain words,** such as "build output". Never "junk", "boost" or "optimize".

### Tests for an entry

A normal entry needs no test, as `cargo test -p purgd-core` checks them all. Write one in `crates/purgd-core/tests/` for:

- an entry with `variable`, `known` or `user-dir`: the moved folder is found, and nothing next to it;
- an entry inside a protected folder: all around it stays protected;
- something only the user can replace, such as AI models: add its path to `what_the_user_chose_or_made_needs_a_look`;
- a `[leftover]` entry, or anything that needs new code.

## Pull requests

Run this first. For `cargo deny`, install it once with `cargo install cargo-deny`.

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check
```

- **One topic each,** with what you changed, why, and how you tested it.
- **Commit messages** follow [Conventional Commits](https://www.conventionalcommits.org/), such as `fix(walker): count hardlinks once`.
- **Add a line to the [changelog](CHANGELOG.md)** under Unreleased if users will notice the change.
- **AI tools are welcome.** You answer for every line you send.

By contributing, you agree to the [Code of Conduct](CODE_OF_CONDUCT.md) and to the [GPL-3.0-or-later](LICENSE) for your work.
