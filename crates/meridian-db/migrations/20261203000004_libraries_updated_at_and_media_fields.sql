-- Additive schema migration 0004:
-- 1. Backfill missing `libraries.updated_at` column and bind `storage_account_id`.
-- 2. Add season/episode overview and image paths for TMDb metadata scraping.
-- 3. Add media lookup and probe queue indexes.

ALTER TABLE libraries
    ADD COLUMN IF NOT EXISTS updated_at         TIMESTAMPTZ NOT NULL DEFAULT now(),
    ADD COLUMN IF NOT EXISTS storage_account_id UUID REFERENCES storage_accounts(id) ON DELETE SET NULL;

ALTER TABLE media_seasons
    ADD COLUMN IF NOT EXISTS overview           TEXT,
    ADD COLUMN IF NOT EXISTS poster_path        TEXT;

ALTER TABLE media_episodes
    ADD COLUMN IF NOT EXISTS overview           TEXT,
    ADD COLUMN IF NOT EXISTS still_path         TEXT;

CREATE INDEX IF NOT EXISTS idx_media_items_library_updated
    ON media_items (library_id, updated_at DESC);

CREATE INDEX IF NOT EXISTS idx_media_files_storage_node
    ON media_files (storage_node_id)
    WHERE storage_node_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_media_files_probe_pending
    ON media_files (probe_status, created_at)
    WHERE probe_status = 'pending';
