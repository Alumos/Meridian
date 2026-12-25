-- A restart from the web console parks every unfinished job until an admin decides about it:
-- 'current' was running when the server stopped, 'queued' was still waiting.
ALTER TABLE outbox_jobs
    ADD COLUMN restart_hold TEXT CHECK (restart_hold IN ('current', 'queued'));

CREATE INDEX idx_outbox_jobs_restart_hold ON outbox_jobs (restart_hold) WHERE restart_hold IS NOT NULL;
