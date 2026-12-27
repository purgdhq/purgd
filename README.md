# purgd

[![CI](https://github.com/purgdhq/purgd/actions/workflows/ci.yml/badge.svg)](https://github.com/purgdhq/purgd/actions/workflows/ci.yml)
[![License: GPL v3+](https://img.shields.io/badge/license-GPL--3.0--or--later-blue.svg)](LICENSE)

**Clean system. No surprises.**

purgd is a disk cleaner for Linux that explains before it cleans:
1. It finds what is using your disk.
2. It tells you what each item is, what happens if it goes, and whether it comes back.
3. It cleans only what you approve, by moving it to the Trash, never by deleting it outright.

It's free and open source (GPL-3.0-or-later), Linux only, and works entirely offline.

> **Status: early development, not released yet.** The engine (scanning, explaining, safe cleaning with its own Trash) works and is tested. The command-line interface is being built now. A desktop app comes later. Please don't use it on data you can't afford to lose until the first release.

## What it looks like

```console
$ purgd scan
✓ Scanned 412 GB in 2.1 s

 Your home folder

  Safe to clean      6.8 GB   12 items
  Needs a look       3.1 GB    4 items
  Kept               402 GB   your files, apps, private folders

  Biggest safe items
    2.4 GB  Flatpak download cache   ~/.var/app/…/cache
    1.1 GB  npm cache                ~/.npm/_cacache
    255 MB  uv cache                 ~/.cache/uv
    and 9 more · purgd scan --all

Next  purgd clean   shows the plan first; nothing moves until you say yes
```

```sh
purgd scan              # what takes space, grouped by how safe it is
purgd explain uv        # what one item is, and what happens if it goes
purgd clean             # the plan, then confirm, then move to the Trash
purgd clean --yes       # move all Safe items without asking
purgd trash             # see, restore or delete what purgd moved
```

## How it decides

Every item gets one verdict:

| Verdict | Meaning | Cleaned by `--yes`? |
|---|---|---|
| **Safe** | Recreated automatically, such as package caches. Any condition ("only when the app isn't running") is one purgd checks itself. | Yes |
| **Needs a look** | Only you can judge, such as build output or old downloads. You open it and confirm it first. | Never |
| **Keep** | Your files and the apps you use. | Never |
| **Protected** | System and private locations such as `~/.ssh`. Never cleaned, never listed. | Never |

## Safety

purgd moves and deletes files, so its safety rules are strict and every one is tested:

- **Scanning never changes anything.**
- **Cleaning moves to the Trash.** purgd implements the freedesktop Trash itself, so items show up in your file manager's Trash and can be restored from there.
- **Every item is checked again at the moment it moves:**
  - it's the same folder that was scanned;
  - there's no symlink anywhere in its path;
  - it's on the same drive;
  - it's not protected;
  - no program has files open in it.
- **Exact sizes.** Files with several names are counted once, and space shared through btrfs or XFS copies isn't counted as freed.
- **Never follows symlinks, never lists private folders, never runs anything found on disk.**
- **Local only:** no network, no telemetry, no account.

The full list is in [AGENTS.md](AGENTS.md#safety-rules-non-negotiable).

## Building from source

You need Rust stable on Linux.

```sh
git clone https://github.com/purgdhq/purgd
cd purgd
cargo build --release
./target/release/purgd scan
```

## Contributing

Contributions are welcome, especially new catalog entries for apps and tools purgd doesn't know yet. Start with [CONTRIBUTING.md](CONTRIBUTING.md). Report security problems privately: see [SECURITY.md](SECURITY.md).

## Documentation

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): how the code is organised and where the safety checks live
- [docs/README.md](docs/README.md): design notes and the roadmap
- [CHANGELOG.md](CHANGELOG.md): what changed in each release

## License

[GPL-3.0-or-later](LICENSE).
