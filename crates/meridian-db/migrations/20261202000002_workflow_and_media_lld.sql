-- Meridian 增量 Schema 演进：可视化 DAG 任务链引擎 (DOC-07) 与核心媒体处理引擎 LLD (DOC-08)
-- 依赖基础迁移：20261202000001_initial_schema.sql

-- ============================================================================
-- 1. 可视化 DAG 任务链引擎域（严格锁序：workflows -> workflow_runs -> workflow_items -> workflow_node_executions）
-- ============================================================================

ALTER TABLE workflows
    ADD COLUMN IF NOT EXISTS slug               TEXT UNIQUE,
    ADD COLUMN IF NOT EXISTS description        TEXT,
    ADD COLUMN IF NOT EXISTS is_system_template BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS template_id        TEXT,
    ADD COLUMN IF NOT EXISTS template_version   TEXT,
    ADD COLUMN IF NOT EXISTS inheritance_mode   TEXT NOT NULL DEFAULT 'detached'
        CHECK (inheritance_mode IN ('linked', 'detached')),
    ADD COLUMN IF NOT EXISTS current_revision   INT NOT NULL DEFAULT 1,
    ADD COLUMN IF NOT EXISTS created_at         TIMESTAMPTZ NOT NULL DEFAULT now();

CREATE TABLE workflow_revisions (
    workflow_id     UUID NOT NULL REFERENCES workflows(id) ON DELETE CASCADE,
    revision_no     INT NOT NULL,
    trigger_spec    JSONB NOT NULL,
    graph_json      JSONB NOT NULL,
    change_summary  TEXT,
    actor_user_id   UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (workflow_id, revision_no)
);

ALTER TABLE workflow_runs
    ADD COLUMN IF NOT EXISTS trigger_kind       TEXT NOT NULL DEFAULT 'manual',
    ADD COLUMN IF NOT EXISTS request_key        TEXT,
    ADD COLUMN IF NOT EXISTS graph_snapshot     JSONB NOT NULL DEFAULT '{}'::jsonb,
    ADD COLUMN IF NOT EXISTS total_items        INT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS completed_items    INT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS failed_items       INT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS cancel_requested   BOOLEAN NOT NULL DEFAULT FALSE;

CREATE UNIQUE INDEX idx_workflow_runs_active_request_key
    ON workflow_runs (workflow_id, request_key)
    WHERE request_key IS NOT NULL AND status IN ('pending', 'running', 'waiting_approval');

CREATE INDEX idx_workflow_runs_status_started
    ON workflow_runs (status, started_at DESC);

CREATE TABLE workflow_items (
    id              UUID PRIMARY KEY DEFAULT uuidv7(),
    run_id          UUID NOT NULL REFERENCES workflow_runs(id) ON DELETE CASCADE,
    item_index      INT NOT NULL,
    item_key        TEXT NOT NULL,
    title           TEXT,
    payload_json    JSONB NOT NULL DEFAULT '{}'::jsonb,
    status          TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'running', 'succeeded', 'failed', 'needs_manual_fix', 'waiting_approval', 'cancelled', 'skipped')),
    error_message   TEXT,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (run_id, item_index)
);
CREATE INDEX idx_workflow_items_run_status ON workflow_items (run_id, status);

CREATE TABLE workflow_node_executions (
    id                  UUID PRIMARY KEY DEFAULT uuidv7(),
    run_id              UUID NOT NULL REFERENCES workflow_runs(id) ON DELETE CASCADE,
    item_id             UUID NOT NULL REFERENCES workflow_items(id) ON DELETE CASCADE,
    node_id             TEXT NOT NULL,
    node_type           TEXT NOT NULL,
    resource_class      TEXT NOT NULL
        CHECK (resource_class IN ('cloud_write', 'media_probe', 'cloud_read', 'metadata_io', 'cpu_compute', 'plugin_sandbox')),
    storage_account_id  UUID REFERENCES storage_accounts(id) ON DELETE SET NULL,
    pending_deps        INT NOT NULL DEFAULT 0 CHECK (pending_deps >= 0),
    status              TEXT NOT NULL DEFAULT 'blocked'
        CHECK (status IN ('blocked', 'pending', 'running', 'succeeded', 'failed_retry', 'needs_manual_fix', 'waiting_approval', 'failed_fatal', 'skipped', 'cancelled')),
    attempts            SMALLINT NOT NULL DEFAULT 0,
    max_attempts        SMALLINT NOT NULL DEFAULT 3,
    run_after           TIMESTAMPTZ NOT NULL DEFAULT now(),
    lease_owner         TEXT,
    lease_until         TIMESTAMPTZ,
    inputs_json         JSONB NOT NULL DEFAULT '{}'::jsonb,
    outputs_json        JSONB NOT NULL DEFAULT '{}'::jsonb,
    checkpoint_json     JSONB,
    active_branch       TEXT,
    error_code          TEXT,
    error_message       TEXT,
    duration_ms         INT,
    started_at          TIMESTAMPTZ,
    finished_at         TIMESTAMPTZ,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (item_id, node_id)
);

CREATE INDEX idx_wf_node_exec_claim
    ON workflow_node_executions (resource_class, status, run_after)
    WHERE pending_deps = 0 AND status IN ('pending', 'failed_retry');

CREATE INDEX idx_wf_node_exec_lease_expire
    ON workflow_node_executions (lease_until)
    WHERE status = 'running';

CREATE INDEX idx_wf_node_exec_run_item
    ON workflow_node_executions (run_id, item_id, status);

CREATE TABLE workflow_run_logs (
    id              BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    run_id          UUID NOT NULL REFERENCES workflow_runs(id) ON DELETE CASCADE,
    item_id         UUID REFERENCES workflow_items(id) ON DELETE CASCADE,
    node_exec_id    UUID REFERENCES workflow_node_executions(id) ON DELETE CASCADE,
    level           TEXT NOT NULL CHECK (level IN ('debug', 'info', 'warn', 'error')),
    message         TEXT NOT NULL,
    context_json    JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- 覆盖全部级联外键列，避免历史日志清理或关联查询全表扫描
CREATE INDEX idx_wf_run_logs_run_created ON workflow_run_logs (run_id, id DESC);
CREATE INDEX idx_wf_run_logs_item_exec ON workflow_run_logs (item_id, node_exec_id);

-- ============================================================================
-- 2. 媒体库正交交付、自定义识别词、刮削锁保护与极速图片资产域
-- ============================================================================

ALTER TABLE libraries
    ADD COLUMN IF NOT EXISTS cloud_action       TEXT NOT NULL DEFAULT 'move_and_rename'
        CHECK (cloud_action IN ('move_and_rename', 'in_place_keep', 'hardlink', 'copy', 'zero_byte_share_virtual')),
    ADD COLUMN IF NOT EXISTS local_artifacts    JSONB NOT NULL DEFAULT '{"generate_strm": true, "write_nfo": false, "sync_companion_subtitles": true, "prewarm_images": true}'::jsonb,
    ADD COLUMN IF NOT EXISTS pending_cid        TEXT,
    ADD COLUMN IF NOT EXISTS target_root_cid    TEXT,
    ADD COLUMN IF NOT EXISTS unrecognized_cid   TEXT;

ALTER TABLE media_items
    ADD COLUMN IF NOT EXISTS imdb_id            TEXT,
    ADD COLUMN IF NOT EXISTS douban_id          TEXT,
    ADD COLUMN IF NOT EXISTS bangumi_id         TEXT,
    ADD COLUMN IF NOT EXISTS rating_imdb        REAL,
    ADD COLUMN IF NOT EXISTS rating_community   REAL,
    ADD COLUMN IF NOT EXISTS locked_fields      TEXT[] NOT NULL DEFAULT '{}',
    ADD COLUMN IF NOT EXISTS manual_image_types TEXT[] NOT NULL DEFAULT '{}';

ALTER TABLE media_files
    ADD COLUMN IF NOT EXISTS sha1               CHAR(40),
    ADD COLUMN IF NOT EXISTS duration_ms        BIGINT,
    ADD COLUMN IF NOT EXISTS probe_status       TEXT NOT NULL DEFAULT 'pending'
        CHECK (probe_status IN ('pending', 'probed', 'failed')),
    ADD COLUMN IF NOT EXISTS is_current         BOOLEAN NOT NULL DEFAULT TRUE,
    ADD COLUMN IF NOT EXISTS version_slot       TEXT NOT NULL DEFAULT 'default',
    ADD COLUMN IF NOT EXISTS companion_files    JSONB NOT NULL DEFAULT '[]'::jsonb;

CREATE INDEX idx_media_files_sha1 ON media_files (sha1) WHERE sha1 IS NOT NULL;
CREATE INDEX idx_media_files_current ON media_files (media_item_id, episode_id) WHERE is_current = TRUE;

CREATE TABLE media_probe_cache (
    sha1                CHAR(40) NOT NULL,
    size_bytes          BIGINT NOT NULL CHECK (size_bytes >= 0),
    container_format    TEXT,
    duration_ms         BIGINT,
    bit_rate            BIGINT,
    streams_json        JSONB NOT NULL,
    chapters_json       JSONB NOT NULL DEFAULT '[]'::jsonb,
    raw_ffprobe_json    JSONB NOT NULL,
    probed_at           TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (sha1, size_bytes)
);

CREATE TABLE media_streams (
    id                  UUID PRIMARY KEY DEFAULT uuidv7(),
    media_file_id       UUID NOT NULL REFERENCES media_files(id) ON DELETE CASCADE,
    stream_index        INT NOT NULL,
    stream_type         TEXT NOT NULL CHECK (stream_type IN ('video', 'audio', 'subtitle', 'attachment')),
    codec_name          TEXT NOT NULL,
    codec_profile       TEXT,
    language            TEXT,
    title               TEXT,
    width               INT,
    height              INT,
    frame_rate          REAL,
    bit_depth           SMALLINT,
    color_transfer      TEXT,
    dynamic_range       TEXT,
    dv_profile          SMALLINT,
    channels            SMALLINT,
    channel_layout      TEXT,
    is_default          BOOLEAN NOT NULL DEFAULT FALSE,
    is_forced           BOOLEAN NOT NULL DEFAULT FALSE,
    is_text_subtitle    BOOLEAN NOT NULL DEFAULT FALSE,
    UNIQUE (media_file_id, stream_index)
);
CREATE INDEX idx_media_streams_file ON media_streams (media_file_id, stream_type);

CREATE TABLE media_image_assets (
    id                  UUID PRIMARY KEY DEFAULT uuidv7(),
    source_url          TEXT NOT NULL UNIQUE,
    sha256_hex          CHAR(64) NOT NULL,
    mime_type           TEXT NOT NULL,
    orig_width          INT,
    orig_height         INT,
    prewarmed_widths    INT[] NOT NULL DEFAULT '{}',
    last_accessed_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_media_image_assets_sha256 ON media_image_assets (sha256_hex);

CREATE TABLE custom_recognition_rules (
    id              UUID PRIMARY KEY DEFAULT uuidv7(),
    name            TEXT NOT NULL,
    rule_stage      TEXT NOT NULL CHECK (rule_stage IN ('exclude', 'shield', 'replace', 'episode_offset')),
    pattern         TEXT NOT NULL,
    replacement     TEXT,
    episode_offset  INT,
    season_scope    INT,
    uses_lookaround BOOLEAN NOT NULL DEFAULT FALSE,
    priority        INT NOT NULL DEFAULT 100,
    enabled         BOOLEAN NOT NULL DEFAULT TRUE,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_recognition_rules_order ON custom_recognition_rules (enabled, rule_stage, priority, id);

CREATE TABLE storage_sync_cursors (
    account_id          UUID NOT NULL REFERENCES storage_accounts(id) ON DELETE CASCADE,
    scope_key           TEXT NOT NULL,
    last_event_cursor   TEXT NOT NULL,
    last_event_time     TIMESTAMPTZ,
    needs_full_reconcile BOOLEAN NOT NULL DEFAULT FALSE,
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (account_id, scope_key)
);

-- ============================================================================
-- 3. 整理日志扩展与防误删撤销快照支持
-- ============================================================================

ALTER TABLE organize_logs
    DROP CONSTRAINT IF EXISTS organize_logs_status_check;

ALTER TABLE organize_logs
    ADD COLUMN IF NOT EXISTS workflow_run_id    UUID REFERENCES workflow_runs(id) ON DELETE SET NULL,
    ADD COLUMN IF NOT EXISTS source_parent_cid  TEXT,
    ADD COLUMN IF NOT EXISTS source_remote_id   TEXT,
    ADD COLUMN IF NOT EXISTS target_parent_cid  TEXT,
    ADD COLUMN IF NOT EXISTS target_remote_id   TEXT,
    ADD COLUMN IF NOT EXISTS action_taken       TEXT,
    ADD COLUMN IF NOT EXISTS rollback_payload   JSONB NOT NULL DEFAULT '{}'::jsonb,
    ADD CONSTRAINT organize_logs_status_check
        CHECK (status IN ('indexed', 'needs_manual_fix', 'failed_retry', 'reverted', 'duplicate', 'skipped_inferior', 'skipped_unsupported'));

CREATE INDEX idx_organize_logs_status_created ON organize_logs (status, created_at DESC);
