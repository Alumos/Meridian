-- Subtitles Meridian wrote itself (Simplified Chinese fill) have no file in storage behind
-- them: their text lives only in `content`, and no cleanup may look for a file to delete.
ALTER TABLE media_subtitles
    ADD COLUMN IF NOT EXISTS origin TEXT NOT NULL DEFAULT 'sidecar'
        CHECK (origin IN ('sidecar', 'generated'));
