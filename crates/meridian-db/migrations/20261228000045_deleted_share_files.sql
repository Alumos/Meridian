-- 0045: 用户主动删除的分享文件。再次入库整个分享时跳过它们，直接勾选文件才会重新入库。
CREATE TABLE deleted_share_files (
    share_code TEXT        NOT NULL,
    remote_id  TEXT        NOT NULL, -- 同 storage_nodes.remote_id，与用哪个 115 账号打开分享无关
    size_bytes BIGINT      NOT NULL,
    sha1       TEXT,
    deleted_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (share_code, remote_id)
);
