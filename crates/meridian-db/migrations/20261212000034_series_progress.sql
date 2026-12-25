-- TMDb season totals and airing position of a series, kept apart from media_items.metadata_json
-- so a metadata refresh never drops it. One row per TMDb series, shared by every library.
CREATE TABLE IF NOT EXISTS series_progress (
    tmdb_id        BIGINT PRIMARY KEY,
    status         TEXT,
    -- [{"season_number": 1, "episode_count": 12, "air_date": "2024-01-05"}], specials included
    seasons        JSONB NOT NULL DEFAULT '[]'::jsonb,
    last_season    INT,
    last_episode   INT,
    next_season    INT,
    next_episode   INT,
    next_air_date  DATE,
    fetched_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);
