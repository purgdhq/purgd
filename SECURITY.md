# Security

purgd moves and deletes files, so a bug that lets it touch the wrong file is a security problem, not only a bug. That includes:
- a symlink or path trick that escapes a check;
- cleaning something Protected, Keep or sensitive;
- listing the contents of a private folder;
- running anything found on disk.

## Reporting

Please report privately through GitHub: **Security → Report a vulnerability** on [github.com/purgdhq/purgd](https://github.com/purgdhq/purgd/security/advisories/new). Don't open a public issue.

Say what you ran, what purgd did, and what it should have done. A fixture or the steps to make one helps most.

You'll get an answer within a week. Fixes are released as soon as they're ready, and reporters are credited unless they'd rather not be.

## Supported versions

Only the latest release gets fixes.
