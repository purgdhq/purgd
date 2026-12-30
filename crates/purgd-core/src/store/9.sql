-- Apps can be removed too. What was allowed in a column can only change with a new table.
CREATE TABLE new_actions (
    id INTEGER PRIMARY KEY,
    time INTEGER NOT NULL,
    what TEXT NOT NULL CHECK (what IN ('clean', 'restore', 'delete', 'remove')),
    path BLOB NOT NULL,
    bytes INTEGER NOT NULL,
    result TEXT NOT NULL,
    name BLOB,
    item TEXT,
    run INTEGER NOT NULL DEFAULT 0,
    next TEXT NOT NULL DEFAULT '',
    command TEXT NOT NULL DEFAULT '',
    -- JSON about an app that was removed, to find later what it left.
    app TEXT
);
INSERT INTO new_actions
    SELECT id, time, what, path, bytes, result, name, item, run, next, command, NULL FROM actions;
DROP TABLE actions;
ALTER TABLE new_actions RENAME TO actions;
