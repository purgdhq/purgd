-- What the user can do about a failure. It was at the end of `result`, after a space.
ALTER TABLE actions ADD COLUMN next TEXT NOT NULL DEFAULT '';
ALTER TABLE actions ADD COLUMN command TEXT NOT NULL DEFAULT '';

-- This one is followed by where the mistake is.
UPDATE actions SET result = error, next = substr(result, length(error) + 2)
FROM (SELECT 'Your rules can''t be used, so nothing is cleaned until this is fixed.' AS error)
WHERE substr(result, 1, length(error) + 1) = error || ' ';

-- All others that there were. A text that has none of them stays whole.
UPDATE actions SET result = substr(result, 1, length(result) - length(known) - 1), next = known
FROM (
    SELECT 'Close it, then run again.' AS known
    UNION ALL SELECT 'Close them, then run again.'
    UNION ALL SELECT 'Check that it exists and that you are allowed to read it.'
    UNION ALL SELECT 'Use the real path instead.'
    UNION ALL SELECT 'Create that first.'
    UNION ALL SELECT 'Move it out yourself.'
    UNION ALL SELECT 'List the Trash again.'
    UNION ALL SELECT 'Scan again.'
    UNION ALL SELECT 'Check who owns it and its folder.'
    UNION ALL SELECT 'Check its permissions.'
)
WHERE next = '' AND substr(result, -length(known) - 1) = ' ' || known;
