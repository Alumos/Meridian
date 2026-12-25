-- One record per source file. Every scan used to add another skip / duplicate / unmatched
-- record for a file still waiting in its folder, so keep the newest of each kind.
WITH ranked AS (
    SELECT id, row_number() OVER (
        PARTITION BY COALESCE(share_storage_node_id::text, source_remote_id, 'path:' || source_path),
                     CASE WHEN status = 'deduplicated'
                          THEN 'cleaned:' || COALESCE(action_taken, '') ELSE 'open' END
        ORDER BY created_at DESC, id DESC
    ) AS position
    FROM organize_logs
    WHERE status IN ('duplicate', 'skipped_inferior', 'needs_manual_fix', 'skipped_unsupported',
                     'deduplicated')
)
DELETE FROM organize_logs l USING ranked r WHERE l.id = r.id AND r.position > 1;

-- Finding the earlier record of a source file.
CREATE INDEX IF NOT EXISTS idx_organize_logs_source_remote
    ON organize_logs (source_remote_id) WHERE source_remote_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_organize_logs_source_path
    ON organize_logs USING hash (source_path) WHERE source_remote_id IS NULL;

-- The record owning a file, and which records still list a generated file.
CREATE INDEX IF NOT EXISTS idx_organize_logs_media_file
    ON organize_logs (media_file_id, created_at DESC) WHERE media_file_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_organize_logs_generated_paths
    ON organize_logs USING GIN ((rollback_payload -> 'generated_local_paths'))
    WHERE status = 'indexed';

-- Foreign keys without an index made every deleted file, episode or work scan whole tables.
CREATE INDEX IF NOT EXISTS idx_organize_logs_media_item
    ON organize_logs (media_item_id) WHERE media_item_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_playback_progress_media_file
    ON playback_progress (media_file_id);
CREATE INDEX IF NOT EXISTS idx_user_favorites_media_item
    ON user_favorites (media_item_id);
CREATE INDEX IF NOT EXISTS idx_media_files_episode
    ON media_files (episode_id) WHERE episode_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_media_episodes_season
    ON media_episodes (season_id);
CREATE INDEX IF NOT EXISTS idx_storage_nodes_parent
    ON storage_nodes (parent_node_id) WHERE parent_node_id IS NOT NULL;
