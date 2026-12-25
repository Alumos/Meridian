-- 0044: 资源渠道各自的消费上限，以及库内作品的洗版

-- 积分花在哪个渠道、哪部作品上。渠道用 instance_slug：恢复备份后实例 id 会变，slug 不变。
ALTER TABLE point_spends
    ADD COLUMN channel TEXT,
    ADD COLUMN work    TEXT;

CREATE INDEX idx_point_spends_work ON point_spends (work, channel) WHERE work IS NOT NULL;

-- 洗版没有订阅，直接记在作品上。
ALTER TABLE acquisitions
    ADD COLUMN media_item_id UUID REFERENCES media_items(id) ON DELETE SET NULL;

CREATE INDEX idx_acquisitions_media_item ON acquisitions (media_item_id, created_at DESC)
    WHERE media_item_id IS NOT NULL;

-- 每部作品（剧集按季，电影记为 -1）上次检查更好版本的时间，自动洗版先查最久没查过的。
CREATE TABLE upgrade_checks (
    media_item_id UUID NOT NULL REFERENCES media_items(id) ON DELETE CASCADE,
    season        INT  NOT NULL,
    checked_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (media_item_id, season)
);
