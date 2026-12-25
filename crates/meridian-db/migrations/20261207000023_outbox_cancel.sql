-- Persist cooperative stop requests across worker restarts.
ALTER TABLE outbox_jobs
    ADD COLUMN cancel_requested BOOLEAN NOT NULL DEFAULT FALSE,
    DROP CONSTRAINT outbox_jobs_status_check,
    ADD CONSTRAINT outbox_jobs_status_check CHECK (status IN (
        'pending', 'running', 'succeeded', 'failed_retry', 'needs_manual_fix', 'dead_letter', 'cancelled'
    ));
