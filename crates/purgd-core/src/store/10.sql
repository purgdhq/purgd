-- One row about new versions of purgd: when it last looked for one and last told the user, and the
-- newest that it found.
CREATE TABLE releases (looked INTEGER NOT NULL, told INTEGER NOT NULL, newest TEXT NOT NULL);
INSERT INTO releases VALUES (0, 0, '');
