-- Validity state of each 0-byte ingested share, one row per (account, share code).
-- `storage_nodes.share_valid` stays the flag playback reads; this table adds what the
-- patrol learned: the share title, when it was last checked, since when it has been
-- failing, how many checks in a row failed and 115's last error message.
CREATE TABLE IF NOT EXISTS share_links (
    account_id    UUID NOT NULL REFERENCES storage_accounts(id) ON DELETE CASCADE,
    share_code    TEXT NOT NULL,
    title         TEXT,
    checked_at    TIMESTAMPTZ,
    invalid_since TIMESTAMPTZ,
    failed_checks INTEGER NOT NULL DEFAULT 0,
    last_error    TEXT,
    PRIMARY KEY (account_id, share_code)
);

-- Shares already flagged expired start their grace period now, so an automatic
-- cleanup still waits for another failing check.
INSERT INTO share_links (account_id, share_code, invalid_since, failed_checks)
SELECT account_id,
       share_code,
       CASE WHEN BOOL_AND(share_valid) THEN NULL ELSE now() END,
       CASE WHEN BOOL_AND(share_valid) THEN 0 ELSE 1 END
FROM storage_nodes
WHERE is_zero_byte_share AND share_code IS NOT NULL
GROUP BY account_id, share_code
ON CONFLICT DO NOTHING;
