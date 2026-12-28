## What and why

<!-- What this changes, and the issue it closes (Closes #123). -->

## How it was tested

<!-- Commands you ran, fixtures you added, the distribution and filesystem you tried it on. -->

## Checklist

- [ ] `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` and `cargo deny check` pass
- [ ] Safety-related code has tests, and so do the catalog entries that need their own (see CONTRIBUTING.md)
- [ ] No safety rule in AGENTS.md is weakened (or the maintainer agreed in the linked issue)
- [ ] Commits follow Conventional Commits
- [ ] CHANGELOG.md updated under Unreleased, if users will notice the change
