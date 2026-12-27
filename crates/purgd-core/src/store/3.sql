-- What it was, for those that move to the Trash, and which run did it.
ALTER TABLE actions ADD COLUMN item TEXT;
ALTER TABLE actions ADD COLUMN run INTEGER NOT NULL DEFAULT 0;

-- What the user looked at and wants in the next plan. Only as long as it is the same.
CREATE TABLE reviewed (
    path BLOB PRIMARY KEY,
    device INTEGER NOT NULL, inode INTEGER NOT NULL,
    bytes INTEGER NOT NULL, newest INTEGER NOT NULL
) WITHOUT ROWID;
