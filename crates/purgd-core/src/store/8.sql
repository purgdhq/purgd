-- What had no row in the list, so that `purgd explain` can show it without another scan. Older scans
-- can't say it.
DELETE FROM places;
DELETE FROM saved_scans;
ALTER TABLE saved_scans ADD COLUMN no_row TEXT NOT NULL DEFAULT '';
