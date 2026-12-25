-- 0006: 发现订阅展示字段与家庭求片展示字段补齐

ALTER TABLE subscriptions
    ADD COLUMN IF NOT EXISTS title          TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS original_title TEXT,
    ADD COLUMN IF NOT EXISTS release_year   SMALLINT,
    ADD COLUMN IF NOT EXISTS poster_path    TEXT,
    ADD COLUMN IF NOT EXISTS overview       TEXT;

CREATE INDEX IF NOT EXISTS idx_subscriptions_source_ext
    ON subscriptions (media_source, media_external_id, media_kind);

ALTER TABLE media_requests
    ADD COLUMN IF NOT EXISTS poster_path    TEXT,
    ADD COLUMN IF NOT EXISTS release_year   SMALLINT;
