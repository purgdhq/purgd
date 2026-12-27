# Branding

- **Name:** purgd — always lowercase, also at the start of a sentence.
- **Pronunciation:** "purged".
- **Why the d:** the Unix daemon convention (sshd, systemd). purgd is a system tool that can also run on a schedule.
- **Tagline:** Clean system. No surprises.
- **Alternative tagline:** The cleanup daemon for Linux.

## Voice

- Calm and exact. Say what an item is and what happens if it goes; never "junk", "boost" or "optimize".
- Plain words over jargon: "build output", not "artifacts"; "moved to Trash", not "purged".
- The name is bold; the product is careful. Copy should always reassure: preview first, Trash not delete.

## Commands

```sh
purgd scan            # show what can be cleaned
purgd clean           # preview, then confirm
purgd clean --yes     # skip the confirmation (Safe items only)
purgd schedule weekly
```

## Name availability (checked 2026-12-27)

- crates.io, npm, Ubuntu archive: free. Web search: no software by that name.
- github.com/purgd: an existing account, so the project lives at github.com/purgdhq/purgd.
- Domain: decided later. Not yet checked: trademarks, Flathub, AUR.
