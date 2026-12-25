-- Allow official built-in feature plugins (switch + settings only, no WASM artifact).
ALTER TABLE plugin_packages DROP CONSTRAINT IF EXISTS plugin_packages_runtime_check;
ALTER TABLE plugin_packages
    ADD CONSTRAINT plugin_packages_runtime_check
    CHECK (runtime IN ('wasm', 'sidecar', 'builtin'));
