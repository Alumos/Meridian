-- The share list groups 0-byte share nodes by (account, share code); without this it reads
-- every indexed 115 file. INCLUDE lets the grouping run from the index alone.
CREATE INDEX IF NOT EXISTS idx_storage_nodes_zero_byte_share
    ON storage_nodes (account_id, share_code) INCLUDE (share_valid, share_receive_code)
    WHERE is_zero_byte_share AND share_code IS NOT NULL;
