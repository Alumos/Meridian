ALTER TABLE organize_logs
    ADD COLUMN share_storage_node_id UUID REFERENCES storage_nodes(id) ON DELETE SET NULL;

UPDATE organize_logs l
SET share_storage_node_id = sn.id
FROM storage_nodes sn
WHERE sn.is_zero_byte_share
  AND sn.id = CASE
      WHEN (l.parse_snapshot->'input'->>'storage_node_id') ~
           '^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$'
      THEN (l.parse_snapshot->'input'->>'storage_node_id')::uuid
  END;

WITH ranked AS (
    SELECT id, row_number() OVER (
        PARTITION BY share_storage_node_id ORDER BY updated_at DESC, created_at DESC, id DESC
    ) AS position
    FROM organize_logs
    WHERE share_storage_node_id IS NOT NULL
      AND status IN ('needs_manual_fix', 'skipped_unsupported')
)
DELETE FROM organize_logs l USING ranked r WHERE l.id = r.id AND r.position > 1;

CREATE INDEX idx_organize_logs_share_node
    ON organize_logs (share_storage_node_id) WHERE share_storage_node_id IS NOT NULL;

CREATE UNIQUE INDEX idx_organize_logs_active_share_pending
    ON organize_logs (share_storage_node_id)
    WHERE share_storage_node_id IS NOT NULL AND status IN ('needs_manual_fix', 'skipped_unsupported');
