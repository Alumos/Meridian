#!/bin/sh
set -eu

cd -- "$(dirname -- "$0")/.."
[ -d target ] || exit 0
printf '清理前：'
du -sh target
cargo clean --workspace --profile dev --target-dir target
rm -rf target/debug/incremental target/tmp
if [ -d target/debug/deps ]; then
    # Keep dependency libraries, including executable proc-macro dylibs.
    find target/debug/deps -maxdepth 1 -type f \( -name 'meridian_*-*' -o -name 'm1_auth_vault_wizard-*' \) \
        -perm -u+x -mtime +1 -delete
fi
printf '清理后：'
du -sh target
sccache --show-stats || true
