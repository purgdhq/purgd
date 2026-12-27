# purgd

**Clean system. No surprises.**
*The cleanup daemon for Linux.*

purgd finds what is using your disk, explains what each item is and whether it is safe to remove, and cleans only what you approve — by moving it to the Trash, never by deleting it outright.

Free and open source (GPL-3.0-or-later). Linux only (for now). A command-line tool and a desktop app that share one engine.

> Status: planning. A private prototype came first; purgd is its rewrite as a Rust core, CLI and Tauri app. See [docs/PLAN.md](docs/PLAN.md).

## Example

```sh
purgd scan            # show what can be cleaned
purgd clean           # preview, then confirm
purgd clean --yes     # skip the confirmation (Safe items only)
purgd schedule weekly
```

## What makes it different

- **Every item explained.** A verdict (Safe, Conditional, Review, Keep) with the reasons: what it is, what comes back if you remove it, what depends on it.
- **Knows developer tools.** Build folders, package caches, toolchains, containers, and leftovers from apps you already removed.
- **Read-only scanning.** The scan never changes anything. Cleaning is a separate, explicit step.
- **Trash, not delete.** Everything purgd removes can be restored until you empty the Trash.
- **Local only.** No telemetry, no account, nothing leaves your machine.

## Development

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check        # needs cargo-deny
```

Run the tests as a normal user: root ignores the permissions some of them check.

## Docs

- [docs/PLAN.md](docs/PLAN.md) — roadmap and phases
- [docs/CORE-PLAN.md](docs/CORE-PLAN.md) — step-by-step build of the engine and CLI
- [docs/RESEARCH.md](docs/RESEARCH.md) — similar products and ideas worth taking
- [docs/ASSESSMENT.md](docs/ASSESSMENT.md) — prototype review: gaps, security, resources, features, user rules
- [docs/BRANDING.md](docs/BRANDING.md) — name, voice, taglines
- [AGENTS.md](AGENTS.md) — rules for anyone (human or AI) working on the code
