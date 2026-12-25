-- FR-05 skip intro / credits. A rule applies to a whole work (season_number NULL) or to one season;
-- credits are stored as a length counted back from the end so one rule fits episodes of varying length.
CREATE TABLE IF NOT EXISTS media_skip_rules (
    media_item_id   UUID NOT NULL REFERENCES media_items(id) ON DELETE CASCADE,
    season_number   INT,
    intro_start_ms  INT NOT NULL DEFAULT 0 CHECK (intro_start_ms >= 0),
    intro_end_ms    INT NOT NULL DEFAULT 0 CHECK (intro_end_ms >= 0),
    credits_ms      INT NOT NULL DEFAULT 0 CHECK (credits_ms >= 0),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE NULLS NOT DISTINCT (media_item_id, season_number)
);
