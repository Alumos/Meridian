-- Per-stream details Emby clients show as media info (bitrate, sample rate, aspect ratio, color).
ALTER TABLE media_streams
    ADD COLUMN IF NOT EXISTS bit_rate        BIGINT,
    ADD COLUMN IF NOT EXISTS sample_rate     INTEGER,
    ADD COLUMN IF NOT EXISTS pixel_format    TEXT,
    ADD COLUMN IF NOT EXISTS codec_level     INTEGER,
    ADD COLUMN IF NOT EXISTS aspect_ratio    TEXT,
    ADD COLUMN IF NOT EXISTS color_space     TEXT,
    ADD COLUMN IF NOT EXISTS color_primaries TEXT,
    ADD COLUMN IF NOT EXISTS is_interlaced   BOOLEAN NOT NULL DEFAULT false;

-- Probed files keep their streams but are parsed again (from media_probe_cache, no network)
-- by the media-info backfill job so the new columns get filled.
UPDATE media_files SET probe_status = 'pending' WHERE probe_status = 'probed';
