-- What the last automatic search of a subscription came to.
ALTER TABLE subscriptions
    ADD COLUMN last_search_at   TIMESTAMPTZ,
    ADD COLUMN last_search_note TEXT;

-- A finished or cancelled subscription goes away while the request that led to it stays.
ALTER TABLE media_requests DROP CONSTRAINT IF EXISTS media_requests_subscription_id_fkey;
ALTER TABLE media_requests ADD CONSTRAINT media_requests_subscription_id_fkey
    FOREIGN KEY (subscription_id) REFERENCES subscriptions(id) ON DELETE SET NULL;

-- Site points spent by automatic downloads. Kept apart from `acquisitions`, whose records can be
-- deleted at any time, so the daily limit cannot be lost with them.
CREATE TABLE point_spends (
    id           UUID PRIMARY KEY DEFAULT uuidv7(),
    release_name TEXT NOT NULL,
    points       INT NOT NULL CHECK (points > 0),
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_point_spends_created ON point_spends (created_at);

-- Films already in the library leave the subscription list, as they do from now on.
CREATE TEMPORARY TABLE finished_subs ON COMMIT DROP AS
    SELECT s.id FROM subscriptions s
    WHERE s.media_kind = 'movie' AND s.state = 'fulfilled'
      AND EXISTS (SELECT 1 FROM media_items i JOIN media_files f ON f.media_item_id = i.id
                  WHERE i.media_source = s.media_source AND i.media_external_id = s.media_external_id
                    AND i.media_kind = 'movie' AND f.is_current);
UPDATE media_requests SET status = 'fulfilled', subscription_id = NULL, updated_at = now()
    WHERE subscription_id IN (SELECT id FROM finished_subs);
UPDATE acquisitions SET subscription_id = NULL WHERE subscription_id IN (SELECT id FROM finished_subs);
DELETE FROM subscriptions WHERE id IN (SELECT id FROM finished_subs);
