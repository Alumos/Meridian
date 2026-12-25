-- FR-03 重复清理计划：经人工确认后清理掉源文件的整理日志标记为 deduplicated。
ALTER TABLE organize_logs
    DROP CONSTRAINT IF EXISTS organize_logs_status_check;

ALTER TABLE organize_logs
    ADD CONSTRAINT organize_logs_status_check
        CHECK (status IN ('indexed', 'needs_manual_fix', 'failed_retry', 'reverted', 'duplicate',
                          'skipped_inferior', 'skipped_unsupported', 'deduplicated'));
