-- Games imported from single files lying loose in a library (ROMs, disc
-- images): `loose_dir` is the folder holding the file, relative to the
-- library ('' for the library itself), and `folder` is the file's path.
ALTER TABLE games ADD COLUMN loose_dir TEXT;

-- The files (JSON list, relative to the game's loose_dir) that make up such
-- a version: the game file and its companions (.cue/.gdi tracks, .m3u discs).
-- NULL: the whole version folder, as before.
ALTER TABLE game_versions ADD COLUMN source_files TEXT;
