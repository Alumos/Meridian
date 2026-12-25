CREATE INDEX IF NOT EXISTS idx_storage_nodes_sha1_lower
    ON storage_nodes (lower(btrim(sha1)), account_id, synced_at DESC)
    WHERE sha1 IS NOT NULL AND is_dir = FALSE AND pickcode IS NOT NULL AND btrim(pickcode) <> '';

CREATE INDEX IF NOT EXISTS idx_media_items_updated ON media_items (updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_media_items_kind_lib ON media_items (media_kind, library_id);
CREATE INDEX IF NOT EXISTS idx_media_items_meta_genres_gin ON media_items USING GIN ((metadata_json->'genres'));
CREATE INDEX IF NOT EXISTS idx_media_items_meta_cast_gin ON media_items USING GIN ((metadata_json->'cast') jsonb_path_ops);
CREATE INDEX IF NOT EXISTS idx_media_items_meta_crew_gin ON media_items USING GIN ((metadata_json->'crew') jsonb_path_ops);

CREATE INDEX IF NOT EXISTS idx_media_files_item_washing_current
    ON media_files (media_item_id, washing_score DESC, updated_at DESC) WHERE is_current = TRUE;

CREATE INDEX IF NOT EXISTS idx_playback_progress_resume
    ON playback_progress (user_id, updated_at DESC) WHERE is_played = FALSE AND position_ms > 0;

CREATE INDEX IF NOT EXISTS idx_media_image_assets_source_url_trgm
    ON media_image_assets USING GIN (source_url gin_trgm_ops) WHERE source_url IS NOT NULL;
