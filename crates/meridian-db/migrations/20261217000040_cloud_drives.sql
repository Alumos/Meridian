-- Cloud drives provided by plugins (`storage_accounts.driver_type = 'plugin:<instance id>'`).
-- Everything here hangs off the account row, so removing the account removes it all.
CREATE TABLE cloud_drives (
    account_id  UUID PRIMARY KEY REFERENCES storage_accounts(id) ON DELETE CASCADE,
    instance_id UUID NOT NULL UNIQUE, -- no foreign key: a leftover of a removed plugin must stay findable
    workspace   JSONB                 -- default folders, same shape as the `cloud_workspace` setting
);

-- The ingest pipeline identifies files by 64-bit numbers, plugin drives by opaque strings.
-- Handles start far above the ids 115 hands out.
CREATE TABLE cloud_drive_nodes (
    handle        BIGINT GENERATED ALWAYS AS IDENTITY (START WITH 9000000000000000000) PRIMARY KEY,
    account_id    UUID NOT NULL REFERENCES storage_accounts(id) ON DELETE CASCADE,
    remote_id     TEXT NOT NULL,
    parent_handle BIGINT, -- 0 is the root folder, NULL unknown
    name          TEXT NOT NULL,
    UNIQUE (account_id, remote_id)
);
