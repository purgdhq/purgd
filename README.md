<div align="center">

<img src="docs/images/logo.svg" alt="" width="72">

# purgd

**Clean system. No surprises.**

A disk cleaner for Linux that explains before it cleans.

[Website](https://purgdhq.github.io/) &nbsp; [Docs](https://purgdhq.github.io/docs/) &nbsp; [What’s new](https://purgdhq.github.io/whats-new/)

<img src="docs/images/scan.png" alt="purgd scan: a short list of what takes space, with what is safe already ticked" width="640">

</div>

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/purgdhq/purgd/main/install.sh | sh
```

No sudo needed. Then run `purgd scan`. It only looks, and changes nothing.

You can also [read the script first or build it yourself](#other-ways-to-install).

## How it works

### 1. Look

`purgd scan` shows what takes space. Only what is safe starts ticked.

Use `purgd scan .` for just the folder you are in. USB and network drives are left out.

### 2. Ask

Press Enter on an item, or name it. purgd says what it is, and what happens if it goes.

<img src="docs/images/explain.png" alt="purgd explain npm: what the npm cache is, and what happens if it goes" width="640">

### 3. Clean

You see what goes and its size. Nothing moves until you say yes.

<img src="docs/images/clean.png" alt="purgd clean: three items with their sizes, and the question before they move" width="640">

### 4. Undo

Everything goes to your Trash. Bring it back, or delete it for good to free the space.

<img src="docs/images/trash.png" alt="purgd trash: the items that purgd moved, ready to restore" width="640">

## What the colours mean

| | Meaning | Ticked for you? |
|---|---|---|
| **Safe** (green) | Comes back by itself, such as a package cache | Yes |
| **Needs a look** (amber) | You may still need it, such as build output or an old installer | Never |
| **Unknown** (white) | purgd can't tell, such as your own folders | Never |

Apps, system files and private folders such as `~/.ssh` always stay.

## Commands

| Command | What it does |
|---|---|
| `purgd scan` | Shows what takes space, to choose and clean |
| `purgd explain <item>` | Says what an item is, and what happens if it goes |
| `purgd clean` | Cleans from your last scan, after you say yes |
| `purgd trash` | Restores what purgd moved, or deletes it for good |
| `purgd history` | Shows what was cleaned, and when |
| `purgd remove slack` | Removes an app, and shows what belongs to it |
| `purgd update` | Gets the newest purgd, after a question |
| `purgd rules` | Shows [your own rules](#your-own-rules) |

`purgd <command> --help` shows the options. For scripts, `purgd clean -y` moves only what is Safe without asking, and `--json` works with every command.

## Your own rules

Write them in `~/.config/purgd/rules.toml`, then run `purgd rules check`.

```toml
# Never touch this folder.
[[entry]]
path = "~/dev/my-app"
protect = true

# Safe to clean after 30 days without a change.
[[entry]]
name = "Old exports"
path = "~/exports"
verdict = "safe"
older-than-days = 30
```

## Safety

- **Scanning changes nothing.**
- **Cleaning only moves things to the Trash,** and only from your home folder.
- **Every item is checked again right before it moves.** If it changed or a program is using it, it stays.
- **Local first.** Your files and what purgd finds stay on your computer. No account, no telemetry.

Every safety rule has a test that tries to break it. [See how](docs/ARCHITECTURE.md#where-each-safety-rule-is-enforced).

## Other ways to install

**Read the script first.** It downloads purgd, checks it, and puts it in `~/.local/bin`.

```sh
curl -fsSLO https://raw.githubusercontent.com/purgdhq/purgd/main/install.sh
less install.sh
sh install.sh
```

**Build it yourself.** You need [Rust](https://rustup.rs) and a C compiler such as `gcc`.

```sh
git clone https://github.com/purgdhq/purgd
cd purgd
cargo build --release
./target/release/purgd scan
```

**Update.** Run `purgd update`. purgd tells you when there is a new version, and `PURGD_NO_UPDATE_CHECK=1` turns that off.

**Uninstall.** Delete `~/.local/bin/purgd`. Your rules are in `~/.config/purgd`, and the history is in `~/.local/share/purgd`.

## Help out

purgd is new. If something looks odd, [tell us](https://github.com/purgdhq/purgd/issues/new/choose). To add an app that purgd doesn't know yet, start with [CONTRIBUTING.md](CONTRIBUTING.md).

Free and open source, [GPL-3.0-or-later](LICENSE).
