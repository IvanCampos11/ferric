-- How many versions per platform and channel a game keeps; older ones are
-- removed by the hourly cleanup. NULL: the server-wide default (the
-- 'versions.keep' setting), 0: keep all.
ALTER TABLE games ADD COLUMN keep_versions INTEGER;
