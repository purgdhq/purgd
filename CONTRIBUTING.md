# Contributing

Thanks for helping. purgd moves people's files, so careful beats fast.

- **Found a bug?** [Open an issue](https://github.com/purgdhq/purgd/issues/new/choose). Leave out anything private.
- **purgd doesn't know a place?** [Add it](#catalog-entries). A good first contribution.
- **Something bigger?** Open an issue first.
- **A security problem?** Never in public. See [SECURITY.md](SECURITY.md).

## Start

You need Linux, [Rust](https://rustup.rs) stable and a C compiler such as `gcc`.

```sh
git clone https://github.com/purgdhq/purgd
cd purgd
cargo test --workspace
```

Read the [rules](AGENTS.md) before you change anything. [ARCHITECTURE.md](docs/ARCHITECTURE.md) shows where things are.

## Catalog entries

Every place that purgd knows is an entry in `crates/purgd-core/catalog.toml`. The top of that file explains each field.

```toml
[[entry]]
name = "Cargo packages"
kind = "Package caches"
path = "~/.cargo/registry"
verdict = "safe-if"
what = "Rust packages that Cargo downloaded"
if-removed = "Downloaded again on the next build. Until then you can't build without internet"
comes-back = true
condition = "Only when no Rust project is building"
```

`kind` is the group that it has in the list. Pick one that is there, or `none`.

Pick the most careful verdict that is true:

| Verdict | Use it when |
|---|---|
| `safe` | The app makes it again by itself |
| `safe-if` | The same, but only while a condition holds that purgd can check |
| `review` | Only the user can decide |
| `keep`, `protected` | It has to stay |

Link the app's docs or code that says what the folder is. `cargo test -p purgd-core` checks the entry.

## Pull requests

Run this first:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

One topic each. Say what you changed, why, and how you tested it. If users will notice, add a line to the [changelog](CHANGELOG.md). AI tools are welcome, but you answer for every line.

By contributing, you agree to the [Code of Conduct](CODE_OF_CONDUCT.md) and to the [GPL-3.0-or-later](LICENSE) for your work.
