<div align="center">

<img src="docs/images/logo.svg" alt="" width="104">

# purgd

**Clean system. No surprises.**

A disk cleaner for Linux that explains before it cleans.

[![CI](https://github.com/purgdhq/purgd/actions/workflows/ci.yml/badge.svg)](https://github.com/purgdhq/purgd/actions/workflows/ci.yml)
[![License: GPL v3+](https://img.shields.io/badge/license-GPL--3.0--or--later-blue.svg)](LICENSE)

<img src="docs/images/scan.png" alt="purgd scan: what is safe to clean, what needs a look, what purgd doesn't know, and one list of it all, the largest first" width="820">

[Website](https://purgdhq.github.io/) &nbsp; [Docs](https://purgdhq.github.io/docs/) &nbsp; [What’s new](https://purgdhq.github.io/whats-new/)

</div>

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/purgdhq/purgd/main/install.sh | sh
```

This installs purgd for your user, with no sudo. Then run `purgd scan`. It only looks, and changes nothing.

You can also [read the script first or build from source](#other-ways-to-install).

> **Early release.** purgd is well tested, but hasn't met many real machines yet. Please [report anything odd](https://github.com/purgdhq/purgd/issues/new/choose).

## Why purgd

Most cleaners show a big number and a button. purgd tells you what each item is first.

- **It explains.** For every item: what it is and what happens if it goes.
- **It asks.** You see the plan and the exact size before anything moves.
- **It can be undone.** Cleaning moves items to your Trash, the same one your file manager uses.
- **It stays on your machine.** No network, no telemetry, no account.

## How it works

### 1. See what takes space

`purgd scan` lists what takes the most space, whatever it is (the picture at the top). Only what is **Safe** starts ticked. What purgd doesn't know is **Unknown**, and you decide about it.

Move with ↑↓, open a folder with →, tick with Space, sort with `s`, and clean with `c`.

Working on a project? `purgd scan .` looks only at the folder you are in.

### 2. Understand one item

Press Enter on an item, or run `purgd explain npm`. It tells you what the item is and what happens if you remove it. `purgd explain` alone shows what stays, and why.

<img src="docs/images/explain.png" alt="purgd explain: what the npm cache is and what happens if it is removed" width="820">

### 3. Clean what you choose

`purgd clean` uses your last scan, so it doesn't scan twice. It shows what goes and asks. Esc opens the list, to change what is ticked. Every item is checked again first, and nothing moves until you say yes.

<img src="docs/images/clean.png" alt="purgd clean: what goes, with sizes, and the question before anything moves" width="820">

### 4. Change your mind

`purgd trash` lists what purgd moved. Bring anything back, or free the space for good.

<img src="docs/images/trash.png" alt="purgd trash: the items purgd moved, ready to restore or delete" width="820">

## What it finds

- **Caches** of package managers, browsers, editors and apps, from over 150 known locations.
- **Build output** in your projects, such as `target` and `node_modules`.
- **Old installers** in Downloads, and files there that you also have somewhere else.
- **AI models and Python environments**, also in folders you moved.
- **What other programs leave behind:** old Snap versions, unused Flatpak runtimes and old kernels, each with the command that removes it.
- **Hidden space** that no file accounts for, such as snapshots and deleted files that are still open.

### Where it looks

- **Included:** the drive your system is on, your home folder unless it's on a network drive, and `/home`, `/var`, `/opt`, `/srv`, `/usr` and `/boot` if they have drives of their own.
- **Left out:** USB and network drives, containers, and any other separate drive, such as an internal one at `/data`.

purgd cleans only inside your home folder. For the rest, it shows the command if there is one.

## Commands

| Command | What it does |
|---|---|
| `purgd scan` | Lists what takes space, to explain, choose and clean right there |
| `purgd scan <folder>` | The same for one folder, such as `.` or `~/dev` |
| `purgd explain` | Shows what stays, and why: in use, system and hidden space |
| `purgd explain <item>` | Explains one item, and what happens if it goes |
| `purgd explain hidden` | Says where used space is that no file accounts for |
| `purgd clean` | Shows what goes, from the last scan, asks, then moves it to the Trash |
| `purgd clean <item>` | Only this item, or this folder |
| `purgd clean -s` | Scans first, instead of using the last scan |
| `purgd clean -y` | Moves every Safe item without asking. Never anything else |
| `purgd trash` | Lists what purgd moved, to restore or delete for good |
| `purgd history` | Shows every clean, restore and delete, with sizes |
| `purgd rules` | Shows your own rules. `purgd rules check` finds mistakes in them |

Add `--json` to any command for exact sizes in bytes, in a form that scripts can read. Piped output is plain text.

## How it decides

Every item gets one verdict.

| Verdict | Meaning | Cleaned by `-y`? |
|---|---|---|
| **Safe** | Recreated automatically, such as package caches. Any condition, like "only when the app isn't running", is one purgd checks itself. | Yes |
| **Needs a look** | Only you can judge, such as build output or old downloads. It is never ticked for you, and most items have to be opened first. | Never |
| **Unknown** | What purgd doesn't know, such as your own folders. It can go to the Trash only after you opened its card and ticked it yourself. Main folders such as Documents never go whole. | Never |
| **Keep** | What has to stay, such as installed apps and their settings. | Never |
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

`purgd clean -y` moves what is Safe without asking. Use `verdict = "review"` if you want to look first. `safe-if` also becomes Needs a look in your own rules, because purgd can't check your condition.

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

## Other ways to install

### Read the script first

The installer downloads the build for your machine from GitHub, checks it against its checksum and puts it in `~/.local/bin`.

```sh
curl -fsSLO https://raw.githubusercontent.com/purgdhq/purgd/main/install.sh
less install.sh
sh install.sh
```

### From source

You need Linux, [Rust](https://rustup.rs) stable and a C compiler, such as `gcc`:

```sh
git clone https://github.com/purgdhq/purgd
cd purgd
cargo build --release
./target/release/purgd scan
```

### Uninstall

Delete `~/.local/bin/purgd`. Your rules are in `~/.config/purgd`, and the history is in `~/.local/share/purgd`.

## Contributing

Contributions are welcome, especially entries for apps and tools purgd doesn't know yet. Start with [CONTRIBUTING.md](CONTRIBUTING.md). Security problems go through [SECURITY.md](SECURITY.md), never a public issue.

See also [how the code is organised](docs/ARCHITECTURE.md), [what comes next](docs/ROADMAP.md) and [what changed](CHANGELOG.md).

## License

purgd is free software under the [GPL-3.0-or-later](LICENSE).
