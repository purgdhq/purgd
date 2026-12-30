-- So that `purgd explain` can show it without another scan.
ALTER TABLE saved_scans ADD COLUMN no_row TEXT NOT NULL DEFAULT '';
