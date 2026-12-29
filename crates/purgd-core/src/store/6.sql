-- Where the items of the newest scans are, to look there again. Nothing about them is kept, as it
-- can be different by then.
CREATE TABLE saved_scans (
    -- The folder that was scanned. Empty for everything.
    folder BLOB PRIMARY KEY,
    time INTEGER NOT NULL,
    -- What purgd knew then. With new rules or a newer purgd there can be more places.
    knowledge INTEGER NOT NULL,
    -- JSON. Only a scan of everything can tell.
    hidden TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE places (
    folder BLOB NOT NULL,
    path BLOB NOT NULL,
    PRIMARY KEY (folder, path)
) WITHOUT ROWID;
