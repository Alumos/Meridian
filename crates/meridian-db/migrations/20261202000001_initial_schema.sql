CREATE EXTENSION IF NOT EXISTS pg_trgm;

-- 1. 用户与 RBAC 鉴权域
CREATE TABLE users (
    id                      UUID PRIMARY KEY DEFAULT uuidv7(),
    username                TEXT NOT NULL UNIQUE,
    password_hash           TEXT NOT NULL,
    role                    TEXT NOT NULL CHECK (role IN ('super_admin', 'member', 'guest')),
    allowed_library_ids     UUID[] NOT NULL DEFAULT '{}',
    max_content_rating      TEXT,
    max_concurrent_streams  INT NOT NULL DEFAULT 3 CHECK (max_concurrent_streams > 0),
    personal_p115_acct_id   UUID,
    disabled                BOOLEAN NOT NULL DEFAULT FALSE,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE api_tokens (
    id              UUID PRIMARY KEY DEFAULT uuidv7(),
    user_id         UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token_kind      TEXT NOT NULL CHECK (token_kind IN ('web_session', 'emby_client', 'mcp', 'webdav')),
    token_hash      BYTEA NOT NULL UNIQUE,
    scopes          TEXT[] NOT NULL DEFAULT '{}',
    device_name     TEXT,
    last_used_at    TIMESTAMPTZ,
    expires_at      TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- 2. 安全凭据库与 115/存储账号池
CREATE TABLE secret_vault (
    id              UUID PRIMARY KEY DEFAULT uuidv7(),
    owner_scope     TEXT NOT NULL, -- 'system' | 'storage_account' | 'plugin_instance'
    purpose         TEXT NOT NULL,
    key_version     SMALLINT NOT NULL DEFAULT 1,
    nonce           BYTEA NOT NULL,
    ciphertext      BYTEA NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE storage_accounts (
    id                  UUID PRIMARY KEY DEFAULT uuidv7(),
    driver_type         TEXT NOT NULL, -- 'p115' | 'local' | 'webdav' | 'plugin:<id>'
    display_name        TEXT NOT NULL,
    account_role        TEXT NOT NULL CHECK (account_role IN ('primary', 'playback_pool', 'user_alt')),
    p115_uid            TEXT,
    p115_ssoent         TEXT,          -- 对应 p115-rs ClientApp，如 'I2' (apple_tv) / 'P2' (os_mac)
    secret_id           UUID REFERENCES secret_vault(id),
    guard_state         TEXT NOT NULL DEFAULT 'closed' CHECK (guard_state IN ('closed', 'open', 'half_open')),
    guard_opened_at     TIMESTAMPTZ,
    guard_reason        TEXT,
    health_score        REAL NOT NULL DEFAULT 100.0,
    max_concurrency     INT NOT NULL DEFAULT 4 CHECK (max_concurrency > 0),
    enabled             BOOLEAN NOT NULL DEFAULT TRUE,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE storage_nodes (
    id                  UUID PRIMARY KEY DEFAULT uuidv7(),
    account_id          UUID NOT NULL REFERENCES storage_accounts(id) ON DELETE CASCADE,
    parent_node_id      UUID REFERENCES storage_nodes(id) ON DELETE CASCADE,
    remote_id           TEXT NOT NULL, -- 115 cid / file_id，或分享虚拟节点 ID
    pickcode            TEXT,
    sha1                CHAR(40),
    name                TEXT NOT NULL,
    is_dir              BOOLEAN NOT NULL,
    size_bytes          BIGINT NOT NULL DEFAULT 0,
    share_code          TEXT,
    share_receive_code  TEXT,
    is_zero_byte_share  BOOLEAN NOT NULL DEFAULT FALSE,
    share_valid         BOOLEAN NOT NULL DEFAULT TRUE,
    remote_mtime        TIMESTAMPTZ,
    synced_at           TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (account_id, remote_id)
);
CREATE INDEX idx_storage_nodes_pickcode ON storage_nodes (pickcode) WHERE pickcode IS NOT NULL;
CREATE INDEX idx_storage_nodes_sha1 ON storage_nodes (sha1) WHERE sha1 IS NOT NULL;

-- 3. 媒体库与影视实体域（ADR-003 预留 media_kind 枚举扩展位）
CREATE TABLE libraries (
    id              UUID PRIMARY KEY DEFAULT uuidv7(),
    name            TEXT NOT NULL,
    media_kind      TEXT NOT NULL CHECK (media_kind IN ('movie', 'tv', 'anime')),
    root_path       TEXT NOT NULL,
    delivery_mode   TEXT NOT NULL DEFAULT 'strm' CHECK (delivery_mode IN ('strm', 'hardlink', 'cloud_direct')),
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE media_items (
    id                  UUID PRIMARY KEY DEFAULT uuidv7(),
    library_id          UUID NOT NULL REFERENCES libraries(id) ON DELETE CASCADE,
    media_kind          TEXT NOT NULL CHECK (media_kind IN ('movie', 'tv', 'anime')),
    media_source        TEXT NOT NULL, -- 'tmdb' | 'douban' | 'bangumi' | 'manual'
    media_external_id   TEXT NOT NULL,
    title               TEXT NOT NULL,
    original_title      TEXT,
    release_year        SMALLINT,
    content_rating      TEXT,
    overview            TEXT,
    poster_path         TEXT,
    backdrop_path       TEXT,
    origin_countries    TEXT[] NOT NULL DEFAULT '{}',
    genre_ids           INT[] NOT NULL DEFAULT '{}',
    pinyin_initials     TEXT NOT NULL DEFAULT '',
    pinyin_full         TEXT NOT NULL DEFAULT '',
    search_text         TEXT GENERATED ALWAYS AS (
        lower(coalesce(title, '') || ' ' || coalesce(original_title, '') || ' ' || coalesce(pinyin_initials, '') || ' ' || coalesce(pinyin_full, ''))
    ) STORED,
    rating_douban       REAL,
    rating_tmdb         REAL,
    metadata_json       JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (library_id, media_source, media_external_id)
);
CREATE INDEX idx_media_items_search_trgm ON media_items USING GIN (search_text gin_trgm_ops);

CREATE TABLE media_seasons (
    id              UUID PRIMARY KEY DEFAULT uuidv7(),
    media_item_id   UUID NOT NULL REFERENCES media_items(id) ON DELETE CASCADE,
    season_number   INT NOT NULL CHECK (season_number >= 0),
    title           TEXT,
    episode_count   INT NOT NULL DEFAULT 0,
    UNIQUE (media_item_id, season_number)
);

CREATE TABLE media_episodes (
    id              UUID PRIMARY KEY DEFAULT uuidv7(),
    media_item_id   UUID NOT NULL REFERENCES media_items(id) ON DELETE CASCADE,
    season_id       UUID NOT NULL REFERENCES media_seasons(id) ON DELETE CASCADE,
    season_number   INT NOT NULL,
    episode_number  INT NOT NULL,
    title           TEXT,
    air_date        DATE,
    runtime_sec     INT,
    intro_start_ms  INT,
    intro_end_ms    INT,
    outro_start_ms  INT,
    UNIQUE (media_item_id, season_number, episode_number)
);

CREATE TABLE media_files (
    id                      UUID PRIMARY KEY DEFAULT uuidv7(),
    media_item_id           UUID NOT NULL REFERENCES media_items(id) ON DELETE CASCADE,
    episode_id              UUID REFERENCES media_episodes(id) ON DELETE CASCADE,
    storage_node_id         UUID REFERENCES storage_nodes(id) ON DELETE SET NULL,
    local_or_strm_path      TEXT NOT NULL,
    size_bytes              BIGINT NOT NULL DEFAULT 0,
    washing_score           INT NOT NULL DEFAULT 0,
    manual_locked           BOOLEAN NOT NULL DEFAULT FALSE,
    is_duplicate_candidate  BOOLEAN NOT NULL DEFAULT FALSE,
    spec_tags               JSONB NOT NULL DEFAULT '{}'::jsonb, -- resolution/dynamic_range/codecs/subtitle_tag
    created_at              TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_media_files_item ON media_files (media_item_id, episode_id);

CREATE TABLE organize_logs (
    id              UUID PRIMARY KEY DEFAULT uuidv7(),
    source_path     TEXT NOT NULL,
    target_path     TEXT,
    media_item_id   UUID REFERENCES media_items(id) ON DELETE SET NULL,
    media_file_id   UUID REFERENCES media_files(id) ON DELETE SET NULL,
    status          TEXT NOT NULL CHECK (status IN ('indexed', 'needs_manual_fix', 'failed_retry', 'reverted')),
    error_message   TEXT,
    parse_snapshot  JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- 4. 订阅、求片与跨端播放进度
CREATE TABLE subscriptions (
    id                  UUID PRIMARY KEY DEFAULT uuidv7(),
    user_id             UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    media_source        TEXT NOT NULL,
    media_external_id   TEXT NOT NULL,
    media_kind          TEXT NOT NULL CHECK (media_kind IN ('movie', 'tv', 'anime')),
    state               TEXT NOT NULL CHECK (state IN ('requested', 'rejected', 'approved', 'searching', 'acquiring', 'fulfilled', 'washing', 'completed')),
    washing_preset_ref  TEXT,
    target_season       INT,
    missing_episodes    INT[] NOT NULL DEFAULT '{}',
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE media_requests (
    id                  UUID PRIMARY KEY DEFAULT uuidv7(),
    requester_id        UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    media_source        TEXT NOT NULL,
    media_external_id   TEXT NOT NULL,
    media_kind          TEXT NOT NULL CHECK (media_kind IN ('movie', 'tv', 'anime')),
    title               TEXT NOT NULL,
    note                TEXT,
    status              TEXT NOT NULL CHECK (status IN ('pending', 'approved', 'rejected', 'fulfilled')),
    reviewer_id         UUID REFERENCES users(id),
    subscription_id     UUID REFERENCES subscriptions(id),
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE playback_progress (
    user_id             UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    media_file_id       UUID NOT NULL REFERENCES media_files(id) ON DELETE CASCADE,
    position_ms         BIGINT NOT NULL DEFAULT 0,
    duration_ms         BIGINT NOT NULL DEFAULT 0,
    is_played           BOOLEAN NOT NULL DEFAULT FALSE,
    last_client         TEXT NOT NULL DEFAULT 'web', -- 'web' | 'emby_compat' | 'plex_sync'
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, media_file_id)
);

-- 5. 一键预设与版本化覆写（严格对齐 DOC-01B）
CREATE TABLE preset_bindings (
    domain              TEXT PRIMARY KEY CHECK (domain IN ('naming', 'classify', 'washing', 'p115_guard')),
    preset_id           TEXT NOT NULL,
    preset_version      TEXT NOT NULL,
    inheritance_mode    TEXT NOT NULL CHECK (inheritance_mode IN ('linked', 'detached')),
    override_patch      JSONB NOT NULL DEFAULT '{}'::jsonb,
    current_revision    INT NOT NULL DEFAULT 1,
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE preset_revisions (
    domain              TEXT NOT NULL,
    revision_no         INT NOT NULL,
    preset_id           TEXT NOT NULL,
    preset_version      TEXT NOT NULL,
    inheritance_mode    TEXT NOT NULL,
    override_patch      JSONB NOT NULL,
    effective_snapshot  JSONB NOT NULL,
    change_summary      TEXT,
    actor_user_id       UUID REFERENCES users(id),
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (domain, revision_no)
);

-- 6. Outbox 事务可靠队列与工作流
CREATE TABLE outbox_jobs (
    id              UUID PRIMARY KEY DEFAULT uuidv7(),
    topic           TEXT NOT NULL, -- 'organize.item' | 'scrape.refresh' | 'sub.search' | 'share.probe' | 'washing.recompute'
    dedupe_key      TEXT,
    payload         JSONB NOT NULL,
    status          TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'running', 'succeeded', 'failed_retry', 'needs_manual_fix', 'dead_letter')),
    attempts        SMALLINT NOT NULL DEFAULT 0,
    max_attempts    SMALLINT NOT NULL DEFAULT 5,
    run_after       TIMESTAMPTZ NOT NULL DEFAULT now(),
    locked_by       TEXT,
    last_error      TEXT,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_outbox_poll ON outbox_jobs (status, run_after) WHERE status IN ('pending', 'failed_retry');
CREATE UNIQUE INDEX idx_outbox_dedupe_active ON outbox_jobs (topic, dedupe_key)
    WHERE dedupe_key IS NOT NULL AND status IN ('pending', 'running', 'failed_retry');

CREATE TABLE workflows (
    id              UUID PRIMARY KEY DEFAULT uuidv7(),
    name            TEXT NOT NULL,
    trigger_spec    JSONB NOT NULL,
    graph_json      JSONB NOT NULL,
    enabled         BOOLEAN NOT NULL DEFAULT TRUE,
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE workflow_runs (
    id              UUID PRIMARY KEY DEFAULT uuidv7(),
    workflow_id     UUID NOT NULL REFERENCES workflows(id) ON DELETE CASCADE,
    status          TEXT NOT NULL,
    step_logs       JSONB NOT NULL DEFAULT '[]'::jsonb,
    started_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    finished_at     TIMESTAMPTZ
);

-- 7. 官方插件中心与虚拟插件分身
CREATE TABLE plugin_repositories (
    id              UUID PRIMARY KEY DEFAULT uuidv7(),
    name            TEXT NOT NULL,
    index_url       TEXT NOT NULL UNIQUE,
    is_official     BOOLEAN NOT NULL DEFAULT FALSE,
    trusted_pubkey  TEXT,
    enabled         BOOLEAN NOT NULL DEFAULT TRUE,
    last_synced_at  TIMESTAMPTZ
);

CREATE TABLE plugin_packages (
    id                  UUID PRIMARY KEY DEFAULT uuidv7(),
    plugin_id           TEXT NOT NULL,
    version             TEXT NOT NULL,
    api_version         TEXT NOT NULL,
    runtime             TEXT NOT NULL CHECK (runtime IN ('wasm', 'sidecar')),
    capabilities        TEXT[] NOT NULL,
    manifest            JSONB NOT NULL,
    sha256_hex          CHAR(64) NOT NULL,
    ed25519_sig_status  TEXT NOT NULL CHECK (ed25519_sig_status IN ('official', 'community_verified', 'unsigned_dev')),
    approved_domains    TEXT[] NOT NULL DEFAULT '{}',
    artifact_path       TEXT NOT NULL,
    installed_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (plugin_id, version)
);

CREATE TABLE plugin_instances (
    id              UUID PRIMARY KEY DEFAULT uuidv7(),
    package_id      UUID NOT NULL REFERENCES plugin_packages(id) ON DELETE CASCADE,
    instance_slug   TEXT NOT NULL UNIQUE, -- 支持同插件虚拟分身多开
    display_name    TEXT NOT NULL,
    priority        INT NOT NULL DEFAULT 100,
    config_json     JSONB NOT NULL DEFAULT '{}'::jsonb,
    enabled         BOOLEAN NOT NULL DEFAULT TRUE,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE plugin_kv_store (
    instance_id     UUID NOT NULL REFERENCES plugin_instances(id) ON DELETE CASCADE,
    kv_key          TEXT NOT NULL,
    kv_value        BYTEA NOT NULL,
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (instance_id, kv_key)
);
