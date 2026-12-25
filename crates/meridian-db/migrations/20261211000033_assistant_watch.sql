-- A session that started an ingest (saving a share, an offline download) watches for new
-- additions until this time; the indexed-work announcements are posted into it as cards.
ALTER TABLE assistant_sessions ADD COLUMN IF NOT EXISTS watch_until TIMESTAMPTZ;
