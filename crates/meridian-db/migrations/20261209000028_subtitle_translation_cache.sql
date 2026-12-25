-- Lines a subtitle fill has translated so far, so a fill that stops part way (a model
-- outage, a restart) picks up where it stopped instead of paying for the same lines again.
-- `variant` fingerprints the plugin instance, its settings and the source language;
-- `source_hash` is the SHA-256 of the source line. Rows go once the subtitle is stored.
CREATE TABLE IF NOT EXISTS subtitle_translation_cache (
    media_file_id UUID NOT NULL REFERENCES media_files(id) ON DELETE CASCADE,
    variant       TEXT NOT NULL,
    source_hash   TEXT NOT NULL,
    translation   TEXT NOT NULL,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (media_file_id, variant, source_hash)
);
