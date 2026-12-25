-- Plugin settings may carry a schedule field (SDUI `schedule`): Meridian runs the
-- instance's task when it is due. This remembers when it last started one.
ALTER TABLE plugin_instances
    ADD COLUMN last_scheduled_at TIMESTAMPTZ;
