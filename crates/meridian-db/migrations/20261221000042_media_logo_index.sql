-- ClearLogo backfill & image GC lookup on `metadata_json->>'logo_sha'`.
CREATE INDEX idx_media_items_logo_due
    ON media_items (updated_at DESC)
    WHERE media_source = 'tmdb' AND NOT (metadata_json ? 'logo_sha');

CREATE INDEX idx_media_items_logo_sha
    ON media_items ((metadata_json->>'logo_sha'))
    WHERE metadata_json->>'logo_sha' IS NOT NULL;
