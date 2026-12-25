-- FR-07: Component Model plugin runtime.

-- Health of each plugin instance, shown in the plugin center and the doctor.
ALTER TABLE plugin_instances
    ADD COLUMN last_ok_at    TIMESTAMPTZ,
    ADD COLUMN last_error    TEXT,
    ADD COLUMN last_error_at TIMESTAMPTZ;

-- Permission violations caught by the sandbox (e.g. a request to an undeclared domain).
CREATE TABLE plugin_audit_events (
    id          UUID PRIMARY KEY DEFAULT uuidv7(),
    instance_id UUID REFERENCES plugin_instances(id) ON DELETE SET NULL,
    plugin_id   TEXT NOT NULL,
    kind        TEXT NOT NULL CHECK (kind IN ('domain_denied', 'secret_denied')),
    detail      TEXT NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX plugin_audit_events_created_idx ON plugin_audit_events (created_at DESC);

-- The M1 WAT demo plugins returned canned data; the component runtime replaces them.
DELETE FROM plugin_packages
WHERE plugin_id IN ('org.meridian.official-search-demo', 'org.meridian.official-notifier-demo');
