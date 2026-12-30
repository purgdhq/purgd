# AGENTS.md

Rules for anyone working on purgd — people and AI coding agents alike. Read this before changing code.

## What purgd is

A Linux disk cleaner that explains before it cleans. One Rust engine, used by a CLI and a Tauri desktop app. Free and open source.

## Safety rules (non-negotiable)

These protect users' data. A change that weakens any of them needs an explicit decision from the maintainer first.

1. **Scanning never changes anything.** No writes, moves, renames, permission changes or deletes during a scan. The only write is purgd's own database.
2. **Cleaning moves to the Trash**, implemented by purgd itself per the freedesktop Trash spec (no `gio`). Permanent deletion exists only for items already in the Trash, and always asks first. `purgd remove` also removes the app itself with its own package tool. That can't be undone, and the question says so.
3. **Keep and Protected items are never cleaned.** Review items need the user to open and confirm them. Two exceptions can be ticked straight in the list, and never start ticked: build output that can be made again (`tick-in-list` in the catalog), and single files in Downloads, which their name explains. Downloads itself never goes whole. What purgd doesn't know (Unknown) is never offered: it never starts ticked, a tick on another item never ticks it, and it only goes after its own card was open in this list, its own tick and the yes. These never go whole: the home folder, main folders such as Documents, the folders that apps keep their data in, every hidden folder right in the home, and whatever has something Protected inside. What apps keep in hidden folders can't be ticked at any depth. One exception: an older version of a tool, such as Node.js, while no default, project file or environment names it. The folder around it stays. `--yes` applies to Safe items only. In `purgd remove`, what belongs to the app can be ticked, also in hidden folders. Its settings and data never start ticked, and what is Protected stays.
4. **Re-check at the moment of cleaning:** the path still matches the scan, is inside the allowed root, has no symlink anywhere in it, is on the same filesystem, is not a protected location, and no program that can be checked has files open in it (programs that can't be checked, such as `systemd --user`, are in `purgd explain`: their number and one example, and with `-v` all names). Any failed check aborts that item with a plain-language reason.
5. **Never follow symlinks; count hardlinks once; walk each filesystem separately.** Internal system filesystems (`/`, a separate `/home`, btrfs subvolumes) are each scanned as their own root and never double-counted. External, network and container mounts, and virtual filesystems (`/proc`, `/sys`, `/dev`, `/run`), are skipped unless the user opts in per mount.
6. **Never list the contents of sensitive locations** (`~/.ssh`, `~/.gnupg`, keyrings, browser profiles, password stores). Size only.
7. **Never execute anything found on disk.** Files are data. No shell interpolation; subprocesses get a fixed argv. The only programs that purgd starts are the system's package tools, `pkexec`, `pkttyagent` and `curl`, by their full path, with fixed arguments and names that it has checked. The one script is purgd's own `install.sh`, built into it, and only for `purgd update` after a yes.
8. **Root only through polkit**, via fixed, named actions, and with `pkexec` to remove exactly the packages that the question showed. The password never reaches purgd. No free-form commands, no `sudo` from the app, no root GUI. The privileged scanner is read-only.
9. **Local first.** No telemetry and no account. The only network use is to look for a new version and to download it. Crash reports, if ever added, are opt-in.
10. **Every clean, restore and Trash deletion is logged** with what, when, and how many bytes. The one exception: when the disk is full, a Trash deletion may go ahead before its start is logged, because deleting is the only way to make room. purgd warns when that happens, and logs the end if it can.
11. **User rules never outrank these rules.** They live in `rules.toml` in the purgd config folder (`$XDG_CONFIG_HOME/purgd`, default `~/.config/purgd`), can only reach inside the user's own home folder, cannot make sensitive or Protected locations cleanable, and cannot run commands. If any rule protects a path, nothing cleans it.

## Architecture

- `purgd-core` — walker, catalog, assessment, store, cleanup. All safety checks live here, once.
- `purgd` — the CLI. Thin: parses arguments, calls core, prints.
- `purgd-app` (planned) — Tauri. Typed commands into core; minimal capability allowlist; no shell plugin; no file paths accepted from the UI without core validation.
- `purgd-helper` (planned) — privileged, read-only scanner reached over D-Bus, authorized by polkit.

The CLI and the app must never implement their own cleanup logic; both call core.

## Code

- Rust stable, edition 2024. `cargo fmt` and `cargo clippy -- -D warnings` must pass.
- No `unsafe`, except the one isolated module for the FIEMAP ioctl behind a safe function. Any other `unsafe` needs the maintainer's decision.
- Small, deep modules; no speculative abstraction or config for fixed values.
- Errors are values with user-facing messages that say what to do next.
- The catalog is data (one entry per known location), not code paths.
- Comments explain why, not what.
- Fix limitations properly. A comment never stands in for a fix ("revisit later", "known limit", "can't handle X"). If a real fix isn't possible yet, raise it with the maintainer instead of committing the workaround.

## Tests

- Every catalog rule has a test.
- Every safety rule above has a test that tries to break it (symlink escapes, `..`, other filesystems, open files, protected paths, Keep items).
- Fixture filesystems are generated in temp dirs; tests never touch the real home folder.
- Run `cargo test` before every commit.

## UI and copy

### Words

- Simple and calm: only what is needed to decide. Short sentences, plain words: "build output", "moved to Trash". Never "junk", "boost", "optimize".
- The name is always lowercase: purgd, also at the start of a sentence.
- No "·" separators between pieces of text: use words, commas or layout.
- What can't be ticked says why, in a plain sentence on its card.

### Signs and colours

- Each sign has one meaning, with two spaces after it: ✓ done, ✕ failed, ! look here, ? a question, ● a verdict, · not started yet, ▶ a folder that opens, ▼ an open one.
- [✓] and [ ] are ticked and not, [-] is ticked in part. [!] is not ticked and needs a look: it is amber, and so is its [✓].
- Green only ever means safe. What purgd doesn't know has a white box. What can't be ticked itself has none.
- Destructive buttons are red, and always confirm with the exact size and path.

### Screens

- A picture that changes is replaced in one write and never wiped in between. Its lines keep their places. The last state of every step is shown, however short it was, and nothing waits for a picture.
- A result or an error starts at the very left with its sign, right below the command. What belongs to it is three cells in. Text that wraps lines up with its own first line.
- At most one hint per screen, only for a real next step that people couldn't guess. It is one line and the last thing on the screen, except for the notice below: a green bar, a short label with the exact number, then the command. For example "┃ You can free 5.6 GB with purgd clean".
- If there is a new version, two lines after every command say so, below the hint: "A new purgd is out: 0.3.0 → 0.3.1" and "To update, run: purgd update".
- In a list, the dim line with the keys comes before the hint. With nothing ticked the green line is empty, but keeps its place.
- Back/forward and reload restore the exact view.

### Lists

- `scan` and `clean` show the same list, with only the Safe items ticked. At most three columns: size, item and when. A name never shifts.
- A new list starts with what is safe, then what needs a look, then the others. Whatever it is sorted by, the largest is first among equal ones, and what was changed "last week" is equal. The titles say which: "Item, safest first", or ↓ at Size or at Last changed.
- `remove` has the same list, with the app first and then what belongs to it. Its column is "What belongs to it", or "App" if there are several.
- In the list of the whole computer, a row is something to tick or to open. What purgd doesn't know has a row from 1 % of what was scanned. All else is one line at the end, with its size, and is in `purgd explain`: what stays, and why. In one folder everything large has a row, also what can't go.
- One folder is open at a time, next to those that it is in. ▶ or ▼ is right before its name, and what is in it has a dim │.
- Where there is more, a dim ↑ is at the right end of the first row that is shown, and ↓ at the end of the last one, in every list and question.
- A dim line below says more about the row that you are on. The Trash is named beside the line of the scan, or right below it.
- A saved scan only says where to look. A list says how old its scan is, with ! after an hour.

### Questions

- The question about a clean, a restore or a deletion shows only what goes: size and name, the largest first, all of it within reach of ↑↓. Its buttons are on a line of their own, with the keys below.
- After a yes those rows keep their places and get ✓. The last picture stays as a record, no taller than the window: what failed with its reason, then what is done, then the result. A list is never printed again.
- Of what failed, at most three are shown with their reason, then "N more stayed".
- A no or Ctrl+C at a question removes the picture and leaves one line at most, without a hint. A signal that ends purgd removes it too.

### Keys

- The same in every list of items: ↑↓ move, → and ← open and close, Space ticks, Enter explains, s sorts (safest, largest, oldest), c cleans, r scans again, Esc goes back, q leaves.
- In the Trash, r restores, d deletes for good, s sorts (moved, size), and → only shows what is in a folder.
- Only while a question is open, ←→ choose and Enter confirms. Before a clean, Esc goes back to the list, and Cancel leaves purgd.

## Git

- Small commits using [Conventional Commits](https://www.conventionalcommits.org/): `type(scope): summary`, lowercase, imperative, no trailing period.
  - Types: `feat`, `fix`, `refactor`, `perf`, `test`, `docs`, `build`, `ci`, `chore`.
  - Scopes (optional): the crate or area, e.g. `core`, `cli`, `fixtures`, `catalog`, `walker`, `trash`.
  - Breaking changes: `!` after the type and a `BREAKING CHANGE:` footer.
  - Example: `feat(walker): count hardlinks once`
- Never commit secrets or user data.
- Don't push or open PRs unless asked.
