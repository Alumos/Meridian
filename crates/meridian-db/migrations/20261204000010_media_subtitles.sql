-- FR-05 external (sidecar) subtitles. Rows are written at organize time from scanner companions;
-- the decoded UTF-8 text is fetched lazily on first use through read-only direct links and cached here.
CREATE TABLE IF NOT EXISTS media_subtitles (
    id              UUID PRIMARY KEY DEFAULT uuidv7(),
    media_file_id   UUID NOT NULL REFERENCES media_files(id) ON DELETE CASCADE,
    file_name       TEXT NOT NULL,
    format          TEXT NOT NULL CHECK (format IN ('srt', 'ass', 'ssa', 'vtt')),
    language        TEXT,
    label           TEXT NOT NULL,
    is_default      BOOLEAN NOT NULL DEFAULT FALSE,
    sort_order      INT NOT NULL DEFAULT 0,
    size_bytes      BIGINT NOT NULL DEFAULT 0,
    remote_id       TEXT,
    pickcode        TEXT,
    local_path      TEXT,
    content         TEXT,
    fetched_at      TIMESTAMPTZ,
    fetch_error     TEXT,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (media_file_id, file_name)
);

CREATE INDEX IF NOT EXISTS idx_media_subtitles_file ON media_subtitles (media_file_id, sort_order);
