-- The list of a clean comes from the saved scan alone, so it has all that the list shows.
DROP TABLE places;
DELETE FROM saved_scans;
-- JSON.
ALTER TABLE saved_scans ADD COLUMN found TEXT NOT NULL DEFAULT '';
