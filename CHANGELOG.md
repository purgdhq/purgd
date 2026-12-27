# Changelog

All notable changes to purgd are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.1.0] - 2026-12-27

The first release, for testers.

### Added

- A read-only scanner that walks each system filesystem in parallel, counts hardlinked files once, never follows symlinks and sizes private folders without listing them.
- A built-in catalog of known locations with plain explanations, plus the user's own rules in `~/.config/purgd/rules.toml`.
- One exact "freed if cleaned" size per item, exact totals for any selection, and space shared through btrfs or XFS copies left out.
- purgd's own freedesktop Trash, with restore and permanent delete, and a log of every action.
- Cleaning plans with a check of every item again at the moment it moves.
- Older Snap versions that nothing uses any more, with their size and the command that removes them.
- Flatpak runtimes that no app needs, the same way.
- Old kernels on Debian and Ubuntu, never the running one or the two newest.
- The `purgd` command: `scan`, `explain`, `clean` (with `--yes` for Safe items only), `trash`, `history` and `rules`, with `--json`, `-v` and `-q`, plain output when piped, and layouts that fit narrow terminals.
- A one-line installer that checks the download against its checksum and needs no sudo.

[Unreleased]: https://github.com/purgdhq/purgd/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/purgdhq/purgd/releases/tag/v0.1.0
