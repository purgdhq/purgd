<div align="center">

<img src="docs/images/logo.svg" alt="" width="104">

# purgd

**Clean system. No surprises.**

A disk cleaner for Linux that explains before it cleans.

[![CI](https://github.com/purgdhq/purgd/actions/workflows/ci.yml/badge.svg)](https://github.com/purgdhq/purgd/actions/workflows/ci.yml)
[![License: GPL v3+](https://img.shields.io/badge/license-GPL--3.0--or--later-blue.svg)](LICENSE)

<img src="docs/images/scan.png" alt="purgd scan: what is safe to clean, what needs a look, and the biggest safe items" width="820">

</div>

> **0.1, for testers.** purgd works and is tested, but it hasn't met many real machines yet. Cleaning only moves things to the Trash, so you can undo it. Please [report anything odd](https://github.com/purgdhq/purgd/issues/new/choose).

## Why purgd

Most cleaners show a big number and a button. purgd tells you what each item is first.

- **It explains.** For every item: what it is, what happens if it goes, and whether it comes back.
- **It asks.** You see the plan and the exact size before anything moves.
- **It can be undone.** Cleaning moves items to your Trash, the same one your file manager uses.
- **It stays on your machine.** No network, no telemetry, no account.

## How it works

### 1. See what takes space

`purgd scan` sorts what it finds into **Safe to clean**, **Needs a look** and **Kept** (the picture at the top).

### 2. Understand one item

`purgd explain` tells you what an item is and what happens if you remove it.

<img src="docs/images/explain.png" alt="purgd explain: what the npm cache is, what happens if it is removed, and that it comes back" width="820">

### 3. Clean what you choose

`purgd clean` shows the plan with every item and its size. Nothing moves until you say yes.

<img src="docs/images/clean.png" alt="purgd clean: the plan with each item ticked, and the question before anything moves" width="820">

### 4. Change your mind

`purgd trash` lists what purgd moved. Bring anything back, or free the space for good.

<img src="docs/images/trash.png" alt="purgd trash: the items purgd moved, ready to restore or delete" width="820">

## What it scans

- **Scanned:** the drive your system is on, your home folder unless it's on a network drive, and `/home`, `/var`, `/opt`, `/srv`, `/usr` and `/boot` if they have drives of their own.
- **Left out:** USB and network drives, containers, and any other separate drive, such as an internal one at `/data`.

purgd cleans only inside your home folder. For the rest, it shows the command if there is one.

## Commands

| Command | What it does |
|---|---|
| `purgd scan` | Shows what takes space, grouped by how safe it is to clean |
| `purgd explain <item>` | Explains one item, and what happens if it goes |
| `purgd explain hidden` | Says where used space is that no file accounts for |
| `purgd clean` | Shows the plan, asks, then moves the chosen items to the Trash |
| `purgd clean --yes` | Moves every Safe item without asking. Never touches Needs a look |
| `purgd trash` | Lists what purgd moved, to restore or delete for good |
| `purgd history` | Shows every clean, restore and delete, with sizes |
| `purgd rules` | Shows your own rules. `purgd rules check` finds mistakes in them |

Sizes on screen are rounded to be easy to read, and every one is exact underneath. Add `--json` to any command for output other programs can read, with sizes in bytes. Piped output is plain text.

## How it decides

Every item gets one verdict.

| Verdict | Meaning | Cleaned by `--yes`? |
|---|---|---|
| **Safe** | Recreated automatically, such as package caches. Any condition, like "only when the app isn't running", is one purgd checks itself. | Yes |
| **Needs a look** | Only you can judge, such as build output or old downloads. You open it and confirm it first. | Never |
| **Keep** | Your files and the apps you use. | Never |
| **Protected** | System and private locations such as `~/.ssh`. Never cleaned, never listed. | Never |

### Your own rules

Put them in `~/.config/purgd/rules.toml`. This one protects a folder and everything in it, so purgd never offers its build output:

```toml
[[entry]]
path = "~/dev/my-app"
protect = true
```

This one makes a folder of your own Safe once nothing in it has changed for 30 days:

```toml
[[entry]]
name = "Old exports"
path = "~/exports"
verdict = "safe"
older-than-days = 30
```

`purgd clean --yes` moves what is Safe without asking. Use `verdict = "review"` if you want to look first. `safe-if` also becomes Needs a look in your own rules, because purgd can't check your condition.

Rules only reach inside your home folder, and can never make a private or protected location cleanable. `purgd rules` shows what each rule covers, and `purgd rules check` finds mistakes.

## Safety

purgd moves files, so it holds itself to strict rules. Every one has a test that tries to break it.

- **Scanning never changes anything.**
- **Cleaning moves to the Trash.** Deleting for good happens only in the Trash, and always asks first.
- **Every item is checked again at the moment it moves.** It must still be the same folder, inside your home, on the same drive, with no symlink in its path, not protected, and not in use by a running program.
- **Exact sizes.** Files with several names count once, and space shared through btrfs or XFS copies isn't counted as freed.
- **Private folders stay private.** purgd sizes `~/.ssh`, keyrings and browser profiles without listing what is inside.
- **Nothing found on disk is ever run.**
- **Every action is logged,** so `purgd history` shows what moved, when, and how much.

How each rule is enforced and tested is in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md#where-each-safety-rule-is-enforced).

## Install

One command installs purgd for your user, with no sudo:

```sh
curl -fsSL https://raw.githubusercontent.com/purgdhq/purgd/main/install.sh | sh
```

It downloads the build for your machine from GitHub, checks it against its checksum and puts it in `~/.local/bin`. To read the script first:

```sh
curl -fsSLO https://raw.githubusercontent.com/purgdhq/purgd/main/install.sh
less install.sh
sh install.sh
```

To uninstall, delete `~/.local/bin/purgd`.

### From source

You need Linux, [Rust](https://rustup.rs) stable and a C compiler, such as `gcc`:

```sh
git clone https://github.com/purgdhq/purgd
cd purgd
cargo build --release
./target/release/purgd scan
```

## Roadmap

- [x] Scanning, explaining and cleaning in the terminal
- [x] More locations: old Snap versions, unused Flatpak runtimes, old kernels
- [x] First release for testers
- [ ] System items through a safe, read-only helper
- [ ] A desktop app

## Contributing

Contributions are welcome, especially entries for apps and tools purgd doesn't know yet. Start with [CONTRIBUTING.md](CONTRIBUTING.md). To report a security problem, see [SECURITY.md](SECURITY.md).

More: [how the code is organised](docs/ARCHITECTURE.md), [the roadmap](docs/ROADMAP.md) and the [changelog](CHANGELOG.md).

## License

purgd is free software under the [GPL-3.0-or-later](LICENSE).
