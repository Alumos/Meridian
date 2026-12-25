-- The latest in-node progress remains available in run history and after reconnects.
ALTER TABLE workflow_runs ADD COLUMN progress JSONB;
ALTER TABLE workflow_node_executions ADD COLUMN progress JSONB;
