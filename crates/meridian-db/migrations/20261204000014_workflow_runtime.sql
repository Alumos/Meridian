-- 工作流运行时：运行摘要与按工作流查询运行历史
ALTER TABLE workflow_runs ADD COLUMN IF NOT EXISTS summary TEXT;
CREATE INDEX IF NOT EXISTS idx_workflow_runs_workflow_started
    ON workflow_runs (workflow_id, started_at DESC);
