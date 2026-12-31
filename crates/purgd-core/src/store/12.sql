-- One number is enough for what is in no row. The scans before didn't save it, so they go.
DELETE FROM places;
DELETE FROM saved_scans;
ALTER TABLE saved_scans DROP COLUMN no_row;
ALTER TABLE saved_scans ADD COLUMN rest_bytes INTEGER NOT NULL DEFAULT 0;
