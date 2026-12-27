-- The name in the Trash. `clean` is a move to the Trash, so only `delete` frees space.
ALTER TABLE actions ADD COLUMN name BLOB;
