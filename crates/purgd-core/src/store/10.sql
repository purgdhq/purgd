-- One row about new versions of purgd: when it last looked for one, and the newest that it found.
CREATE TABLE releases (looked INTEGER NOT NULL, newest TEXT NOT NULL);
INSERT INTO releases VALUES (0, '');
