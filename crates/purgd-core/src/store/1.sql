-- Paths and names are blobs, because they don't have to be UTF-8.
CREATE TABLE scans (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    started INTEGER NOT NULL, finished INTEGER NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('done', 'stopped', 'failed')),
    -- Of all roots. Added after the folders.
    disk INTEGER, apparent INTEGER, files INTEGER, newest INTEGER,
    -- How many there were, as older scans only keep this row.
    folders INTEGER NOT NULL, large_files INTEGER NOT NULL, projects INTEGER NOT NULL,
    boundaries INTEGER NOT NULL, subvolumes INTEGER NOT NULL, unreadable INTEGER NOT NULL
);

CREATE TABLE folders (
    scan INTEGER NOT NULL REFERENCES scans ON DELETE CASCADE,
    -- `parent` is NULL for a root, and `name` is then the whole path.
    folder INTEGER NOT NULL, parent INTEGER, name BLOB NOT NULL,
    disk INTEGER NOT NULL, apparent INTEGER NOT NULL, files INTEGER NOT NULL, newest INTEGER NOT NULL,
    sensitive INTEGER NOT NULL,
    device INTEGER NOT NULL, inode INTEGER NOT NULL,
    PRIMARY KEY (scan, folder)
) WITHOUT ROWID;
CREATE INDEX folders_by_parent ON folders (scan, parent);

CREATE TABLE large_files (
    scan INTEGER NOT NULL REFERENCES scans ON DELETE CASCADE,
    path BLOB NOT NULL,
    disk INTEGER NOT NULL, modified INTEGER NOT NULL,
    device INTEGER NOT NULL, inode INTEGER NOT NULL,
    PRIMARY KEY (scan, path)
) WITHOUT ROWID;

CREATE TABLE projects (
    scan INTEGER NOT NULL REFERENCES scans ON DELETE CASCADE,
    folder INTEGER NOT NULL,
    -- Separated by spaces.
    markers TEXT NOT NULL,
    PRIMARY KEY (scan, folder)
) WITHOUT ROWID;

CREATE TABLE paths (
    scan INTEGER NOT NULL REFERENCES scans ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('boundary', 'subvolume', 'unreadable')),
    path BLOB NOT NULL,
    PRIMARY KEY (scan, kind, path)
) WITHOUT ROWID;

-- Every clean, restore and Trash deletion. Not tied to a scan, so never pruned.
CREATE TABLE actions (
    id INTEGER PRIMARY KEY,
    time INTEGER NOT NULL,
    what TEXT NOT NULL CHECK (what IN ('clean', 'restore', 'delete')),
    path BLOB NOT NULL,
    bytes INTEGER NOT NULL,
    result TEXT NOT NULL
);
