-- Playing from an account that does not hold the file: Meridian instant-uploads a temporary copy
-- (by SHA-1) into a folder of that account, plays it, and deletes it once nobody uses it.
CREATE TABLE borrow_dirs (
    account_id UUID PRIMARY KEY REFERENCES storage_accounts(id) ON DELETE CASCADE,
    cid        BIGINT NOT NULL
);

CREATE TABLE borrowed_copies (
    account_id    UUID NOT NULL REFERENCES storage_accounts(id) ON DELETE CASCADE,
    sha1          TEXT NOT NULL, -- uppercase
    pickcode      TEXT NOT NULL,
    media_file_id UUID,          -- last file played through it; no foreign key, only read to see whether it still plays
    last_used_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (account_id, sha1)
);
