-- Additive nullable ThumbHash placeholder (~25-byte base64) for instant poster wall rendering.
ALTER TABLE media_image_assets
    ADD COLUMN IF NOT EXISTS thumbhash TEXT;

CREATE INDEX IF NOT EXISTS idx_media_image_assets_missing_thumbhash
    ON media_image_assets (created_at DESC)
    WHERE thumbhash IS NULL;
