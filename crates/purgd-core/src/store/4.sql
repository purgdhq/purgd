-- Nothing read the full scans, and they listed all folders of the user.
DROP TABLE folders;
DROP TABLE large_files;
DROP TABLE projects;
DROP TABLE paths;
DROP TABLE scans;

-- For a chart of the disk over time. In bytes.
CREATE TABLE scans (
    time INTEGER NOT NULL,
    used INTEGER NOT NULL,
    safe INTEGER NOT NULL, review INTEGER NOT NULL, kept INTEGER NOT NULL
);
