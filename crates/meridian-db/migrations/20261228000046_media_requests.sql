-- Who, besides administrators, may browse the discovery page and request titles.
ALTER TABLE users ADD COLUMN can_request BOOLEAN NOT NULL DEFAULT FALSE;

-- A request is for a film or one season, and ends when the library has it.
ALTER TABLE media_requests
    ADD COLUMN original_title TEXT,
    ADD COLUMN season         INT,
    ADD COLUMN reply          TEXT, -- from the administrator to the requester
    ADD COLUMN activity       TEXT; -- what was last done to fetch it

ALTER TABLE media_requests DROP CONSTRAINT IF EXISTS media_requests_reviewer_id_fkey;
ALTER TABLE media_requests ADD CONSTRAINT media_requests_reviewer_id_fkey
    FOREIGN KEY (reviewer_id) REFERENCES users(id) ON DELETE SET NULL;

UPDATE media_requests r SET season = s.target_season, original_title = s.original_title
    FROM subscriptions s WHERE s.id = r.subscription_id;
-- Approved, but nothing looks for it any more: it needs a decision again.
UPDATE media_requests SET status = 'pending', updated_at = now()
    WHERE status = 'approved' AND subscription_id IS NULL;

-- One open request per person and title or season; of duplicates the approved, then the newest stays.
DELETE FROM media_requests r USING media_requests k
    WHERE r.status IN ('pending', 'approved') AND k.status IN ('pending', 'approved')
      AND k.requester_id = r.requester_id AND k.media_source = r.media_source
      AND k.media_external_id = r.media_external_id
      AND (k.media_kind = 'movie') = (r.media_kind = 'movie')
      AND COALESCE(k.season, -1) = COALESCE(r.season, -1)
      AND (k.status = 'approved', k.created_at, k.id) > (r.status = 'approved', r.created_at, r.id);
CREATE UNIQUE INDEX uq_media_requests_open ON media_requests
    (requester_id, media_source, media_external_id, (media_kind = 'movie'), COALESCE(season, -1))
    WHERE status IN ('pending', 'approved');
CREATE INDEX idx_media_requests_status ON media_requests (status, created_at DESC);
