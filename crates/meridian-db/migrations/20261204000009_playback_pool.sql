-- Multi-account 115 playback pool (`DOC-08` §6): optional daily traffic cap and per-day usage ledger.
ALTER TABLE storage_accounts
    ADD COLUMN IF NOT EXISTS daily_traffic_limit_bytes BIGINT
    CHECK (daily_traffic_limit_bytes IS NULL OR daily_traffic_limit_bytes > 0);

-- Days follow China Standard Time, matching 115's own daily quota reset.
CREATE TABLE IF NOT EXISTS playback_account_usage (
    account_id    UUID NOT NULL REFERENCES storage_accounts(id) ON DELETE CASCADE,
    usage_day     DATE NOT NULL,
    served_bytes  BIGINT NOT NULL DEFAULT 0,
    stream_count  INT NOT NULL DEFAULT 0,
    PRIMARY KEY (account_id, usage_day)
);
