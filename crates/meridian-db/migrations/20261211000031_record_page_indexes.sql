-- Task, organize-log and workflow-run history pages sort newest first; without a status
-- filter the existing (status, time) indexes cannot serve that order.
CREATE INDEX IF NOT EXISTS idx_outbox_jobs_created
    ON outbox_jobs (created_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_organize_logs_created
    ON organize_logs (created_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_workflow_runs_started
    ON workflow_runs (started_at DESC, id DESC);
