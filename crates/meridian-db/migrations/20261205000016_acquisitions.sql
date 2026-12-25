-- 0016: 订阅自动获取记录（FR-07 订阅闭环）：搜索插件找到的资源交给下载器后的跟踪

CREATE TABLE acquisitions (
    id                     UUID PRIMARY KEY DEFAULT uuidv7(),
    subscription_id        UUID REFERENCES subscriptions(id) ON DELETE CASCADE,
    season                 INT,
    episodes               INT[] NOT NULL DEFAULT '{}',
    release_name           TEXT NOT NULL,
    size_bytes             BIGINT,
    link                   TEXT NOT NULL,
    info_hash              TEXT,
    score                  INT,
    source                 TEXT,
    downloader_plugin_id   TEXT NOT NULL,
    downloader_instance_id UUID REFERENCES plugin_instances(id) ON DELETE SET NULL,
    task_id                TEXT,
    -- 下载完成后整理哪里：115 为 {account_id, save_cid}，本机下载器为 {local_dir}
    target                 JSONB NOT NULL DEFAULT '{}',
    status                 TEXT NOT NULL DEFAULT 'downloading'
                           CHECK (status IN ('downloading', 'done', 'failed')),
    progress               REAL NOT NULL DEFAULT 0,
    error                  TEXT,
    created_at             TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at             TIMESTAMPTZ NOT NULL DEFAULT now(),
    finished_at            TIMESTAMPTZ
);

CREATE INDEX idx_acquisitions_status ON acquisitions (status) WHERE status = 'downloading';
CREATE INDEX idx_acquisitions_subscription ON acquisitions (subscription_id, created_at DESC);
CREATE INDEX idx_acquisitions_info_hash ON acquisitions (info_hash) WHERE info_hash IS NOT NULL;
