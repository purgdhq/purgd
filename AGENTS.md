# AGENTS.md

Rules for everyone who works on purgd, people and AI agents.

## Safety rules (non-negotiable)

Weakening one needs the maintainer's yes first.

1. **Scanning never changes anything.** The only write is purgd's own database.
2. **Cleaning moves to the Trash**, by purgd itself. Only what is in the Trash can be deleted for good, and only after a question. `purgd remove` uses the app's own package tool, and its question says that this can't be undone. An AppImage goes to the Trash, and so does an app without a package tool that is in the home. What belongs to the system goes for good: an app without a package tool in `/usr/local` or `/opt`, package files, the system log, crash reports, old kernels, old snaps and unused Flatpak runtimes. The question says so.
3. **Only Safe items start ticked, and the apps named in `purgd remove`. `--yes` takes only those.**
   - Keep and Protected are never cleaned. The one exception is the profile of a browser, with its bookmarks and saved passwords, in `purgd remove` of that browser: it never starts ticked, `--yes` never takes it, the question says what is in it, and it goes to the Trash.
   - What can't be undone never starts ticked, and `--yes` never takes it, apart from the apps named in `purgd remove`.
   - Review and Unknown never start ticked. The user ticks them in the list, also all of it under one row at once. Of duplicates, one always stays.
   - The question names what is Unknown apart from the rest, right above the buttons, with its whole path.
   - Never whole: the home folder, main folders such as Documents and Downloads, the folders that apps keep data in, hidden folders in the home, and anything with something Protected inside.
   - Nothing that apps keep in hidden folders can be ticked, except an older version of a tool that no default, project or environment names, and in `purgd remove` what belongs to that app. Its settings and data never start ticked, and only go if the user picks them or "Remove everything" in the question.
4. **Check again right before each item moves:** same as in the scan, inside the allowed root, no symlink in the path, same filesystem, not protected, not open in a program. If a check fails, the item stays and purgd says why. Programs that can't be checked are named in `purgd scan -v`.
5. **Never follow symlinks, count hardlinks once, walk each filesystem separately.** External, network, container and virtual mounts are skipped unless the user names them.
6. **Never list private places** (`~/.ssh`, `~/.gnupg`, keyrings, browser profiles, password stores). Size only.
7. **Never run anything found on disk.** purgd only starts the system's package tools, `journalctl`, `rm` for crash reports and for apps without a package tool, `pkexec`, `pkttyagent` and `curl`, by full path, with fixed arguments and checked names, and never through a shell. Of snapd itself it only asks to remove old versions of snaps, exactly those in the question. The one script is its own built-in `install.sh`, for `purgd update` after a yes.
8. **Root only through polkit**, for fixed actions and exactly the packages, old snap versions, crash reports and apps in the question. An app without a package tool only goes from `/usr/local` or `/opt` if its folder has the name of the app, its menu entry starts a program in there, only root can change it, no package owns anything in it and nothing else uses it. No `sudo`. purgd never sees the password.
9. **Local first.** No telemetry, no account. The network is only for new versions of purgd.
10. **Every clean, restore, removal and deletion is logged**, before and after. Only when the disk is full may a Trash deletion go first, with a warning.
11. **User rules never outrank these.** They only reach inside the home, can't make a private or Protected place cleanable, and can't run commands. If any rule protects a path, it stays.

## Code

- All logic and every safety check is in `purgd-core`, once. The CLI only shows it.
- `cargo fmt`, `cargo clippy -- -D warnings` and `cargo test` pass before every commit.
- No `unsafe` outside `clean/fiemap.rs`.
- Small and lean: no code for later, no settings for fixed values.
- Fix the cause. A comment never excuses a workaround.
- Every safety rule has a test that tries to break it. Tests never touch the real home.

## Screens

- Short, plain words. The name is always lowercase. Never "junk", "boost" or "optimize", and no "·" between words.
- Green means safe, amber needs a look, red deletes.
- Lists start with what is safe, the largest first. Three columns at most.
- At most one hint, one line, at the end. Only a new version comes after it.
- Pictures change in place, and nothing jumps.
- A question shows exactly what goes, and its size. An error says what to do next.
- Keys do the same in every list, whatever the colour: Space ticks, → opens, ← closes, Enter explains, Esc goes back. What has no box can't be ticked.

## Git

- Small commits with [Conventional Commits](https://www.conventionalcommits.org/), such as `fix(walker): count hardlinks once`.
- Never commit secrets or user data. Don't push or open pull requests unless asked.
