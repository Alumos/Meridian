-- 0005: 家庭多用户 115 播放小号策略与 Outbox 任务摘要字段

ALTER TABLE users
    ADD COLUMN IF NOT EXISTS playback_account_policy TEXT NOT NULL DEFAULT 'prefer'
    CHECK (playback_account_policy IN ('prefer', 'strict'));

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1
        FROM pg_constraint
        WHERE conname = 'fk_users_personal_p115_acct'
    ) THEN
        ALTER TABLE users
            ADD CONSTRAINT fk_users_personal_p115_acct
            FOREIGN KEY (personal_p115_acct_id)
            REFERENCES storage_accounts(id)
            ON DELETE SET NULL;
    END IF;
END $$;

CREATE INDEX IF NOT EXISTS idx_users_personal_p115_acct
    ON users (personal_p115_acct_id)
    WHERE personal_p115_acct_id IS NOT NULL;

ALTER TABLE outbox_jobs
    ADD COLUMN IF NOT EXISTS result_summary JSONB;
