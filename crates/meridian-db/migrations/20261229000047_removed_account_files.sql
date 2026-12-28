-- 0047: 115 账号删除后，影片对应的网盘文件。同一个 115 号再添加时据此接回，不用访问 115。
CREATE TABLE removed_account_files (
    media_file_id      UUID    PRIMARY KEY REFERENCES media_files(id) ON DELETE CASCADE,
    p115_uid           TEXT    NOT NULL,
    remote_id          TEXT    NOT NULL,
    pickcode           TEXT,
    sha1               CHAR(40),
    name               TEXT    NOT NULL,
    size_bytes         BIGINT  NOT NULL,
    remote_mtime       TIMESTAMPTZ,
    share_code         TEXT,
    share_receive_code TEXT,
    is_zero_byte_share BOOLEAN NOT NULL,
    share_valid        BOOLEAN NOT NULL
);
CREATE INDEX idx_removed_account_files_uid ON removed_account_files (p115_uid);
