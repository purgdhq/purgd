-- What had no row in the list wasn't saved, so older scans can't say it.
DELETE FROM places;
DELETE FROM saved_scans;
