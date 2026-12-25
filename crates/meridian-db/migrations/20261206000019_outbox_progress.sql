-- Latest progress a running job reported (`{ done, total, current }`), shown on the task
-- page while the job runs and kept afterwards as its last known position.
ALTER TABLE outbox_jobs
    ADD COLUMN progress JSONB;
