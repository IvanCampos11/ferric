-- Console games (played through an emulator) are identified by the console's
-- own ID: a Switch title ID, a GameCube/Wii game ID, a PSP disc ID... The
-- desktop client uses it to find the emulator's save files.
ALTER TABLE games ADD COLUMN title_id TEXT;
