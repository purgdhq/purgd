-- How the list of `purgd scan` and `purgd clean` is sorted. One row at most.
CREATE TABLE list_order (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    sorted_by TEXT NOT NULL CHECK (sorted_by IN ('largest', 'safest', 'oldest'))
);
